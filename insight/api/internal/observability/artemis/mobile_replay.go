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
)

// A session replay is wireframes, not pixels: the Artemis Mobile SDK records
// each screen as boxes, text (masked on the device) and small images, then
// what changed, in segments of about ten seconds. The intake writes each
// segment as one line, kind="replay", with the segment as base64 of gzip under
// data; the page lists a session's segments and fetches them a few at a time.
const (
	maxReplaySegments     = 2000
	maxReplayFetch        = 12
	maxReplaySegmentBytes = 4 << 20
)

// ErrInvalidReplayRequest is a replay read without an app and a session.
var ErrInvalidReplayRequest = errors.New("artemis: invalid replay request")

type MobileReplaySegment struct {
	Seq     int             `json:"seq"`
	Start   int64           `json:"start"`
	End     int64           `json:"end"`
	Records int             `json:"records"`
	Touches int             `json:"touches"`
	Full    bool            `json:"full"`
	ViewID  string          `json:"view_id"`
	Screen  string          `json:"screen"`
	Data    json.RawMessage `json:"data,omitempty"`
}

type MobileReplay struct {
	App       string                `json:"app"`
	Session   string                `json:"session"`
	Segments  []MobileReplaySegment `json:"segments"`
	Truncated bool                  `json:"truncated"`
}

func replaySelector(w Workspace, app, session string) string {
	return fmt.Sprintf(`{cluster=%s,project=%s,source="mobile",service_name=%s} | kind="replay" | logfmt | session_id=%s`,
		quote(w.Cluster), quote(w.Project), quote(app), quote(session))
}

// MobileReplayIndexOf lists a session's segments without their data.
func (s *Service) MobileReplayIndexOf(ctx context.Context, w Workspace, r Range, f RumFilter) (*MobileReplay, error) {
	if f.App == "" || f.Session == "" || f.Validate() != nil {
		return nil, ErrInvalidReplayRequest
	}
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	key := fmt.Sprintf("mobile-replay|%s|%s|%q|%q", w.Key(), r.Key, f.App, f.Session)
	if value, ok := s.cached(key); ok {
		return value.(*MobileReplay), nil
	}
	// Only the fields the list needs leave Loki; the screen goes last because
	// it may hold spaces.
	query := replaySelector(w, f.App, f.Session) +
		` | line_format "{{.seq}} {{.start}} {{.end}} {{.records}} {{.touches}} {{.full}} {{.view_id}} {{.screen}}"`
	end := s.endOf(r)
	streams, err := s.lt.LokiStreams(ctx, query, end.Add(-r.Duration), end, maxReplaySegments)
	if err != nil {
		return nil, err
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

func segmentOf(fields []string) (MobileReplaySegment, bool) {
	seq, err1 := strconv.Atoi(fields[0])
	start, err2 := strconv.ParseInt(fields[1], 10, 64)
	end, err3 := strconv.ParseInt(fields[2], 10, 64)
	if err1 != nil || err2 != nil || err3 != nil || seq < 0 || end < start {
		return MobileReplaySegment{}, false
	}
	records, _ := strconv.Atoi(fields[3])
	touches, _ := strconv.Atoi(fields[4])
	seg := MobileReplaySegment{Seq: seq, Start: start, End: end, Records: records, Touches: touches, Full: fields[5] == "true", ViewID: fields[6]}
	if len(fields) > 7 {
		seg.Screen = fields[7]
	}
	return seg, true
}

// MobileReplaySegmentsOf returns segments from..to (at most maxReplayFetch)
// with their wireframes.
func (s *Service) MobileReplaySegmentsOf(ctx context.Context, w Workspace, r Range, f RumFilter, from, to int) (*MobileReplay, error) {
	if f.App == "" || f.Session == "" || f.Validate() != nil || from < 0 || to < from {
		return nil, ErrInvalidReplayRequest
	}
	if to-from >= maxReplayFetch {
		to = from + maxReplayFetch - 1
	}
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	key := fmt.Sprintf("mobile-replay-data|%s|%s|%q|%q|%d|%d", w.Key(), r.Key, f.App, f.Session, from, to)
	if value, ok := s.cached(key); ok {
		return value.(*MobileReplay), nil
	}
	query := replaySelector(w, f.App, f.Session) + fmt.Sprintf(` | seq >= %d | seq <= %d`, from, to)
	end := s.endOf(r)
	streams, err := s.lt.LokiStreams(ctx, query, end.Add(-r.Duration), end, maxReplayFetch*2)
	if err != nil {
		return nil, err
	}
	out := &MobileReplay{App: f.App, Session: f.Session, Segments: []MobileReplaySegment{}}
	seen := map[int]bool{}
	for _, stream := range streams {
		for _, entry := range stream.Lines {
			seg, ok := segmentOf([]string{logfmtValue(entry.Line, "seq"), logfmtValue(entry.Line, "start"), logfmtValue(entry.Line, "end"),
				logfmtValue(entry.Line, "records"), logfmtValue(entry.Line, "touches"), logfmtValue(entry.Line, "full"),
				logfmtValue(entry.Line, "view_id"), logfmtValue(entry.Line, "screen")})
			// The query already bounds seq; this keeps a line that slipped
			// through (or a session id inside some other field) out.
			if !ok || seen[seg.Seq] || seg.Seq < from || seg.Seq > to || logfmtValue(entry.Line, "session_id") != f.Session {
				continue
			}
			data, err := decodeSegment(logfmtValue(entry.Line, "data"))
			if err != nil {
				continue
			}
			seen[seg.Seq] = true
			seg.Data = data
			out.Segments = append(out.Segments, seg)
		}
	}
	sort.Slice(out.Segments, func(i, j int) bool { return out.Segments[i].Seq < out.Segments[j].Seq })
	s.remember(key, out)
	return out, nil
}

// decodeSegment turns base64 of gzip back into the segment's JSON, bounded.
func decodeSegment(data string) (json.RawMessage, error) {
	raw, err := base64.StdEncoding.DecodeString(data)
	if err != nil {
		return nil, err
	}
	zr, err := gzip.NewReader(bytes.NewReader(raw))
	if err != nil {
		return nil, err
	}
	defer zr.Close()
	body, err := io.ReadAll(io.LimitReader(zr, maxReplaySegmentBytes+1))
	if err != nil {
		return nil, err
	}
	if len(body) > maxReplaySegmentBytes || !json.Valid(body) {
		return nil, errors.New("artemis: invalid replay segment")
	}
	return json.RawMessage(body), nil
}
