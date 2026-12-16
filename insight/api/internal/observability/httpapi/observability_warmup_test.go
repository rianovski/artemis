package httpapi

import (
	"context"
	"strconv"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// viewStore keeps views in memory; IssueStates makes it the handler's issue store.
type viewStore struct {
	mu       sync.Mutex
	views    []artemis.RecentView
	recorded []string
	// block, if set, holds RecentViews until it is closed or ctx ends.
	block chan struct{}
}

func (s *viewStore) IssueStates(context.Context, artemis.Workspace) (map[string]artemis.IssueState, error) {
	return map[string]artemis.IssueState{}, nil
}

func (s *viewStore) SetIssueState(context.Context, artemis.Workspace, string, string, string) error {
	return nil
}

func (s *viewStore) RecordView(_ context.Context, w artemis.Workspace, rangeKey string, siem bool, _ time.Time) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.recorded = append(s.recorded, w.Key()+"|"+rangeKey+"|"+strconv.FormatBool(siem))
	return nil
}

func (s *viewStore) RecentViews(ctx context.Context, _ time.Time, _ int) ([]artemis.RecentView, error) {
	if s.block != nil {
		select {
		case <-s.block:
		case <-ctx.Done():
			return nil, ctx.Err()
		}
	}
	return s.views, nil
}

func (s *viewStore) recordedViews() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]string(nil), s.recorded...)
}

func waitUntil(t *testing.T, what string, ok func() bool) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for !ok() {
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for %s", what)
		}
		time.Sleep(5 * time.Millisecond)
	}
}

func TestAViewIsRecordedOncePerPrewarmPeriodAndNeverLive(t *testing.T) {
	store := &viewStore{}
	h := NewConsoleObservabilityHandler(&healthMetrics{}, &fakeObservabilityGrants{}, nil).WithPagePrewarm().WithIssueStates(store)
	r, _ := artemis.ParseRange("1h")
	h.recordView(context.Background(), obsDemo, r, true)
	h.recordView(context.Background(), obsDemo, r, true)
	h.recordView(context.Background(), obsDemo, artemis.Live, false)
	waitUntil(t, "the view to be recorded", func() bool { return len(store.recordedViews()) > 0 })
	time.Sleep(20 * time.Millisecond)
	if got := store.recordedViews(); len(got) != 1 || got[0] != obsDemo.Key()+"|1h|true" {
		t.Fatalf("recorded %v, want the 1h view once", got)
	}
}

func TestWarmUpReadsTheLatestViewsThenSaysReady(t *testing.T) {
	r, _ := artemis.ParseRange("1h")
	store := &viewStore{views: []artemis.RecentView{{Workspace: obsDemo, Range: r.Key}, {Workspace: obsDemo, Range: artemis.Live.Key}}}
	metrics := &healthMetrics{fakeObservabilityMetrics: &fakeObservabilityMetrics{}}
	h := NewConsoleObservabilityHandler(metrics, &fakeObservabilityGrants{}, nil).WithPagePrewarm().WithIssueStates(store)
	ready := h.startWarmUp(context.Background(), time.Hour)
	waitUntil(t, "the warm-up to finish", ready)
	h.healthMemo.mu.Lock()
	_, read := h.healthMemo.answers[healthKey(obsDemo, r, false)]
	_, warm := h.healthMemo.warm[healthKey(obsDemo, r, false)]
	h.healthMemo.mu.Unlock()
	if !read {
		t.Fatal("Home of the latest view was not read")
	}
	if warm {
		t.Fatal("a warm-up read is kept warm; only a page that asks should be")
	}
	if h.prewarm.due(obsDemo.Key() + "|" + r.Key) {
		t.Fatal("the warmed tabs would be prewarmed again by the first Home")
	}
}

