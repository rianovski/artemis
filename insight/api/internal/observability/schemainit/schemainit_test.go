package schemainit

import (
	"context"
	"database/sql"
	"errors"
	"testing"
	"time"
)

type fakeDB struct {
	failUntil  int // fail every Exec while calls <= failUntil
	calls      int
	statements []string
}

func (f *fakeDB) ExecContext(_ context.Context, query string, _ ...any) (sql.Result, error) {
	f.calls++
	f.statements = append(f.statements, query)
	if f.calls <= f.failUntil {
		return nil, errors.New("permission denied")
	}
	return nil, nil
}

func apply3(r *Runner) {
	r.Exec("CREATE TABLE a ();")
	r.Exec("CREATE TABLE b ();")
	r.Exec("CREATE TABLE c ();")
}

func TestSuccessfulSchemaRunsOnce(t *testing.T) {
	db := &fakeDB{}
	guard := NewGuard("test")

	guard.Ensure(context.Background(), db, apply3)
	guard.Ensure(context.Background(), db, apply3)

	if db.calls != 3 {
		t.Fatalf("expected the schema to run once (3 statements), got %d calls", db.calls)
	}
	if !guard.Ready() {
		t.Fatal("guard should report ready after a clean run")
	}
}

// One statement failing must not stop the ones after it. A permission error on
// CREATE SCHEMA used to be able to take out every table behind it.
func TestOneFailedStatementDoesNotStopTheRest(t *testing.T) {
	db := &fakeDB{failUntil: 1}
	guard := NewGuard("test")

	guard.Ensure(context.Background(), db, apply3)

	if db.calls != 3 {
		t.Fatalf("expected all 3 statements attempted, got %d", db.calls)
	}
	if guard.Ready() {
		t.Fatal("a run with a failure must not be recorded as ready")
	}
}

// This is the regression the whole package exists for. sync.Once remembered a
// transient first-call failure forever: the process would serve a schema-less
// database until someone restarted it.
func TestTransientFailureIsRetriedAndHeals(t *testing.T) {
	db := &fakeDB{failUntil: 3} // the entire first attempt fails
	guard := NewGuard("test")
	now := time.Now()
	guard.now = func() time.Time { return now }

	guard.Ensure(context.Background(), db, apply3)
	if guard.Ready() {
		t.Fatal("guard should not be ready after a failed attempt")
	}

	// Too soon: a broken database must not be re-hit on every request.
	guard.Ensure(context.Background(), db, apply3)
	if db.calls != 3 {
		t.Fatalf("expected the retry to be throttled, got %d calls", db.calls)
	}

	// Past the throttle, the database is healthy again.
	now = now.Add(DefaultRetryAfter + time.Second)
	guard.Ensure(context.Background(), db, apply3)
	if db.calls != 6 {
		t.Fatalf("expected a retry after the throttle window, got %d calls", db.calls)
	}
	if !guard.Ready() {
		t.Fatal("guard should heal once the database accepts the schema")
	}

	// And having healed, it stops running.
	now = now.Add(time.Hour)
	guard.Ensure(context.Background(), db, apply3)
	if db.calls != 6 {
		t.Fatalf("expected no further runs after success, got %d calls", db.calls)
	}
}

func TestSummarizeNamesTheStatementNotItsBody(t *testing.T) {
	got := summarize("\n\t\t\tCREATE TABLE lab_pm.constellation_edges (\n\t\t\t\tid SERIAL\n\t\t\t);\n")
	if got != "CREATE TABLE lab_pm.constellation_edges (" {
		t.Fatalf("unexpected summary %q", got)
	}
}

func TestRunnerReportsFirstError(t *testing.T) {
	db := &fakeDB{failUntil: 2}
	runner := &Runner{ctx: context.Background(), db: db}
	apply3(runner)

	if runner.Err() == nil {
		t.Fatal("expected the first failure to be retained")
	}
	if runner.failures != 2 {
		t.Fatalf("expected 2 failures, got %d", runner.failures)
	}
	if runner.firstStatement != "CREATE TABLE a ();" {
		t.Fatalf("expected the first failing statement, got %q", runner.firstStatement)
	}
}
