package artemis

import (
	"context"
	"database/sql"
	"fmt"
	"strings"
	"time"
)

// Security history: when each critical or high vulnerability was first seen
// in a workload and when it went away, so the Security page can say how old
// a finding is, which ones are past their fix window and how long fixing
// takes. The hub's matcher only says what is there now; a runner (one
// replica, under a lease) compares that with what it stored and writes only
// the changes: a new finding, one that went missing, one that came back.
//
// A finding is a workload and a vulnerability, the key decisions use too
// (FindingKey "vuln"). It is resolved once it has been missing for
// securityResolveGrace, so a pod that restarts or a matcher run that is late
// does not close and reopen it. A cluster seen for the first time is dated
// from when each workload started running the image (estimated), not from
// that day, so ages mean something at once.

var securityHistorySchema = []string{
	`CREATE TABLE IF NOT EXISTS observability.observability_security_findings (
		cluster VARCHAR(253) NOT NULL,
		namespace VARCHAR(253) NOT NULL,
		workload VARCHAR(253) NOT NULL,
		vuln VARCHAR(128) NOT NULL,
		severity VARCHAR(16) NOT NULL,
		package VARCHAR(255) NOT NULL DEFAULT '',
		fixed VARCHAR(255) NOT NULL DEFAULT '',
		first_seen TIMESTAMP WITH TIME ZONE NOT NULL,
		estimated BOOLEAN NOT NULL DEFAULT FALSE,
		missing_since TIMESTAMP WITH TIME ZONE,
		resolved_at TIMESTAMP WITH TIME ZONE,
		PRIMARY KEY (cluster, namespace, workload, vuln)
	);`,
	`CREATE INDEX IF NOT EXISTS observability_security_findings_open_idx ON observability.observability_security_findings (cluster, namespace) WHERE resolved_at IS NULL;`,
	`CREATE INDEX IF NOT EXISTS observability_security_findings_resolved_idx ON observability.observability_security_findings (cluster, resolved_at) WHERE resolved_at IS NOT NULL;`,
	`CREATE TABLE IF NOT EXISTS observability.observability_security_tracking (
		cluster VARCHAR(253) PRIMARY KEY,
		since TIMESTAMP WITH TIME ZONE NOT NULL,
		last_pass TIMESTAMP WITH TIME ZONE NOT NULL
	);`,
}

const (
	// securityHistoryEvery: the matcher writes every 10 minutes; the history
	// needs days, not minutes.
	securityHistoryEvery = 30 * time.Minute
	// securityResolveGrace is how long a finding must be missing to count as fixed.
	securityResolveGrace = 2 * time.Hour
	// securityMatchFresh: a matcher older than this proves nothing is gone.
	securityMatchFresh = 2 * time.Hour
	// securityBackfillWindow is how far back a new cluster's image start is read.
	securityBackfillWindow = "30d"
)

// TrackedFinding is one stored finding.
type TrackedFinding struct {
	Namespace  string     `json:"namespace"`
	Workload   string     `json:"workload"`
	Vuln       string     `json:"vuln"`
	Severity   string     `json:"severity"`
	Package    string     `json:"package"`
	Fixed      string     `json:"fixed"`
	FirstSeen  time.Time  `json:"first_seen"`
	Estimated  bool       `json:"estimated"`
	ResolvedAt *time.Time `json:"resolved_at,omitempty"`
}

func (f TrackedFinding) key() string { return f.Namespace + "|" + f.Workload + "|" + f.Vuln }

// SecurityHistoryRunner keeps observability_security_findings current.
type SecurityHistoryRunner struct {
	store    *SQLAdapter
	q        Querier
	interval time.Duration
	now      func() time.Time
	log      func(ctx context.Context, message string, err error)
}

// NewSecurityHistoryRunner reads through metrics' querier and writes to store.
func NewSecurityHistoryRunner(store *SQLAdapter, metrics *Service, log func(ctx context.Context, message string, err error)) *SecurityHistoryRunner {
	if store == nil || metrics == nil || metrics.q == nil {
		return nil
	}
	return &SecurityHistoryRunner{store: store, q: metrics.q, interval: securityHistoryEvery, now: time.Now, log: log}
}