func TestWarmUpSaysReadyAfterItsBudget(t *testing.T) {
	store := &viewStore{block: make(chan struct{})}
	defer close(store.block)
	h := NewConsoleObservabilityHandler(&healthMetrics{}, &fakeObservabilityGrants{}, nil).WithPagePrewarm().WithIssueStates(store)
	ready := h.startWarmUp(context.Background(), 30*time.Millisecond)
	if ready() {
		t.Fatal("ready before the warm-up read anything")
	}
	waitUntil(t, "the budget to run out", ready)
}

func TestWithoutViewsTheAPIIsReadyAtOnce(t *testing.T) {
	// No store of views: nothing to read first.
	h := NewConsoleObservabilityHandler(&healthMetrics{}, &fakeObservabilityGrants{}, nil).WithPagePrewarm()
	if !h.StartWarmUp(context.Background())() {
		t.Fatal("an API with no views to read was not ready at once")
	}
	// The prewarm off (tests, local runs): never waits.
	off := NewConsoleObservabilityHandler(&healthMetrics{}, &fakeObservabilityGrants{}, nil).WithIssueStates(&viewStore{})
	if !off.StartWarmUp(context.Background())() {
		t.Fatal("an API without the prewarm was not ready at once")
	}
}

// tabAfterHome tells when the first tab other than Home is read.
type tabAfterHome struct {
	*healthMetrics
	onTab func()
}

func (m *tabAfterHome) ServiceMap(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.ServiceMap, error) {
	m.onTab()
	return m.healthMetrics.ServiceMap(ctx, w, r)
}

func TestWarmUpReadsEveryViewsHomeBeforeItsOtherTabs(t *testing.T) {
	r, _ := artemis.ParseRange("1h")
	other := artemis.Workspace{Cluster: "demo-shop-dev", Project: "demo-shop-dev"}
	store := &viewStore{views: []artemis.RecentView{{Workspace: obsDemo, Range: r.Key}, {Workspace: other, Range: r.Key}}}
	metrics := &tabAfterHome{healthMetrics: &healthMetrics{fakeObservabilityMetrics: &fakeObservabilityMetrics{}}}
	h := NewConsoleObservabilityHandler(metrics, &fakeObservabilityGrants{}, nil).WithPagePrewarm().WithIssueStates(store)
	var once sync.Once
	tabs, homesFirst := false, false
	metrics.onTab = func() {
		once.Do(func() {
			h.healthMemo.mu.Lock()
			defer h.healthMemo.mu.Unlock()
			_, first := h.healthMemo.answers[healthKey(obsDemo, r, false)]
			_, second := h.healthMemo.answers[healthKey(other, r, false)]
			tabs, homesFirst = true, first && second
		})
	}
	ready := h.startWarmUp(context.Background(), time.Hour)
	waitUntil(t, "the warm-up to finish", ready)
	if !tabs {
		t.Fatal("the warm-up read no other tab")
	}
	if !homesFirst {
		t.Fatal("a tab was read before the Home of every view")
	}
}

// recallingMetrics notes when the answers kept by the last API are read back.
type recallingMetrics struct {
	*healthMetrics
	recalled atomic.Bool
}

func (m *recallingMetrics) RecallAnswers(context.Context) (int, error) {
	m.recalled.Store(true)
	return 3, nil
}

func TestAStartingAPIReadsBackItsKeptAnswersBeforeItServes(t *testing.T) {
	metrics := &recallingMetrics{healthMetrics: &healthMetrics{fakeObservabilityMetrics: discovered()}}
	// Even with the prewarm off, and before the ready gate is handed out: a
	// lone API is ready at once.
	h := NewConsoleObservabilityHandler(metrics, &fakeObservabilityGrants{}, nil)
	ready := h.startWarmUp(context.Background(), time.Hour)
	if !metrics.recalled.Load() {
		t.Fatal("the API could serve before reading back the answers the last one kept")
	}
	if !ready() {
		t.Fatal("without the prewarm the API is ready at once")
	}
}
