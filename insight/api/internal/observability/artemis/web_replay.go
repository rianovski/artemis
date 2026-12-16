package artemis

import (
	"bytes"
	"compress/gzip"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"sort"
	"strconv"
	"strings"
	"time"
)

// A web session replay is rrweb events: the DOM once (a full snapshot), then
// what changed, as the generic-service chart's script records them next to
// Faro (form values are masked in the browser). The hub intake writes each
// ~10 s segment under the app's RUM stream, kind="replay", platform=web, with
// the segment's gzip as base64 under data. A full snapshot of a large page
// does not fit one Loki line, so that data is split over `parts` lines,
// part 0.. in order; every line repeats the fields the list needs.
const (
	// Segments per data request: most are one line, a full snapshot several.
	maxWebReplayFetch = 6
	// The intake splits a segment into at most this many lines.
	maxWebReplayParts = 24
	// A segment's events, uncompressed (a large page's DOM is a few MB).
	maxWebReplaySegmentBytes = 24 << 20
	// How far around a session's first and last activity its replay is
	// looked for, and around the segments' start times their data.
	webReplayIndexPad = 15 * time.Minute
	webReplayDataPad  = 5 * time.Second
)

// webReplayWindow is the stretch of the range a replay query reads: the
// session's hinted stretch (padded) when it lies in the range, else all of
// it. A segment's lines are stamped at its start, so a short window finds
// them without Loki scanning the app's whole RUM stream.
func webReplayWindow(r Range, end time.Time, f RumFilter, pad time.Duration) (time.Time, time.Time) {
	start := end.Add(-r.Duration)
	if f.Since.IsZero() || f.Until.IsZero() || f.Until.Before(f.Since) {
		return start, end
	}
	from, to := f.Since.Add(-pad), f.Until.Add(pad)
	if from.Before(start) {
		from = start
	}
	if to.After(end) {
		to = end
	}
	if !to.After(from) {
		return start, end
	}
	return from, to
}

func hintKey(f RumFilter) string {
	if f.Since.IsZero() || f.Until.IsZero() {
		return ""
	}
	return fmt.Sprintf("%d-%d", f.Since.UnixMilli(), f.Until.UnixMilli())
}

func webReplaySelector(w Workspace, session string) string {
	// The line filter is cheap and keeps other sessions' large lines from
	// being parsed; logfmt then checks the exact id.
	return fmt.Sprintf(`{cluster=%s,project=%s,source="rum"} | kind="replay" |= %s | logfmt | platform="web" | session_id=%s`,
		quote(w.Cluster), quote(w.Project), quote("session_id="+session), quote(session))
}

// WebReplayIndexOf lists a browser session's replay segments without their
// data, oldest first; none when the session was not recorded.
func (s *Service) WebReplayIndexOf(ctx context.Context, w Workspace, r Range, f RumFilter) (*MobileReplay, error) {
	if f.Session == "" || f.Validate() != nil {
		return nil, ErrInvalidReplayRequest
	}
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	key := fmt.Sprintf("web-replay|%s|%s|%q|%s", w.Key(), r.Key, f.Session, hintKey(f))
	if value, ok := s.cached(key); ok {
		return value.(*MobileReplay), nil
	}
	// One line per segment (its first part); the page goes last because it
	// may hold spaces.
	query := webReplaySelector(w, f.Session) + ` | part="0"` +
		` | line_format "{{.seq}} {{.start}} {{.end}} {{.records}} {{.touches}} {{.full}} {{.view_id}} {{.page}}"`
	end := s.endOf(r)
	from, to := webReplayWindow(r, end, f, webReplayIndexPad)
	narrowed := to.Sub(from) < r.Duration
	streams, err := s.lt.LokiStreams(ctx, query, from, to, maxReplaySegments)
	if err != nil {
		return nil, err
	}
	// A hint that found nothing may be off (activity logged apart from the
	// recording): the whole range then decides.
	if narrowed && !hasLines(streams) {
		whole := f
		whole.Since, whole.Until = time.Time{}, time.Time{}
		return s.WebReplayIndexOf(ctx, w, r, whole)
	}
	out := &MobileReplay{App: f.App, Session: f.Session, Segments: []MobileReplaySegment{}}
	seen := map[int]bool{}
	lines := 0
	for _, stream := range streams {
		for _, entry := range stream.Lines {
			lines++
			fields := strings.SplitN(entry.Line, " ", 8)
			if len(fields) < 7 {
				continue
			}
			seg, ok := segmentOf(fields)
			if !ok || seen[seg.Seq] {
				continue
			}
			seen[seg.Seq] = true
			out.Segments = append(out.Segments, seg)
		}
	}
	out.Truncated = lines >= maxReplaySegments
	sort.Slice(out.Segments, func(i, j int) bool {
		if out.Segments[i].Start != out.Segments[j].Start {
			return out.Segments[i].Start < out.Segments[j].Start
		}
		return out.Segments[i].Seq < out.Segments[j].Seq
	})
	s.remember(key, out)
	return out, nil
}

