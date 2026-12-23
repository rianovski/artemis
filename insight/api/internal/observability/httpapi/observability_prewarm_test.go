package httpapi

import (
	"context"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"artemis-insight/internal/observability/artemis"
)

func TestPrewarmRunsEachReadOnceOneAtATime(t *testing.T) {
	var running, peak, done atomic.Int32
	var mu sync.Mutex
	seen := map[string]int{}
	order := []string{}
	reads := []prewarmRead{}
	for _, name := range []string{"a", "b", "c", "d", "e", "f", "g"} {
		reads = append(reads, prewarmRead{name, func(context.Context) error {
			now := running.Add(1)
			for {
				old := peak.Load()
				if now <= old || peak.CompareAndSwap(old, now) {
					break
				}
			}
			time.Sleep(5 * time.Millisecond)
			mu.Lock()
			seen[name]++
			order = append(order, name)
			mu.Unlock()
			running.Add(-1)
			done.Add(1)
			return nil
		}})
	}
	runPrewarm(context.Background(), reads)
	if done.Load() != 7 || len(seen) != 7 {
		t.Fatalf("reads run = %d (%v)", done.Load(), seen)
	}
	if peak.Load() > prewarmConcurrent {
		t.Fatalf("%d reads ran at once, at most %d may", peak.Load(), prewarmConcurrent)
	}
	if strings.Join(order, "") != "abcdefg" {
		t.Fatalf("reads ran as %v, not in the given order", order)
	}
}

func TestPrewarmStartsOncePerWorkspaceAndRangeAndNeverForLive(t *testing.T) {
	p := &prewarmer{}
	ws := artemis.Workspace{Cluster: "c", Project: "p"}
	r, _ := artemis.ParseRange("1h")
	// Off unless the handler asked for it.
	p.start(context.Background(), &healthMetrics{}, ws, r, false)
	if len(p.last) != 0 {
		t.Fatal("a prewarmer that is off started")
	}
	p.on = true
	p.start(context.Background(), nil, ws, artemis.Live, false)
	if len(p.last) != 0 {
		t.Fatal("the live range is never prewarmed")
	}
	p.mu.Lock()
	p.last = map[string]time.Time{ws.Key() + "|" + r.Key: time.Now()}
	p.mu.Unlock()
	before := p.last[ws.Key()+"|"+r.Key]
	p.start(context.Background(), &healthMetrics{}, ws, r, false)
	if !p.last[ws.Key()+"|"+r.Key].Equal(before) {
		t.Fatal("a workspace prewarmed within prewarmEvery was prewarmed again")
	}
}

// siemPrewarmMetrics answers the SIEM reads and counts trend reads.
type siemPrewarmMetrics struct {
	*healthMetrics
	trends atomic.Int32
}

func (m *siemPrewarmMetrics) WorkspaceNamespaces(context.Context, artemis.Workspace) ([]string, error) {
	return []string{"app"}, nil
}

func (m *siemPrewarmMetrics) SiemTrend(context.Context, artemis.Workspace, artemis.Range, []string, artemis.SiemRuleDetections) artemis.SiemTrend {
	m.trends.Add(1)
	return artemis.SiemTrend{}
}

func TestTheSiemTrendIsPrewarmedOnlyForCallersWhoSeeSignals(t *testing.T) {
	ws := artemis.Workspace{Cluster: "c", Project: "p"}
	r, _ := artemis.ParseRange("1h")
	m := &siemPrewarmMetrics{}
	if reads := siemPrewarmReads(m, ws, r); len(reads) != 1 {
		t.Fatalf("siem reads = %d, want the trend", len(reads))
	}
	if reads := siemPrewarmReads(&healthMetrics{}, ws, r); len(reads) != 0 {
		t.Fatal("a store without SIEM reads was asked for a trend")
	}
	p := &prewarmer{on: true}
	// Without SIEM access only the tabs' reads are due.
	p.due(ws.Key() + "|" + r.Key)
	p.start(context.Background(), m, ws, r, false)
	if _, marked := p.last[ws.Key()+"|"+r.Key+"|siem"]; marked {
		t.Fatal("a caller without SIEM access prewarmed the SIEM trend")
	}
	p.start(context.Background(), m, ws, r, true)
	deadline := time.Now().Add(2 * time.Second)
	for m.trends.Load() == 0 && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if m.trends.Load() != 1 {
		t.Fatalf("trend reads = %d, want 1", m.trends.Load())
	}
}
