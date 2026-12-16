// Package schemainit runs the additive CREATE/ALTER statements an adapter needs
// before it can read or write, without the two failure modes the hand-rolled
// version of this had in every adapter that grew one.
//
// The first was silence. Every statement ran as `_, _ = db.ExecContext(...)`,
// so a table that failed to appear was indistinguishable from one that
// appeared. That is how lab_pm.constellation_edges went missing: the
// graph endpoint answered "relation does not exist" to anyone who called it,
// and nobody called it, so the CREATE that never worked went unnoticed for
// weeks. Statements here still do not abort each other -- a permission error
// on CREATE SCHEMA must not take down a route family whose tables already
// exist -- but a failure is now logged with the statement that caused it.
//
// The second was sync.Once. A database that was briefly unreachable during the
// very first request left the adapter believing its schema was ready for the
// remaining lifetime of the process, and only a restart could change its mind.
// A Guard retries instead, throttled so a persistently broken database is not
// re-attempted on every single request.
package schemainit

import (
	"context"
	"database/sql"
	"log/slog"
	"strings"
	"sync"
	"time"
)

// DefaultRetryAfter is how long a Guard waits before trying a failed schema
// again. Short enough that a database restart heals without a redeploy, long
// enough that a genuinely broken one is not hammered once per request.
const DefaultRetryAfter = 30 * time.Second

// Execer is the slice of *sql.DB that applying a schema needs.
type Execer interface {
	ExecContext(ctx context.Context, query string, args ...any) (sql.Result, error)
}

// Guard ensures a schema is applied at most once *successfully*, and retries
// after DefaultRetryAfter when it is not. The zero value is not usable; call
// NewGuard.
type Guard struct {
	name       string
	retryAfter time.Duration

	mu      sync.Mutex
	ready   bool
	lastTry time.Time

	// now is a seam for tests; nil means time.Now.
	now func() time.Time
}

// NewGuard returns a Guard labelled with name, which appears in the log line a
// failure produces so an operator can tell which adapter could not set itself
// up.
func NewGuard(name string) *Guard {
	return &Guard{name: name, retryAfter: DefaultRetryAfter}
}

func (g *Guard) clock() time.Time {
	if g.now != nil {
		return g.now()
	}
	return time.Now()
}

// Ensure applies the schema unless a previous call already succeeded, or a
// previous call failed too recently to be worth retrying. apply is handed a
// Runner that records failures instead of stopping at the first one.
func (g *Guard) Ensure(ctx context.Context, db Execer, apply func(*Runner)) {
	g.mu.Lock()
	defer g.mu.Unlock()

	if g.ready {
		return
	}
	now := g.clock()
	if !g.lastTry.IsZero() && now.Sub(g.lastTry) < g.retryAfter {
		return
	}
	g.lastTry = now

	runner := &Runner{ctx: ctx, db: db}
	apply(runner)

	if runner.failures == 0 {
		g.ready = true
		return
	}
	// One line per attempt, not one per failed statement: a database that
	// rejects the whole schema would otherwise write a paragraph every
	// DefaultRetryAfter. The first failing statement is the one worth naming.
	slog.Default().Warn("schema initialization incomplete",
		slog.String("component", g.name),
		slog.Int("statements", runner.attempted),
		slog.Int("failed", runner.failures),
		slog.String("first_failed_statement", runner.firstStatement),
		slog.String("error", runner.firstError()))
}

// Ready reports whether the schema has been applied successfully. It exists so
// a status endpoint can say "this is not set up" rather than reporting an empty
// table as an empty result.
func (g *Guard) Ready() bool {
	g.mu.Lock()
	defer g.mu.Unlock()
	return g.ready
}

// Runner applies statements, remembering the first failure rather than
// returning it, so one statement that cannot run does not prevent the rest.
type Runner struct {
	ctx context.Context
	db  Execer

	attempted      int
	failures       int
	firstErr       error
	firstStatement string
}

// Exec runs one statement. A failure is recorded and execution continues.
// Parameters are passed through, so a seed that has to cast its arguments can
// still be written as one statement.
func (r *Runner) Exec(statement string, args ...any) {
	r.attempted++
	if _, err := r.db.ExecContext(r.ctx, statement, args...); err != nil {
		r.failures++
		if r.firstErr == nil {
			r.firstErr = err
			r.firstStatement = summarize(statement)
		}
	}
}

// Err returns the first failure, or nil when every statement ran.
func (r *Runner) Err() error { return r.firstErr }

func (r *Runner) firstError() string {
	if r.firstErr == nil {
		return ""
	}
	return r.firstErr.Error()
}

// summarize reduces a multi-line CREATE to the one line that identifies it, so
// the log names the table rather than reprinting its whole definition.
func summarize(statement string) string {
	for _, line := range strings.Split(statement, "\n") {
		line = strings.TrimSpace(line)
		if line != "" {
			return line
		}
	}
	return ""
}
