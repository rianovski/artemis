package observability

import (
	"context"
	"database/sql"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	_ "github.com/jackc/pgx/v5/stdlib"

	"artemis-insight/internal/observability/artemis"
)

func TestEnabledOnlyWhenExactlyTrue(t *testing.T) {
	for value, want := range map[string]bool{"true": true, " true ": true, "": false, "1": false, "TRUE": false, "yes": false} {
		got := Enabled(func(string) string { return value })
		if got != want {
			t.Errorf("Enabled(%q) = %v, want %v", value, got, want)
		}
	}
}

// Every table the module's SQL names must be created by AllSchema, which is
// what Artemis Insight runs at startup. A table only some store ensures lazily would
// work in tests and fail on the first read in a fresh database.
func TestEveryTableTheModuleUsesIsCreated(t *testing.T) {
	created := map[string]bool{}
	create := regexp.MustCompile(`(?i)CREATE TABLE IF NOT EXISTS (observability\.[a-z_]+)`)
	for _, statement := range artemis.AllSchema() {
		for _, m := range create.FindAllStringSubmatch(statement, -1) {
			created[m[1]] = true
		}
	}
	files, err := filepath.Glob("artemis/*.go")
	if err != nil {
		t.Fatal(err)
	}
	used := regexp.MustCompile(`observability\.(observability_[a-z_]+)`)
	seen := 0
	for _, file := range files {
		if strings.HasSuffix(file, "_test.go") {
			continue
		}
		source, err := os.ReadFile(file)
		if err != nil {
			t.Fatal(err)
		}
		for _, m := range used.FindAllStringSubmatch(string(source), -1) {
			seen++
			if !created["observability."+m[1]] {
				t.Errorf("%s uses observability.%s, which AllSchema never creates", file, m[1])
			}
		}
	}
	if seen < 50 {
		t.Fatalf("found only %d table references: has the SQL changed shape?", seen)
	}
}

func testDB(t *testing.T) *sql.DB {
	t.Helper()
	dsn := os.Getenv("ARTEMIS_TEST_DATABASE_URL")
	if dsn == "" {
		t.Skip("ARTEMIS_TEST_DATABASE_URL not set; skipping Postgres test")
	}
	db, err := sql.Open("pgx", dsn)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = db.Close() })
	return db
}

func TestMigrateTwiceCreatesEveryTable(t *testing.T) {
	db := testDB(t)
	ctx := context.Background()
	for i := 0; i < 2; i++ {
		if err := Migrate(ctx, db); err != nil {
			t.Fatalf("migrate %d: %v", i+1, err)
		}
	}
	var tables int
	if err := db.QueryRowContext(ctx, `SELECT count(*) FROM information_schema.tables WHERE table_schema = 'observability'`).Scan(&tables); err != nil {
		t.Fatal(err)
	}
	if tables < 25 {
		t.Fatalf("observability schema has %d tables", tables)
	}
}

// Two replicas start the same job; only one may run it at a time, and the
// other takes over once the holder stops. Which one wins first is up to
// Postgres, so the test stops whichever holds the lease.
func TestLeaseRunsAJobOnOneReplicaAtATime(t *testing.T) {
	db := testDB(t)
	const retry = 100 * time.Millisecond
	const key = 74219999

	var running, maxRunning, runs atomic.Int32
	var holder atomic.Int32 // replica number running the job, 0 = none
	jobFor := func(replica int32) func(context.Context) {
		return func(ctx context.Context) {
			runs.Add(1)
			holder.Store(replica)
			now := running.Add(1)
			for {
				if m := maxRunning.Load(); now <= m || maxRunning.CompareAndSwap(m, now) {
					break
				}
			}
			<-ctx.Done()
			running.Add(-1)
		}
	}
	ctxs := map[int32]context.CancelFunc{}
	for _, replica := range []int32{1, 2} {
		ctx, cancel := context.WithCancel(context.Background())
		ctxs[replica] = cancel
		defer cancel()
		go runWithLease(ctx, db, key, "test", retry, jobFor(replica))
	}
	time.Sleep(700 * time.Millisecond)
	first := holder.Load()
	if maxRunning.Load() != 1 || runs.Load() != 1 || first == 0 {
		t.Fatalf("running at once = %d, runs = %d, holder = %d; want 1, 1 and a holder", maxRunning.Load(), runs.Load(), first)
	}
	ctxs[first]()
	deadline := time.Now().Add(3 * time.Second)
	for runs.Load() < 2 && time.Now().Before(deadline) {
		time.Sleep(50 * time.Millisecond)
	}
	if runs.Load() != 2 || maxRunning.Load() != 1 || holder.Load() == first {
		t.Fatalf("after the holder stopped: runs = %d, running at once = %d, holder = %d (was %d)",
			runs.Load(), maxRunning.Load(), holder.Load(), first)
	}
}

