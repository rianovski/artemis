package artemis

import (
	"context"
	"fmt"
	"log/slog"
	"regexp"
	"strings"
	"sync"
	"time"
)

// Statement texts for the database pages and for matching a trace's query.

// The log store refuses a pattern over 1024 bytes, so ids are asked for in
// groups under it. The agent repeats a query's text every fifteen minutes: a
// short look back finds nearly all of them, in one read when there are many
// (45 groups took 5 s, all the lines of 20 minutes 0.8 s, 2026-12-23). Only
// the rest cost a day's read.
const (
	statementPatternMax = 1000
	statementTextLines  = 1000
	statementTextRecent = 20 * time.Minute
	statementTextReads  = 4
	// statementTextBulk is from how many groups on every recent line is read
	// instead, statementBulkLines how many lines that is at most.
	statementTextBulk  = 4
	statementBulkLines = 5000
	// statementTextMissed is how long an id with no text all day is not
	// looked for again, statementTextsKept how many texts are remembered.
	statementTextMissed = 10 * time.Minute
	statementTextsKept  = 20000
)

// knownTexts remembers texts by workspace and query id: a query id's text
// never changes, so each is read once per API process.
type knownTexts struct {
	mu     sync.Mutex
	texts  map[string]string
	missed map[string]time.Time
}

func (k *knownTexts) get(w Workspace, ids []string) map[string]string {
	k.mu.Lock()
	defer k.mu.Unlock()
	out := map[string]string{}
	for _, id := range ids {
		if text := k.texts[w.Key()+"|"+id]; text != "" {
			out[id] = text
		}
	}
	return out
}

func (k *knownTexts) put(w Workspace, texts map[string]string) {
	k.mu.Lock()
	defer k.mu.Unlock()
	if k.texts == nil || len(k.texts)+len(texts) > statementTextsKept {
		k.texts = map[string]string{}
	}
	for id, text := range texts {
		k.texts[w.Key()+"|"+id] = text
	}
}

// notMissed is the ids a day's read did not just come back without.
func (k *knownTexts) notMissed(w Workspace, ids []string, now time.Time) []string {
	k.mu.Lock()
	defer k.mu.Unlock()
	var out []string
	for _, id := range ids {
		if at, ok := k.missed[w.Key()+"|"+id]; !ok || now.Sub(at) >= statementTextMissed {
			out = append(out, id)
		}
	}
	return out
}

func (k *knownTexts) miss(w Workspace, ids []string, texts map[string]string, now time.Time) {
	k.mu.Lock()
	defer k.mu.Unlock()
	if k.missed == nil || len(k.missed) > statementTextsKept {
		k.missed = map[string]time.Time{}
	}
	for _, id := range ids {
		if texts[id] == "" {
			k.missed[w.Key()+"|"+id] = now
		}
	}
}

// statementTexts maps query ids to the normalized text the database agent
// logged (literals are redacted by the agent). Best effort: a failed read
// leaves its ids without text, and is logged.
func (s *Service) statementTexts(ctx context.Context, w Workspace, ids []string) map[string]string {
	texts := s.recentStatementTexts(ctx, w, ids)
	if s.lt == nil {
		return texts
	}
	now := s.now()
	ids = s.texts.notMissed(w, ids, now)
	patterns := statementIDPatterns(ids, texts)
	if len(patterns) == 0 {
		return texts
	}
	if s.readStatementTexts(ctx, w, patterns, now.Add(-24*time.Hour), now, texts) {
		s.texts.miss(w, ids, texts, now)
	}
	s.texts.put(w, texts)
	return texts
}

// recentStatementTexts is statementTexts without the day's read: the texts
// already known and those the agent sent in the last minutes.
func (s *Service) recentStatementTexts(ctx context.Context, w Workspace, ids []string) map[string]string {
	texts := s.texts.get(w, ids)
	if s.lt == nil {
		return texts
	}
	patterns := statementIDPatterns(ids, texts)
	if len(patterns) == 0 {
		return texts
	}
	now := s.now()
	start := now.Add(-statementTextRecent)
	if len(patterns) >= statementTextBulk {
		all := map[string]string{}
		if err := s.readTextLines(ctx, w, "", start, now, statementBulkLines, all, nil); err != nil {
			slog.WarnContext(ctx, "database monitoring: recent query texts unread at once", slog.String("workspace", w.Key()), slog.String("cause", err.Error()))
		}
		s.texts.put(w, all)
		for _, id := range ids {
			if all[id] != "" {
				texts[id] = all[id]
			}
		}
		if len(all) > 0 {
			return texts
		}
	}
	s.readStatementTexts(ctx, w, patterns, start, now, texts)
	s.texts.put(w, texts)
	return texts
}

// statementIDPatterns groups the ids that have no text yet into anchored
// patterns the log store accepts.
func statementIDPatterns(ids []string, texts map[string]string) []string {
	var patterns, group []string
	seen := map[string]bool{}
	size := 0
	flush := func() {
		if len(group) > 0 {
			patterns = append(patterns, "^("+strings.Join(group, "|")+")$")
		}
		group, size = nil, len("^()$")
	}
	flush()
	for _, id := range ids {
		if seen[id] || texts[id] != "" || !isQueryID(id) {
			continue
		}
		seen[id] = true
		quoted := regexp.QuoteMeta(id)
		if size+len(quoted)+1 > statementPatternMax {
			flush()
		}
		group = append(group, quoted)
		size += len(quoted) + 1
	}
	flush()
	return patterns
}

// readStatementTexts adds the newest text of each id the patterns match; false
// when a read failed.
func (s *Service) readStatementTexts(ctx context.Context, w Workspace, patterns []string, start, end time.Time, texts map[string]string) bool {
	var (
		wg    sync.WaitGroup
		mu    sync.Mutex
		slots = make(chan struct{}, statementTextReads)
		whole = true
	)
	for _, pattern := range patterns {
		wg.Add(1)
		slots <- struct{}{}
		go func() {
			defer func() { <-slots; wg.Done() }()
			if err := s.readTextLines(ctx, w, " | logfmt | queryid=~"+quote(pattern), start, end, statementTextLines, texts, &mu); err != nil {
				slog.WarnContext(ctx, "database monitoring: query texts unread", slog.String("workspace", w.Key()), slog.String("cause", err.Error()))
				mu.Lock()
				whole = false
				mu.Unlock()
			}
		}()
	}
	wg.Wait()
	return whole
}

// readTextLines adds the texts of one read to texts, under mu when it is shared.
func (s *Service) readTextLines(ctx context.Context, w Workspace, filter string, start, end time.Time, limit int, texts map[string]string, mu *sync.Mutex) error {
	// op is structured metadata: filtered in the pipeline, not the selector.
	query := fmt.Sprintf(`{cluster=%s, project=%s, source="dbo"} | op="query_association"`, quote(w.Cluster), quote(w.Project)) + filter
	streams, err := s.lt.LokiStreams(ctx, query, start, end, limit)
	if err != nil {
		return err
	}
	if mu != nil {
		mu.Lock()
		defer mu.Unlock()
	}
	for _, stream := range streams {
		for _, entry := range stream.Lines {
			id, text := logfmtValue(entry.Line, "queryid"), logfmtValue(entry.Line, "querytext")
			if id != "" && text != "" && texts[id] == "" {
				texts[id] = text
			}
		}
	}
	return nil
}