// WebReplaySegmentsOf returns segments from..to (at most maxWebReplayFetch)
// with their events, each joined back from its parts; a segment missing a
// part is left out.
func (s *Service) WebReplaySegmentsOf(ctx context.Context, w Workspace, r Range, f RumFilter, from, to int) (*MobileReplay, error) {
	if f.Session == "" || f.Validate() != nil || from < 0 || to < from {
		return nil, ErrInvalidReplayRequest
	}
	if to-from >= maxWebReplayFetch {
		to = from + maxWebReplayFetch - 1
	}
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	key := fmt.Sprintf("web-replay-data|%s|%s|%q|%d|%d|%s", w.Key(), r.Key, f.Session, from, to, hintKey(f))
	if value, ok := s.cached(key); ok {
		return value.(*MobileReplay), nil
	}
	query := webReplaySelector(w, f.Session) + fmt.Sprintf(` | seq >= %d | seq <= %d`, from, to)
	since, until := webReplayWindow(r, s.endOf(r), f, webReplayDataPad)
	streams, err := s.lt.LokiStreams(ctx, query, since, until, maxWebReplayFetch*maxWebReplayParts)
	if err != nil {
		return nil, err
	}
	type pending struct {
		seg   MobileReplaySegment
		parts []string
	}
	bySeq := map[int]*pending{}
	for _, stream := range streams {
		for _, entry := range stream.Lines {
			line := entry.Line
			if logfmtValue(line, "session_id") != f.Session || logfmtValue(line, "platform") != "web" {
				continue
			}
			seg, ok := segmentOf([]string{logfmtValue(line, "seq"), logfmtValue(line, "start"), logfmtValue(line, "end"),
				logfmtValue(line, "records"), logfmtValue(line, "touches"), logfmtValue(line, "full"),
				logfmtValue(line, "view_id"), logfmtValue(line, "page")})
			part, err1 := strconv.Atoi(logfmtValue(line, "part"))
			parts, err2 := strconv.Atoi(logfmtValue(line, "parts"))
			if !ok || seg.Seq < from || seg.Seq > to || err1 != nil || err2 != nil ||
				parts < 1 || parts > maxWebReplayParts || part < 0 || part >= parts {
				continue
			}
			p := bySeq[seg.Seq]
			if p == nil {
				p = &pending{seg: seg, parts: make([]string, parts)}
				bySeq[seg.Seq] = p
			}
			if len(p.parts) != parts {
				continue
			}
			p.parts[part] = logfmtValue(line, "data")
		}
	}
	out := &MobileReplay{App: f.App, Session: f.Session, Segments: []MobileReplaySegment{}}
	for _, p := range bySeq {
		complete := true
		for _, data := range p.parts {
			complete = complete && data != ""
		}
		if !complete {
			continue
		}
		data, err := decodeWebSegment(strings.Join(p.parts, ""))
		if err != nil {
			continue
		}
		p.seg.Data = data
		out.Segments = append(out.Segments, p.seg)
	}
	sort.Slice(out.Segments, func(i, j int) bool { return out.Segments[i].Seq < out.Segments[j].Seq })
	s.remember(key, out)
	return out, nil
}

// decodeWebSegment turns base64 of gzip back into the segment's JSON, bounded.
func decodeWebSegment(data string) (json.RawMessage, error) {
	raw, err := base64.StdEncoding.DecodeString(data)
	if err != nil {
		return nil, err
	}
	zr, err := gzip.NewReader(bytes.NewReader(raw))
	if err != nil {
		return nil, err
	}
	defer zr.Close()
	body, err := io.ReadAll(io.LimitReader(zr, maxWebReplaySegmentBytes+1))
	if err != nil {
		return nil, err
	}
	if len(body) > maxWebReplaySegmentBytes || !json.Valid(body) {
		return nil, errors.New("artemis: invalid web replay segment")
	}
	return json.RawMessage(body), nil
}

func hasLines(streams []LogStream) bool {
	for _, stream := range streams {
		if len(stream.Lines) > 0 {
			return true
		}
	}
	return false
}