// Run passes until ctx ends.
func (r *SecurityHistoryRunner) Run(ctx context.Context) {
	if r == nil {
		return
	}
	ticker := time.NewTicker(r.interval)
	defer ticker.Stop()
	for {
		if err := r.Pass(ctx); err != nil && ctx.Err() == nil {
			r.log(ctx, "observability security history: pass failed", err)
		}
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
		}
	}
}

// Pass reads every cluster once. A cluster that fails is skipped, not the rest.
func (r *SecurityHistoryRunner) Pass(ctx context.Context) error {
	now := r.now().UTC()
	matched, err := r.q.Query(ctx, "max("+fromMatcher("artemis_vulns_match_timestamp_seconds")+")", now)
	if err != nil {
		return err
	}
	at := sampleTime(matched)
	if at == nil || now.Sub(*at) > securityMatchFresh {
		// Nothing to compare with: leave every finding as it is.
		return nil
	}
	clusters, err := r.q.Query(ctx, "count by (cluster) (last_over_time(artemis_container_image_info[15m]))", now)
	if err != nil {
		return err
	}
	var first error
	for _, c := range clusters {
		cluster := c.Labels["cluster"]
		if !ValidLabel(cluster) {
			continue
		}
		if err := r.passCluster(ctx, cluster, now); err != nil && first == nil {
			first = fmt.Errorf("cluster %s: %w", cluster, err)
		}
	}
	return first
}

// currentFindings is what the matcher says runs in cluster now, by key.
func (r *SecurityHistoryRunner) currentFindings(ctx context.Context, cluster string, now time.Time) (map[string]TrackedFinding, map[string][]string, error) {
	placementsExpr := fmt.Sprintf("max by (namespace, workload, image_id) (last_over_time(artemis_container_image_info{cluster=%s}[15m]))", quote(cluster))
	placements, err := r.q.Query(ctx, placementsExpr, now)
	if err != nil {
		return nil, nil, err
	}
	vulns, err := r.q.Query(ctx, fmt.Sprintf(`max by (image_id, vuln, package, fixed, severity) (%s * on (image_id) group_left () group by (image_id) (%s))`,
		fromMatcher("artemis_image_vulnerability"), placementsExpr), now)
	if err != nil {
		return nil, nil, err
	}
	byImage := map[string][]Sample{}
	for _, v := range vulns {
		byImage[v.Labels["image_id"]] = append(byImage[v.Labels["image_id"]], v)
	}
	out := map[string]TrackedFinding{}
	images := map[string][]string{}
	for _, p := range placements {
		ns, wl, image := p.Labels["namespace"], p.Labels["workload"], p.Labels["image_id"]
		if ns == "" || wl == "" || image == "" {
			continue
		}
		images[ns+"|"+wl] = append(images[ns+"|"+wl], image)
		for _, v := range byImage[image] {
			l := v.Labels
			f := TrackedFinding{Namespace: ns, Workload: wl, Vuln: trimText(l["vuln"], 120), Severity: l["severity"], Package: trimText(l["package"], 250), Fixed: trimText(l["fixed"], 250)}
			if f.Vuln == "" || (f.Severity != "critical" && f.Severity != "high") {
				continue
			}
			if old, ok := out[f.key()]; ok && rankOf(old.Severity) <= rankOf(f.Severity) {
				continue
			}
			out[f.key()] = f
		}
	}
	return out, images, nil
}

