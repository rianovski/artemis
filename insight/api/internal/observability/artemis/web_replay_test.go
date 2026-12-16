package artemis

import (
	"bytes"
	"compress/gzip"
	"context"
	"encoding/base64"
	"errors"
	"fmt"
	"strings"
	"testing"
	"time"
)

// webSegmentLines builds a segment's lines as the hub intake writes them,
// its data split into parts pieces.
func webSegmentLines(t *testing.T, session string, seq, parts int, body string) []string {
	t.Helper()
	var b bytes.Buffer
	zw := gzip.NewWriter(&b)
	zw.Write([]byte(body))
	zw.Close()
	data := base64.StdEncoding.EncodeToString(b.Bytes())
	size := (len(data) + parts - 1) / parts
	out := []string{}
	for i := 0; i < parts; i++ {
		lo, hi := i*size, min((i+1)*size, len(data))
		out = append(out, fmt.Sprintf(`kind=replay platform=web session_id=%s app_component=fe-promo view_id=v1 page="/cart page" seq=%d part=%d parts=%d start=%d end=%d records=3 touches=1 full=true bytes=10 data="%s"`,
			session, seq, i, parts, 1000+seq*10, 1005+seq*10, data[lo:hi]))
	}
	return out
}

func TestAWebReplayIsListedThenItsPartsAreJoined(t *testing.T) {
	now := time.Date(2026, 11, 18, 10, 0, 0, 0, time.UTC)
	r, _ := ParseRange("1h")
	index := &fakeLogsTraces{streams: []LogStream{{Labels: map[string]string{"service_name": "demo-shop-dev"}, Lines: []LogEntry{
		{Time: now, Line: "1 1010 1015 3 0 false v1 /cart page"},
		{Time: now, Line: "0 1000 1005 3 1 true v1 /cart page"},
		{Time: now, Line: "garbage"},
	}}}}
	s := NewService(index).WithClock(func() time.Time { return now })
	got, err := s.WebReplayIndexOf(context.Background(), demo, r, RumFilter{Session: "4uyXYT4Bs1"})
	if err != nil || len(got.Segments) != 2 || got.Segments[0].Seq != 0 || got.Segments[1].Screen != "/cart page" || !got.Segments[0].Full {
		t.Fatalf("index = %+v, %v", got, err)
	}
	q := index.logQL[0]
	for _, want := range []string{`source="rum"`, `kind="replay"`, `platform="web"`, `session_id="4uyXYT4Bs1"`, `part="0"`, `line_format`} {
		if !strings.Contains(q, want) {
			t.Fatalf("query %s lacks %s", q, want)
		}
	}
	if _, err := s.WebReplayIndexOf(context.Background(), demo, r, RumFilter{}); !errors.Is(err, ErrInvalidReplayRequest) {
		t.Fatalf("no session = %v", err)
	}

	full := `{"events":[{"type":2,"timestamp":1000,"data":{"node":"` + strings.Repeat("x", 5000) + `"}}]}`
	lines := webSegmentLines(t, "4uyXYT4Bs1", 0, 3, full)
	lines = append(lines, webSegmentLines(t, "4uyXYT4Bs1", 1, 2, `{"events":[]}`)[0]) // seq 1 lost a part
	lines = append(lines, webSegmentLines(t, "other", 2, 1, `{"events":[]}`)...)
	lines = append(lines, webSegmentLines(t, "4uyXYT4Bs1", 3, 1, `{"events":[{"type":3,"timestamp":1030}]}`)...)
	entries := []LogEntry{}
	for i := len(lines) - 1; i >= 0; i-- { // Loki answers newest first
		entries = append(entries, LogEntry{Time: now, Line: lines[i]})
	}
	data := &fakeLogsTraces{streams: []LogStream{{Labels: map[string]string{"service_name": "demo-shop-dev"}, Lines: entries}}}
	s = NewService(data).WithClock(func() time.Time { return now })
	got, err = s.WebReplaySegmentsOf(context.Background(), demo, r, RumFilter{Session: "4uyXYT4Bs1"}, 0, 100)
	if err != nil || len(got.Segments) != 2 || got.Segments[0].Seq != 0 || got.Segments[1].Seq != 3 {
		t.Fatalf("segments = %+v, %v", got, err)
	}
	if string(got.Segments[0].Data) != full || got.Segments[0].Screen != "/cart page" {
		t.Fatalf("seq 0 was not joined back: %.80s", got.Segments[0].Data)
	}
	if !strings.Contains(data.logQL[0], fmt.Sprintf("seq >= 0 | seq <= %d", maxWebReplayFetch-1)) {
		t.Fatalf("a fetch is not bounded to %d segments: %s", maxWebReplayFetch, data.logQL[0])
	}
}