func TestControlPlaneIsOnlyServedWhenSwitchedOn(t *testing.T) {
	for _, value := range []string{"false", " false "} {
		t.Setenv("ARTEMIS_OBSERVABILITY_CONTROL_PLANE", value)
		public := New(nil, nil).PublicHandler()
		for _, route := range []string{"enroll", "renew", "control", "revoked", "hub-control"} {
			recorder := httptest.NewRecorder()
			public.ServeHTTP(recorder, httptest.NewRequest(http.MethodPost, PublicPath+route, strings.NewReader(`{}`)))
			if recorder.Code != http.StatusNotFound {
				t.Fatalf("control plane %q: %s = %d, agents' routes must not be served", value, route, recorder.Code)
			}
		}
		// The SDKs and their debug files are served either way.
		recorder := httptest.NewRecorder()
		public.ServeHTTP(recorder, httptest.NewRequest(http.MethodGet, PublicPath+"mobile/symbols", nil))
		if recorder.Code != http.StatusMethodNotAllowed {
			t.Fatalf("control plane %q: GET mobile/symbols = %d, want 405 (served, POST only)", value, recorder.Code)
		}
	}
	for _, value := range []string{"", "true", "TRUE"} {
		t.Setenv("ARTEMIS_OBSERVABILITY_CONTROL_PLANE", value)
		if New(nil, nil).PublicHandler() == nil {
			t.Fatalf("control plane %q: agents' routes must be served", value)
		}
	}
	t.Setenv("ARTEMIS_OBSERVABILITY_CONTROL_PLANE", "")
	public := New(nil, nil).PublicHandler()
	if public == nil {
		t.Fatal("control plane on: agents' routes must be served")
	}
	// Without the signing CA an enrollment is refused, never a crash.
	recorder := httptest.NewRecorder()
	public.ServeHTTP(recorder, httptest.NewRequest(http.MethodPost, PublicPath+"hub-control", strings.NewReader(`{}`)))
	if recorder.Code != http.StatusForbidden {
		t.Fatalf("hub-control without a key = %d, want 403", recorder.Code)
	}
}

func TestSecretReadsTheValueOrItsFile(t *testing.T) {
	path := filepath.Join(t.TempDir(), "bundle.pem")
	if err := os.WriteFile(path, []byte("from-file"), 0o600); err != nil {
		t.Fatal(err)
	}
	values := map[string]string{"A": "from-env", "A_FILE": path, "B_FILE": path, "C_FILE": filepath.Join(t.TempDir(), "missing")}
	m := &Module{env: func(k string) string { return values[k] }}
	if got := m.secret("A"); got != "from-env" {
		t.Fatalf("A = %q: the value wins over its file", got)
	}
	if got := m.secret("B"); got != "from-file" {
		t.Fatalf("B = %q, want the file's contents", got)
	}
	if got := m.secret("C"); got != "" {
		t.Fatalf("C = %q: an unreadable file is no value", got)
	}
	if got := m.secret("D"); got != "" {
		t.Fatalf("D = %q, want empty", got)
	}
}
