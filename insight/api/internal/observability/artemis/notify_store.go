package artemis

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"strings"
	"time"
)

// notifySchema is appended to Schema (and to init_db.py's Observability block).
var notifySchema = []string{
	`CREATE TABLE IF NOT EXISTS observability.observability_notify_settings (
		id SMALLINT PRIMARY KEY DEFAULT 1 CHECK (id = 1),
		enabled BOOLEAN NOT NULL DEFAULT FALSE,
		revision BIGINT NOT NULL DEFAULT 0,
		updated_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_at TIMESTAMP WITH TIME ZONE
	);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_notify_routes (
		team_id VARCHAR(64) PRIMARY KEY,
		chat_id VARCHAR(512) NOT NULL,
		updated_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
	);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_notify_outbox (
		id BIGSERIAL PRIMARY KEY,
		event_id VARCHAR(64) NOT NULL,
		monitor_id BIGINT NOT NULL,
		monitor_name VARCHAR(120) NOT NULL DEFAULT '',
		group_key VARCHAR(200) NOT NULL DEFAULT '',
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		team_id VARCHAR(64) NOT NULL,
		channel VARCHAR(8) NOT NULL,
		recipient VARCHAR(512) NOT NULL,
		severity VARCHAR(16) NOT NULL,
		title VARCHAR(300) NOT NULL,
		body TEXT NOT NULL,
		dedupe_key VARCHAR(64) NOT NULL,
		status VARCHAR(16) NOT NULL DEFAULT 'held',
		attempts INTEGER NOT NULL DEFAULT 0,
		last_error VARCHAR(300) NOT NULL DEFAULT '',
		claimed_at TIMESTAMP WITH TIME ZONE,
		created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		sent_at TIMESTAMP WITH TIME ZONE
	);`,
	`CREATE INDEX IF NOT EXISTS observability_notify_outbox_status_idx
		ON observability.observability_notify_outbox (status, created_at);`,
	`CREATE INDEX IF NOT EXISTS observability_notify_outbox_dedupe_idx
		ON observability.observability_notify_outbox (dedupe_key, created_at DESC);`,
}

func init() {
	notifySchema = append(append(notifySchema, notifyChannelSchema...), silenceSchema...)
	Schema = append(Schema, notifySchema...)
}

// NotifySettings reads the switch. No row is off.
func (a *SQLAdapter) NotifySettings(ctx context.Context) (NotifySettings, error) {
	a.ensureSchema(ctx)
	return readNotifySettings(ctx, a.db)
}

func readNotifySettings(ctx context.Context, db rowQuerier) (NotifySettings, error) {
	var (
		s  NotifySettings
		at sql.NullTime
	)
	err := db.QueryRowContext(ctx, `SELECT enabled, revision, updated_by, updated_at
		FROM observability.observability_notify_settings WHERE id = 1`).Scan(&s.Enabled, &s.Revision, &s.UpdatedBy, &at)
	if errors.Is(err, sql.ErrNoRows) {
		return NotifySettings{}, nil
	}
	if err != nil {
		return NotifySettings{}, err
	}
	if at.Valid {
		s.UpdatedAt = &at.Time
	}
	return s, nil
}

// SetNotifyEnabled flips the switch as a new revision, audited.
func (a *SQLAdapter) SetNotifyEnabled(ctx context.Context, enabled bool, by string) (NotifySettings, error) {
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return NotifySettings{}, err
	}
	defer tx.Rollback()
	before, err := readNotifySettings(ctx, tx)
	if err != nil {
		return NotifySettings{}, err
	}
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.observability_notify_settings (id, enabled, revision, updated_by, updated_at)
		VALUES (1, $1, 1, $2, NOW())
		ON CONFLICT (id) DO UPDATE SET enabled = EXCLUDED.enabled,
			revision = observability.observability_notify_settings.revision + 1,
			updated_by = EXCLUDED.updated_by, updated_at = NOW()`, enabled, by); err != nil {
		return NotifySettings{}, err
	}
	after, err := readNotifySettings(ctx, tx)
	if err != nil {
		return NotifySettings{}, err
	}
	if err := auditNotify(ctx, tx, "switch", by, map[string]any{"revision": after.Revision, "before": before.Enabled, "after": after.Enabled}); err != nil {
		return NotifySettings{}, err
	}
	return after, tx.Commit()
}

type notifyExecer interface {
	ExecContext(ctx context.Context, query string, args ...any) (sql.Result, error)
}

func auditNotify(ctx context.Context, db notifyExecer, entity, by string, details map[string]any) error {
	encoded, err := json.Marshal(details)
	if err != nil {
		return err
	}
	_, err = db.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('artemis-notify', $1, 'update', $2, $3)`, entity, by, string(encoded))
	return err
}

