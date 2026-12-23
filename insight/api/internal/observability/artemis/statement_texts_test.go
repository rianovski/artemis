package artemis

import (
	"context"
	"errors"
	"fmt"
	"regexp"
	"sync"
	"testing"
	"time"
)

// textLoki answers query-text reads as the log store does: a pattern over
// 1024 bytes is refused, and each id's text is only as old as age says.
type textLoki struct {
	fakeLogsTraces
	mu    sync.Mutex
	now   time.Time
	age   map[string]time.Duration
	reads int
	// bulkErr refuses a read of every line.
	bulkErr error
	// text is an id's statement when it is not SELECT <id>.
	text     map[string]string
	patterns []string
}

var queryIDPattern = regexp.MustCompile(`queryid=~"([^"]*)"`)

func (f *textLoki) LokiStreams(_ context.Context, q string, start, _ time.Time, _ int) ([]LogStream, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.reads++
	m := queryIDPattern.FindStringSubmatch(q)
	pattern := ".*"
	if m != nil {
		pattern = m[1]
	} else if f.bulkErr != nil {
		return nil, f.bulkErr
	}
	if len(pattern) > 1024 {
		return nil, errors.New("regular expression exceeds byte limit")
	}
	f.patterns = append(f.patterns, pattern)
	re := regexp.MustCompile(pattern)
	var lines []LogEntry
	for id, age := range f.age {
		if at := f.now.Add(-age); !at.Before(start) && re.MatchString(id) {
			text := f.text[id]
			if text == "" {
				text = "SELECT " + id
			}
			lines = append(lines, LogEntry{Time: at, Line: fmt.Sprintf(`queryid="%s" querytext="%s"`, id, text)})
		}
	}
	return []LogStream{{Lines: lines}}, nil
}

// Hundreds of ids (19 digits and a sign) do not fit one pattern; every one
// still gets its text, a quiet one from earlier in the day too.
func TestStatementTextsOfHundredsOfQueries(t *testing.T) {
	now := time.Date(2026, 12, 23, 8, 0, 0, 0, time.UTC)
	f := &textLoki{now: now, age: map[string]time.Duration{}}
	var ids []string
	for i := range 500 {
		id := fmt.Sprintf("-%d", 4331170880020831541+int64(i))
		ids = append(ids, id, id)
		f.age[id] = 3 * time.Minute
	}
	f.age[ids[0]] = 10 * time.Hour
	s := NewService(f).WithClock(func() time.Time { return now })
	texts := s.statementTexts(context.Background(), demo, ids)
	if len(texts) != 500 || texts[ids[0]] != "SELECT "+ids[0] {
		t.Fatalf("%d of 500 texts, oldest %q", len(texts), texts[ids[0]])
	}
	if f.reads != 2 {
		t.Fatalf("%d reads: one of the last minutes, one of the day for the id without a recent text", f.reads)
	}
	// A text never changes: it is not read again.
	if texts := s.statementTexts(context.Background(), demo, ids); len(texts) != 500 || f.reads != 2 {
		t.Fatalf("%d texts after %d reads", len(texts), f.reads)
	}
	// Too much for one answer: in groups, as before.
	refused := &textLoki{now: now, age: f.age, bulkErr: errors.New("query response bytes")}
	texts = NewService(refused).WithClock(func() time.Time { return now }).statementTexts(context.Background(), demo, ids)
	if len(texts) != 500 || refused.reads < 12 || refused.reads > 14 {
		t.Fatalf("%d texts after %d reads", len(texts), refused.reads)
	}
	// An id with no text all day is not looked for again at once.
	before := f.reads
	s.statementTexts(context.Background(), demo, []string{"77"})
	missed := f.reads
	s.recentStatementTexts(context.Background(), demo, []string{"77"})
	recent := f.reads - missed
	s.statementTexts(context.Background(), demo, []string{"77"})
	if missed-before != 2 || f.reads-missed != 2*recent {
		t.Fatalf("a missing id: %d reads, then %d", missed-before, f.reads-missed)
	}
	before = f.reads
	if got := s.statementTexts(context.Background(), demo, []string{`1|.*`, ""}); len(got) != 0 || f.reads != before {
		t.Fatalf("a malformed id was read: %v", got)
	}
}