func TestBrowserEventCountsLeaveReplaySegmentsOut(t *testing.T) {
	now := time.Date(2026, 11, 18, 10, 0, 0, 0, time.UTC)
	r, _ := ParseRange("1h")
	f := &fakeLogsTraces{}
	s := NewService(f).WithClock(func() time.Time { return now })
	s.RUMExplorerOf(context.Background(), demo, r, RumFilter{})
	if len(f.logQL) == 0 || !strings.Contains(f.logQL[0], `kind!="replay"`) {
		t.Fatalf("explorer reads replay lines: %v", f.logQL)
	}
}

// A browser can report a status as text ("unknown"); a metric query that
// compares it as a number fails as a whole unless the failed lines are dropped.
func TestRUMMetricsSkipStatusesThatAreNotNumbers(t *testing.T) {
	now := time.Date(2026, 11, 18, 10, 0, 0, 0, time.UTC)
	r, _ := ParseRange("1h")
	f := &fakeLogsTraces{}
	s := NewService(f).WithClock(func() time.Time { return now })
	s.RUM(context.Background(), demo, r)
	checked := 0
	for _, q := range f.logQL {
		if strings.Contains(q, "count_over_time(") && strings.Contains(q, ">= 400") {
			checked++
			if !strings.Contains(q, `__error__=""`) {
				t.Fatalf("a status comparison fails on a text status: %s", q)
			}
		}
	}
	if checked == 0 {
		t.Fatalf("no status count among %d queries", len(f.logQL))
	}
}

func TestAWebReplayReadsOnlyWhereTheSessionLies(t *testing.T) {
	now := time.Date(2026, 11, 18, 10, 0, 0, 0, time.UTC)
	r, _ := ParseRange("24h")
	lt := &fakeLogsTraces{}
	s := NewService(lt).WithClock(func() time.Time { return now })
	since, until := now.Add(-3*time.Hour), now.Add(-3*time.Hour+2*time.Minute)
	s.WebReplayIndexOf(context.Background(), demo, r, RumFilter{Session: "abc", Since: since, Until: until})
	s.WebReplaySegmentsOf(context.Background(), demo, r, RumFilter{Session: "abc", Since: since, Until: since.Add(30 * time.Second)}, 0, 5)
	s.WebReplayIndexOf(context.Background(), demo, r, RumFilter{Session: "abc"})
	s.WebReplayIndexOf(context.Background(), demo, r, RumFilter{Session: "abd", Since: now.Add(-48 * time.Hour), Until: now.Add(-47 * time.Hour)})
	// The fake has no lines, so a hinted index also falls back to the whole range
	// (once: the plain index is then cached); a hint outside the range reads it once.
	want := [][2]time.Time{
		{since.Add(-webReplayIndexPad), until.Add(webReplayIndexPad)}, {now.Add(-24 * time.Hour), now},
		{since.Add(-webReplayDataPad), since.Add(30*time.Second + webReplayDataPad)},
		{now.Add(-24 * time.Hour), now},
	}
	if len(lt.windows) != len(want) {
		t.Fatalf("windows = %v", lt.windows)
	}
	for i := range want {
		if !lt.windows[i][0].Equal(want[i][0]) || !lt.windows[i][1].Equal(want[i][1]) {
			t.Fatalf("query %d read %v, want %v", i, lt.windows[i], want[i])
		}
	}
}