// imageSince is when each workload first ran each image, within the backfill window.
func (r *SecurityHistoryRunner) imageSince(ctx context.Context, cluster string, now time.Time) map[string]time.Time {
	expr := fmt.Sprintf("min by (namespace, workload, image_id) (min_over_time(timestamp(artemis_container_image_info{cluster=%s})[%s:6h]))", quote(cluster), securityBackfillWindow)
	samples, err := r.q.Query(ctx, expr, now)
	out := map[string]time.Time{}
	if err != nil {
		r.log(ctx, "observability security history: image start not read, dating from today", err)
		return out
	}
	for _, s := range samples {
		if s.Value > 0 {
			out[s.Labels["namespace"]+"|"+s.Labels["workload"]+"|"+s.Labels["image_id"]] = time.Unix(int64(s.Value), 0).UTC()
		}
	}
	return out
}

func (r *SecurityHistoryRunner) passCluster(ctx context.Context, cluster string, now time.Time) error {
	current, images, err := r.currentFindings(ctx, cluster, now)
	if err != nil {
		return err
	}
	if len(current) == 0 {
		// An empty answer is more often a gap than a clean cluster.
		return nil
	}
	tracked, err := r.store.trackingSince(ctx, cluster)
	if err != nil {
		return err
	}
	open, err := r.store.openFindings(ctx, cluster)
	if err != nil {
		return err
	}
	var since map[string]time.Time
	if tracked == nil {
		since = r.imageSince(ctx, cluster, now)
	}
	var inserts []TrackedFinding
	for k, f := range current {
		if _, ok := open[k]; ok {
			continue
		}
		f.FirstSeen = now
		if tracked == nil {
			for _, image := range images[f.Namespace+"|"+f.Workload] {
				if t, ok := since[f.Namespace+"|"+f.Workload+"|"+image]; ok && t.Before(f.FirstSeen) {
					f.FirstSeen, f.Estimated = t, true
				}
			}
		}
		inserts = append(inserts, f)
	}
	var back, missing, resolve []TrackedFinding
	for k, f := range open {
		_, seen := current[k]
		switch {
		case seen && f.missingSince != nil:
			back = append(back, f.TrackedFinding)
		case !seen && f.missingSince == nil:
			missing = append(missing, f.TrackedFinding)
		case !seen && now.Sub(*f.missingSince) >= securityResolveGrace:
			at := *f.missingSince
			f.ResolvedAt = &at
			resolve = append(resolve, f.TrackedFinding)
		}
	}
	return r.store.applySecurityPass(ctx, cluster, now, tracked == nil, inserts, back, missing, resolve)
}

type openFinding struct {
	TrackedFinding
	missingSince *time.Time
}

