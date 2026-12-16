package artemis

import (
	"context"
	"time"
)

// Every deploy starts the API with an empty cache: the first person to open
// Observability then waited for every tab's cold read (the Logs list 15-20 s
// on DemoShop, 2026-12-11). Home records which workspace and range people
// open; a starting API reads the latest of them before it says it is ready,
// while the API it replaces still serves (the Deployment rolls with
// maxUnavailable 0).

var recentViewsSchema = []string{
	`CREATE TABLE IF NOT EXISTS observability.observability_recent_views (
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		range_key VARCHAR(32) NOT NULL,
		siem BOOLEAN NOT NULL DEFAULT FALSE,
		seen_at TIMESTAMP WITH TIME ZONE NOT NULL,
		PRIMARY KEY (cluster, project, range_key, siem)
	);`,
}

// recentViewsKeep is how long a view is kept; older ones are deleted when
// the views are read, once per start.
const recentViewsKeep = 30 * 24 * time.Hour

// RecentView is a workspace and range someone opened, and whether they may
// see security signals (their Home reads them).
type RecentView struct {
	Workspace Workspace
	Range     string
	SIEM      bool
	SeenAt    time.Time
}

// RecordView notes that w was opened over rangeKey at at.
func (a *SQLAdapter) RecordView(ctx context.Context, w Workspace, rangeKey string, siem bool, at time.Time) error {
	a.ensureSchema(ctx)
	_, err := a.db.ExecContext(ctx, `INSERT INTO observability.observability_recent_views (cluster, project, range_key, siem, seen_at)
		VALUES ($1, $2, $3, $4, $5)
		ON CONFLICT (cluster, project, range_key, siem) DO UPDATE SET seen_at = EXCLUDED.seen_at`,
		w.Cluster, w.Project, rangeKey, siem, at.UTC())
	return err
}

// RecentViews returns at most limit views seen since since, the latest first.
func (a *SQLAdapter) RecentViews(ctx context.Context, since time.Time, limit int) ([]RecentView, error) {
	a.ensureSchema(ctx)
	if _, err := a.db.ExecContext(ctx, `DELETE FROM observability.observability_recent_views WHERE seen_at < $1`, time.Now().Add(-recentViewsKeep).UTC()); err != nil {
		return nil, err
	}
	rows, err := a.db.QueryContext(ctx, `SELECT cluster, project, range_key, siem, seen_at
		FROM observability.observability_recent_views
		WHERE seen_at >= $1
		ORDER BY seen_at DESC
		LIMIT $2`, since.UTC(), limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []RecentView{}
	for rows.Next() {
		var v RecentView
		if err := rows.Scan(&v.Workspace.Cluster, &v.Workspace.Project, &v.Range, &v.SIEM, &v.SeenAt); err != nil {
			return nil, err
		}
		out = append(out, v)
	}
	return out, rows.Err()
}
