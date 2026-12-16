package artemis

import (
	"context"
	"encoding/json"
	"reflect"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
)

// memoryKeeper keeps answers in memory, as the database would.
type memoryKeeper struct {
	mu   sync.Mutex
	kept map[string]KeptAnswer
}

func (m *memoryKeeper) KeepAnswer(_ context.Context, a KeptAnswer) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.kept == nil {
		m.kept = map[string]KeptAnswer{}
	}
	if old, ok := m.kept[a.Key]; !ok || old.At.Before(a.At) {
		m.kept[a.Key] = a
	}
	return nil
}

func (m *memoryKeeper) KeptAnswers(_ context.Context, since time.Time, limit int) ([]KeptAnswer, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	out := []KeptAnswer{}
	for _, a := range m.kept {
		if !a.At.Before(since) && len(out) < limit {
			out = append(out, a)
		}
	}
	return out, nil
}

func (m *memoryKeeper) count() int {
	m.mu.Lock()
	defer m.mu.Unlock()
	return len(m.kept)
}

func TestAPagesAnswersOutliveARestart(t *testing.T) {
	store := &memoryKeeper{}
	day := Range{Key: "24h", Duration: 24 * time.Hour}
	rate := 2.5
	answer := &Overview{Workspace: Workspace{Cluster: "c", Project: "p"}, Services: []ServiceRow{{Name: "orders", ErrorPct: &rate}}}
	before := NewService(nil).KeepAnswersIn(store)
	if _, err := before.shared(context.Background(), "overview|c|p|24h", day, func(context.Context) (any, error) { return answer, nil }); err != nil {
		t.Fatal(err)
	}
	if _, err := before.shared(context.Background(), "workspaces", workspacesRange, func(context.Context) (any, error) {
		return []WorkspaceSummary{{Workspace: Workspace{Cluster: "c", Project: "p"}, Pods: 3}}, nil
	}); err != nil {
		t.Fatal(err)
	}
	waitUntil(t, func() bool { return store.count() == 2 })

	// The next API, an hour on: the answer at once, with its age, while a
	// newer one is read.
	later := time.Now().Add(time.Hour)
	after := NewService(nil).WithClock(func() time.Time { return later }).KeepAnswersIn(store)
	n, err := after.RecallAnswers(context.Background())
	if err != nil || n != 2 {
		t.Fatalf("read back %d answers (%v), want 2", n, err)
	}
	// A list comes back as the list the callers expect, not a pointer to it.
	if list, ok := after.cache["workspaces"].value.([]WorkspaceSummary); !ok || len(list) != 1 || list[0].Pods != 3 {
		t.Fatalf("workspaces read back as %#v", after.cache["workspaces"].value)
	}
	release := make(chan struct{})
	defer close(release)
	var reads atomic.Int32
	ctx, note := WithStaleNote(context.Background())
	got, err := after.shared(ctx, "overview|c|p|24h", day, func(context.Context) (any, error) {
		reads.Add(1)
		<-release
		return &Overview{}, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	back, ok := got.(*Overview)
	if !ok || !reflect.DeepEqual(jsonOf(t, back), jsonOf(t, answer)) {
		t.Fatalf("got %#v, want the kept answer", got)
	}
	if note.Oldest().IsZero() {
		t.Fatal("an answer read before the restart was served without its age")
	}
	waitUntil(t, func() bool { return reads.Load() == 1 })
}

func TestOnlyAggregatesAreKept(t *testing.T) {
	store := &memoryKeeper{}
	s := NewService(nil).KeepAnswersIn(store)
	day := Range{Key: "24h", Duration: 24 * time.Hour}
	// Error groups carry what applications log; a list of strings has no kind.
	for key, value := range map[string]any{"errors|c|p|24h": &Errors{}, "namespaces|c": []string{"a"}, "logs|c|p|24h": &Logs{}} {
		if _, err := s.shared(context.Background(), key, day, func(context.Context) (any, error) { return value, nil }); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := s.shared(context.Background(), "hosts|c|p|24h", day, func(context.Context) (any, error) { return &Hosts{}, nil }); err != nil {
		t.Fatal(err)
	}
	waitUntil(t, func() bool { return store.count() == 1 })
	time.Sleep(20 * time.Millisecond)
	if store.count() != 1 {
		t.Fatalf("kept %d answers, want only the hosts", store.count())
	}
	for _, kind := range []string{"*artemis.Errors", "*artemis.Logs", "*artemis.Traces", "*artemis.Facets", "*artemis.Processes", "*artemis.QueryMetrics", "*artemis.TraceAnalytics"} {
		if _, kept := keptKinds[kind]; kept {
			t.Errorf("%s is kept: it carries what applications log or send", kind)
		}
	}
}

func TestAKeyIsWrittenAtMostOncePerKeepEvery(t *testing.T) {
	store := &memoryKeeper{}
	var clock atomic.Int64
	start := time.Unix(1_800_000_000, 0)
	clock.Store(start.UnixNano())
	s := NewService(nil).WithClock(func() time.Time { return time.Unix(0, clock.Load()) }).KeepAnswersIn(store)
	day := Range{Key: "24h", Duration: 24 * time.Hour}
	read := func(at time.Duration) {
		clock.Store(start.Add(at).UnixNano())
		s.mu.Lock()
		delete(s.cache, "hosts|c|p|24h")
		s.mu.Unlock()
		if _, err := s.shared(context.Background(), "hosts|c|p|24h", day, func(context.Context) (any, error) { return &Hosts{}, nil }); err != nil {
			t.Fatal(err)
		}
	}
	read(0)
	waitUntil(t, func() bool { return store.count() == 1 })
	read(time.Minute)
	time.Sleep(20 * time.Millisecond)
	if at := store.kept["hosts|c|p|24h"].At; !at.Equal(start) {
		t.Fatalf("kept the answer of %v, want the first one: a minute later is too soon", at)
	}
	read(keepEvery + time.Minute)
	waitUntil(t, func() bool {
		store.mu.Lock()
		defer store.mu.Unlock()
		return store.kept["hosts|c|p|24h"].At.Equal(start.Add(keepEvery + time.Minute))
	})
}

// Each kept kind must come back from its JSON as it was: an unexported
// field, one left out of the JSON or an interface would come back empty or
// as a map, and the page read back after a restart would be wrong.
func TestKeptKindsComeBackWhole(t *testing.T) {
	if len(keptKinds) == 0 {
		t.Fatal("no kind is kept")
	}
	types := map[string]reflect.Type{}
	for _, value := range []any{[]WorkspaceSummary{}, &Overview{}, &ServiceDetail{}, &ServiceLinks{}, &ServiceMap{}, &UniversalServices{}, &SLOs{}, &Deployments{}, &DeploymentChecks{}, &Workloads{}, &Kubernetes{}, &Hosts{}, &Network{}, &DNS{}, &Synthetics{}, &Databases{}, &Queues{}, &Watchdog{}, &Events{}, &MetricCatalog{}, &Security{}, &SecurityInventory{}, &PostureFailures{}, &SecurityOverviewTrend{}} {
		types[keptKindOf(value)] = reflect.TypeOf(value)
	}
	for kind := range keptKinds {
		typ, ok := types[kind]
		if !ok {
			t.Errorf("%s is kept but not checked here: add it to the list above", kind)
			continue
		}
		if problem := notWholeInJSON(typ, map[reflect.Type]bool{}); problem != "" {
			t.Errorf("%s cannot be kept: %s", kind, problem)
		}
	}
}

var (
	jsonMarshaler   = reflect.TypeOf((*json.Marshaler)(nil)).Elem()
	jsonUnmarshaler = reflect.TypeOf((*json.Unmarshaler)(nil)).Elem()
)

func notWholeInJSON(t reflect.Type, seen map[reflect.Type]bool) string {
	if seen[t] {
		return ""
	}
	seen[t] = true
	if t.Kind() == reflect.Pointer {
		return notWholeInJSON(t.Elem(), seen)
	}
	if t.Implements(jsonMarshaler) || reflect.PointerTo(t).Implements(jsonMarshaler) {
		if !reflect.PointerTo(t).Implements(jsonUnmarshaler) {
			return t.String() + " writes its own JSON but does not read it"
		}
		return ""
	}
	switch t.Kind() {
	case reflect.Slice, reflect.Array:
		return notWholeInJSON(t.Elem(), seen)
	case reflect.Map:
		if problem := notWholeInJSON(t.Key(), seen); problem != "" {
			return problem
		}
		return notWholeInJSON(t.Elem(), seen)
	case reflect.Interface:
		return t.String() + " is an interface"
	case reflect.Func, reflect.Chan, reflect.UnsafePointer, reflect.Complex64, reflect.Complex128:
		return t.String() + " has no JSON"
	case reflect.Struct:
		for i := 0; i < t.NumField(); i++ {
			f := t.Field(i)
			if !f.IsExported() {
				return t.String() + "." + f.Name + " is unexported"
			}
			if f.Tag.Get("json") == "-" {
				return t.String() + "." + f.Name + " is left out of the JSON"
			}
			if problem := notWholeInJSON(f.Type, seen); problem != "" {
				return problem
			}
		}
	}
	return ""
}

func TestKeptAnswersInTheDatabase(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability`); err != nil {
		t.Fatal(err)
	}
	for _, statement := range keptAnswersSchema {
		if _, err := db.ExecContext(ctx, statement); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := db.ExecContext(ctx, `DELETE FROM observability.observability_kept_answers WHERE cache_key LIKE 'kept-test%'`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	now := time.Now().UTC().Truncate(time.Millisecond)
	body, err := encodeKept(&Hosts{Workspace: Workspace{Cluster: "kept-test"}})
	if err != nil {
		t.Fatal(err)
	}
	write := func(key string, at time.Time) {
		if err := store.KeepAnswer(ctx, KeptAnswer{Key: key, Kind: "*artemis.Hosts", At: at, Fresh: time.Minute, Keep: time.Hour, Body: body}); err != nil {
			t.Fatal(err)
		}
	}
	write("kept-test-a", now.Add(-time.Hour))
	write("kept-test-a", now)
	// An older answer does not replace a newer one (two API replicas).
	write("kept-test-a", now.Add(-2*time.Hour))
	write("kept-test-old", now.Add(-10*24*time.Hour))
	kept, err := store.KeptAnswers(ctx, now.Add(-sharedStaleFor), 50)
	if err != nil {
		t.Fatal(err)
	}
	found := map[string]KeptAnswer{}
	for _, k := range kept {
		found[k.Key] = k
	}
	a, ok := found["kept-test-a"]
	if !ok || !a.At.Equal(now) || a.Fresh != time.Minute || a.Keep != time.Hour {
		t.Fatalf("kept-test-a = %+v, want the latest answer with its times", a)
	}
	if _, ok := found["kept-test-old"]; ok {
		t.Fatal("an answer older than a week was read back")
	}
	var left int
	if err := db.QueryRowContext(ctx, `SELECT count(*) FROM observability.observability_kept_answers WHERE cache_key = 'kept-test-old'`).Scan(&left); err != nil || left != 0 {
		t.Fatalf("the answer older than a week is still kept (%d, %v)", left, err)
	}
	var hosts Hosts
	if err := decodeKept(a.Body, &hosts); err != nil || hosts.Workspace.Cluster != "kept-test" {
		t.Fatalf("read back %+v (%v)", hosts, err)
	}
}

func jsonOf(t *testing.T, v any) string {
	t.Helper()
	out, err := json.Marshal(v)
	if err != nil {
		t.Fatal(err)
	}
	return string(out)
}

func waitUntil(t *testing.T, cond func() bool) {
	t.Helper()
	for i := 0; i < 400; i++ {
		if cond() {
			return
		}
		time.Sleep(5 * time.Millisecond)
	}
	t.Fatal("condition not reached")
}