func (a *SQLAdapter) trackingSince(ctx context.Context, cluster string) (*time.Time, error) {
	a.ensureSchema(ctx)
	var since time.Time
	err := a.db.QueryRowContext(ctx, `SELECT since FROM observability.observability_security_tracking WHERE cluster = $1`, cluster).Scan(&since)
	if err == sql.ErrNoRows {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	return &since, nil
}

func (a *SQLAdapter) openFindings(ctx context.Context, cluster string) (map[string]openFinding, error) {
	rows, err := a.db.QueryContext(ctx, `SELECT namespace, workload, vuln, severity, first_seen, missing_since
		FROM observability.observability_security_findings WHERE cluster = $1 AND resolved_at IS NULL`, cluster)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[string]openFinding{}
	for rows.Next() {
		var f openFinding
		if err := rows.Scan(&f.Namespace, &f.Workload, &f.Vuln, &f.Severity, &f.FirstSeen, &f.missingSince); err != nil {
			return nil, err
		}
		out[f.key()] = f
	}
	return out, rows.Err()
}

// securityBatch rows per INSERT: 9 parameters a row stays far below Postgres' 65535.
const securityBatch = 500

// applySecurityPass writes one cluster's changes in one transaction.
func (a *SQLAdapter) applySecurityPass(ctx context.Context, cluster string, now time.Time, firstPass bool, inserts, back, missing, resolve []TrackedFinding) error {
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	for start := 0; start < len(inserts); start += securityBatch {
		batch := inserts[start:min(start+securityBatch, len(inserts))]
		values := make([]string, 0, len(batch))
		args := make([]any, 0, len(batch)*9)
		for i, f := range batch {
			n := i * 9
			values = append(values, fmt.Sprintf("($%d,$%d,$%d,$%d,$%d,$%d,$%d,$%d,$%d)", n+1, n+2, n+3, n+4, n+5, n+6, n+7, n+8, n+9))
			args = append(args, cluster, f.Namespace, f.Workload, f.Vuln, f.Severity, f.Package, f.Fixed, f.FirstSeen, f.Estimated)
		}
		// A finding fixed earlier and back now starts a new life.
		if _, err := tx.ExecContext(ctx, `INSERT INTO observability.observability_security_findings
			(cluster, namespace, workload, vuln, severity, package, fixed, first_seen, estimated) VALUES `+strings.Join(values, ",")+`
			ON CONFLICT (cluster, namespace, workload, vuln) DO UPDATE SET severity = EXCLUDED.severity, package = EXCLUDED.package,
				fixed = EXCLUDED.fixed, first_seen = EXCLUDED.first_seen, estimated = EXCLUDED.estimated, missing_since = NULL, resolved_at = NULL`, args...); err != nil {
			return err
		}
	}
	update := func(list []TrackedFinding, set string, value func(TrackedFinding) any) error {
		for _, f := range list {
			if _, err := tx.ExecContext(ctx, `UPDATE observability.observability_security_findings SET `+set+`
				WHERE cluster = $1 AND namespace = $2 AND workload = $3 AND vuln = $4`, cluster, f.Namespace, f.Workload, f.Vuln, value(f)); err != nil {
				return err
			}
		}
		return nil
	}
	if err := update(back, "missing_since = $5", func(TrackedFinding) any { return nil }); err != nil {
		return err
	}
	if err := update(missing, "missing_since = $5", func(TrackedFinding) any { return now }); err != nil {
		return err
	}
	if err := update(resolve, "resolved_at = $5", func(f TrackedFinding) any { return *f.ResolvedAt }); err != nil {
		return err
	}
	if firstPass {
		_, err = tx.ExecContext(ctx, `INSERT INTO observability.observability_security_tracking (cluster, since, last_pass) VALUES ($1, $2, $2)
			ON CONFLICT (cluster) DO UPDATE SET last_pass = EXCLUDED.last_pass`, cluster, now)
	} else {
		_, err = tx.ExecContext(ctx, `UPDATE observability.observability_security_tracking SET last_pass = $2 WHERE cluster = $1`, cluster, now)
	}
	if err != nil {
		return err
	}
	return tx.Commit()
}

// SecurityHistory is a cluster's findings in some namespaces: those open now
// and those resolved since from. since is when the cluster's tracking began.
func (a *SQLAdapter) SecurityHistory(ctx context.Context, cluster string, namespaces []string, from time.Time) (open, resolved []TrackedFinding, since *time.Time, err error) {
	open, resolved = []TrackedFinding{}, []TrackedFinding{}
	since, err = a.trackingSince(ctx, cluster)
	if err != nil || since == nil || len(namespaces) == 0 {
		return open, resolved, since, err
	}
	rows, err := a.db.QueryContext(ctx, `SELECT namespace, workload, vuln, severity, package, fixed, first_seen, estimated, resolved_at
		FROM observability.observability_security_findings
		WHERE cluster = $1 AND namespace = ANY(string_to_array($2, ',')) AND (resolved_at IS NULL OR resolved_at >= $3)`, cluster, strings.Join(namespaces, ","), from)
	if err != nil {
		return nil, nil, nil, err
	}
	defer rows.Close()
	for rows.Next() {
		var f TrackedFinding
		if err := rows.Scan(&f.Namespace, &f.Workload, &f.Vuln, &f.Severity, &f.Package, &f.Fixed, &f.FirstSeen, &f.Estimated, &f.ResolvedAt); err != nil {
			return nil, nil, nil, err
		}
		if f.ResolvedAt == nil {
			open = append(open, f)
		} else {
			resolved = append(resolved, f)
		}
	}
	return open, resolved, since, rows.Err()
}