// NotifyRoutes lists every team's route.
func (a *SQLAdapter) NotifyRoutes(ctx context.Context) ([]NotifyRoute, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT team_id, chat_id, updated_by, updated_at
		FROM observability.observability_notify_routes ORDER BY team_id`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []NotifyRoute{}
	for rows.Next() {
		var r NotifyRoute
		var at time.Time
		if err := rows.Scan(&r.TeamID, &r.ChatID, &r.UpdatedBy, &at); err != nil {
			return nil, err
		}
		r.UpdatedAt = &at
		out = append(out, r)
	}
	return out, rows.Err()
}

// SaveNotifyRoute stores a team's route, audited.
func (a *SQLAdapter) SaveNotifyRoute(ctx context.Context, route NotifyRoute, by string) error {
	if err := route.Validate(); err != nil {
		return err
	}
	a.ensureSchema(ctx)
	route.TeamID, route.ChatID = strings.TrimSpace(route.TeamID), strings.TrimSpace(route.ChatID)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.observability_notify_routes (team_id, chat_id, updated_by, updated_at)
		VALUES ($1, $2, $3, NOW())
		ON CONFLICT (team_id) DO UPDATE SET chat_id = EXCLUDED.chat_id,
			updated_by = EXCLUDED.updated_by, updated_at = NOW()`, route.TeamID, route.ChatID, by); err != nil {
		return err
	}
	if err := auditNotify(ctx, tx, "route:"+route.TeamID, by, map[string]any{"team": route.TeamID, "chat_set": true}); err != nil {
		return err
	}
	return tx.Commit()
}

// DeleteNotifyRoute removes a team's route, audited.
func (a *SQLAdapter) DeleteNotifyRoute(ctx context.Context, team, by string) error {
	a.ensureSchema(ctx)
	team = strings.TrimSpace(team)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if _, err := tx.ExecContext(ctx, `DELETE FROM observability.observability_notify_routes WHERE team_id = $1`, team); err != nil {
		return err
	}
	if err := auditNotify(ctx, tx, "route:"+team, by, map[string]any{"team": team, "removed": true}); err != nil {
		return err
	}
	return tx.Commit()
}

// WorkspaceTeams lists the web teams a workspace is open to.
func (a *SQLAdapter) WorkspaceTeams(ctx context.Context, w Workspace) ([]string, error) {
	if err := a.ensureWorkspaces(ctx); err != nil {
		return nil, err
	}
	rows, err := a.db.QueryContext(ctx, `SELECT DISTINCT t.team_id FROM observability.observability_workspace_teams t
		JOIN observability.observability_projects p ON p.workspace_id = t.workspace_id
		WHERE p.cluster = $1 AND p.project = $2 ORDER BY t.team_id`, w.Cluster, w.Project)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []string{}
	for rows.Next() {
		var team string
		if err := rows.Scan(&team); err != nil {
			return nil, err
		}
		out = append(out, team)
	}
	return out, rows.Err()
}

// NotifyTeams lists every team that has a workspace or a route, for the page.
func (a *SQLAdapter) NotifyTeams(ctx context.Context) ([]string, error) {
	if err := a.ensureWorkspaces(ctx); err != nil {
		return nil, err
	}
	rows, err := a.db.QueryContext(ctx, `SELECT team_id FROM observability.observability_workspace_teams
		UNION SELECT team_id FROM observability.observability_notify_routes ORDER BY team_id`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []string{}
	for rows.Next() {
		var team string
		if err := rows.Scan(&team); err != nil {
			return nil, err
		}
		out = append(out, team)
	}
	return out, rows.Err()
}

const notifyColumns = `id, event_id, monitor_id, monitor_name, group_key, cluster, project, team_id, channel, channel_id, channel_name, recipient,
	severity, title, body, dedupe_key, status, attempts, last_error, created_at, sent_at`

func scanNotifyRows(rows *sql.Rows) ([]NotifyOutboxRow, error) {
	defer rows.Close()
	out := []NotifyOutboxRow{}
	for rows.Next() {
		var (
			r    NotifyOutboxRow
			sent sql.NullTime
		)
		if err := rows.Scan(&r.ID, &r.EventID, &r.MonitorID, &r.Monitor, &r.Group, &r.Cluster, &r.Project, &r.Team, &r.Channel, &r.ChannelID, &r.ChannelName, &r.Recipient,
			&r.Severity, &r.Title, &r.Body, &r.DedupeKey, &r.Status, &r.Attempts, &r.LastError, &r.CreatedAt, &sent); err != nil {
			return nil, err
		}
		if sent.Valid {
			r.SentAt = &sent.Time
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

// NotifyOutbox lists the newest rows.
func (a *SQLAdapter) NotifyOutbox(ctx context.Context, limit int) ([]NotifyOutboxRow, error) {
	a.ensureSchema(ctx)
	if limit <= 0 || limit > notifyListLimit {
		limit = notifyListLimit
	}
	rows, err := a.db.QueryContext(ctx, `SELECT `+notifyColumns+` FROM observability.observability_notify_outbox
		ORDER BY created_at DESC, id DESC LIMIT $1`, limit)
	if err != nil {
		return nil, err
	}
	return scanNotifyRows(rows)
}

// EnqueueNotifications writes rows in one transaction, skipping a row whose
// monitor, group, team, channel and severity already has one newer than
// dedupeSince (a flapping group is one message). What was silenced holds back only what is
// silenced too.
func (a *SQLAdapter) EnqueueNotifications(ctx context.Context, rows []NotifyOutboxRow, dedupeSince time.Time) error {
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	for _, r := range rows {
		status := NotifyHeld
		if r.Status == NotifyPending || r.Status == NotifySilenced {
			status = r.Status
		}
		if _, err := tx.ExecContext(ctx, `INSERT INTO observability.observability_notify_outbox
			(event_id, monitor_id, monitor_name, group_key, cluster, project, team_id, channel, recipient, severity, title, body, dedupe_key, status, channel_id, channel_name, last_error)
			SELECT $1::text, $2::bigint, $3::text, $4::text, $5::text, $6::text, $7::text, $8::text, $9::text, $10::text, $11::text, $12::text, $13::text, $14::text, $16::bigint, $17::text, $18::text
			WHERE NOT EXISTS (SELECT 1 FROM observability.observability_notify_outbox
				WHERE dedupe_key = $13::text AND created_at > $15::timestamptz AND status <> 'failed' AND (status = 'silenced') = ($14::text = 'silenced'))`,
			r.EventID, r.MonitorID, r.Monitor, r.Group, r.Cluster, r.Project, r.Team, r.Channel, r.Recipient, r.Severity, r.Title, r.Body, r.DedupeKey, status, dedupeSince, r.ChannelID, r.ChannelName, clipText(r.LastError, 300)); err != nil {
			return err
		}
	}
	return tx.Commit()
}

// ClaimPendingNotifications leases pending rows that have attempts left. Held
// rows are never selected.
func (a *SQLAdapter) ClaimPendingNotifications(ctx context.Context, now time.Time, limit int) ([]NotifyOutboxRow, error) {
	a.ensureSchema(ctx)
	// A PagerDuty alert that is tried again after the group's next change was
	// written would reopen what that change ended.
	if _, err := a.db.ExecContext(ctx, `UPDATE observability.observability_notify_outbox o
		SET status = 'failed', last_error = LEFT('replaced by a newer change; ' || last_error, 300)
		WHERE o.status = 'pending' AND o.channel = 'pagerduty' AND o.attempts > 0 AND EXISTS (
			SELECT 1 FROM observability.observability_notify_outbox later
			WHERE later.id > o.id AND later.channel_id = o.channel_id AND later.monitor_id = o.monitor_id
			AND later.group_key = o.group_key AND later.status IN ('pending', 'sent'))`); err != nil {
		return nil, err
	}
	rows, err := a.db.QueryContext(ctx, `UPDATE observability.observability_notify_outbox SET claimed_at = $1
		WHERE status = 'pending' AND id IN (
			SELECT id FROM observability.observability_notify_outbox
			WHERE status = 'pending' AND attempts < $2 AND (claimed_at IS NULL OR claimed_at < $3)
			ORDER BY id LIMIT $4 FOR UPDATE SKIP LOCKED)
		RETURNING `+notifyColumns, now, notifyMaxAttempts, now.Add(-notifyLease), limit)
	if err != nil {
		return nil, err
	}
	return scanNotifyRows(rows)
}

// FinishNotification records an attempt: sent, retried, or failed after the last.
func (a *SQLAdapter) FinishNotification(ctx context.Context, id int64, sent bool, reason string) error {
	if sent {
		_, err := a.db.ExecContext(ctx, `UPDATE observability.observability_notify_outbox
			SET status = 'sent', attempts = attempts + 1, sent_at = NOW(), last_error = '' WHERE id = $1 AND status = 'pending'`, id)
		return err
	}
	_, err := a.db.ExecContext(ctx, `UPDATE observability.observability_notify_outbox
		SET attempts = attempts + 1, last_error = $2,
			status = CASE WHEN attempts + 1 >= $3 THEN 'failed' ELSE 'pending' END
		WHERE id = $1 AND status = 'pending'`, id, clipText(reason, 300), notifyMaxAttempts)
	return err
}

// ExpirePendingNotifications fails pending rows older than before.
func (a *SQLAdapter) ExpirePendingNotifications(ctx context.Context, before time.Time) error {
	a.ensureSchema(ctx)
	_, err := a.db.ExecContext(ctx, `UPDATE observability.observability_notify_outbox
		SET status = 'failed', last_error = 'not sent in time' WHERE status = 'pending' AND created_at < $1`, before)
	return err
}

// PruneNotifications deletes rows older than before.
func (a *SQLAdapter) PruneNotifications(ctx context.Context, before time.Time) error {
	_, err := a.db.ExecContext(ctx, `DELETE FROM observability.observability_notify_outbox WHERE created_at < $1`, before)
	return err
}

var _ NotifyStore = (*SQLAdapter)(nil)
