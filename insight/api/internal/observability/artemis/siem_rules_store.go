package artemis

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"sort"
	"strconv"
	"strings"
	"time"
)

// siemRulesSchema keeps detection rules (S1): custom rules, on/off per
// workspace, how each rule last ran and what new-value rules have seen.
// Additive only: dev and prod share the database.
var siemRulesSchema = []string{
	`CREATE TABLE IF NOT EXISTS observability.observability_siem_rules (
		id BIGSERIAL PRIMARY KEY,
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		title VARCHAR(200) NOT NULL,
		severity VARCHAR(16) NOT NULL,
		source VARCHAR(32) NOT NULL,
		query TEXT NOT NULL,
		window_minutes INT NOT NULL,
		threshold INT NOT NULL,
		tactic VARCHAR(64) NOT NULL DEFAULT '',
		technique_id VARCHAR(16) NOT NULL DEFAULT '',
		technique VARCHAR(200) NOT NULL DEFAULT '',
		what TEXT NOT NULL DEFAULT '',
		created_by VARCHAR(255) NOT NULL DEFAULT '',
		created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		updated_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		deleted_at TIMESTAMP WITH TIME ZONE
	);`,
	`CREATE INDEX IF NOT EXISTS observability_siem_rules_workspace_idx
		ON observability.observability_siem_rules (cluster, project) WHERE deleted_at IS NULL;`,
	`CREATE TABLE IF NOT EXISTS observability.observability_siem_rule_settings (
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		rule VARCHAR(32) NOT NULL,
		enabled BOOLEAN NOT NULL,
		updated_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		PRIMARY KEY (cluster, project, rule)
	);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_siem_rule_state (
		rule VARCHAR(32) PRIMARY KEY,
		last_run TIMESTAMP WITH TIME ZONE,
		last_ok TIMESTAMP WITH TIME ZONE,
		last_error TEXT NOT NULL DEFAULT '',
		failures INT NOT NULL DEFAULT 0,
		paused_until TIMESTAMP WITH TIME ZONE,
		duration_ms BIGINT NOT NULL DEFAULT 0,
		signals INT NOT NULL DEFAULT 0,
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
	);`,
	// A row with value '' marks when a rule started learning a scope; scope
	// '*' marks a rule that read its first week.
	`CREATE TABLE IF NOT EXISTS observability.observability_siem_seen (
		rule VARCHAR(32) NOT NULL,
		scope VARCHAR(600) NOT NULL,
		value VARCHAR(200) NOT NULL,
		first_seen TIMESTAMP WITH TIME ZONE NOT NULL,
		last_seen TIMESTAMP WITH TIME ZONE NOT NULL,
		PRIMARY KEY (rule, scope, value)
	);`,
}

func init() { Schema = append(Schema, siemRulesSchema...) }

// ErrUnknownSiemRule is a rule that does not exist or belongs to another workspace.
var ErrUnknownSiemRule = errors.New("artemis: unknown rule")

// SiemRuleSetting turns a rule on or off for one workspace.
type SiemRuleSetting struct {
	Cluster   string    `json:"cluster"`
	Project   string    `json:"project"`
	Rule      string    `json:"rule"`
	Enabled   bool      `json:"enabled"`
	UpdatedBy string    `json:"updated_by"`
	UpdatedAt time.Time `json:"updated_at"`
}

// SiemRuleState is how a rule's last runs went.
type SiemRuleState struct {
	Rule        string     `json:"rule"`
	LastRun     *time.Time `json:"last_run,omitempty"`
	LastOK      *time.Time `json:"last_ok,omitempty"`
	LastError   string     `json:"last_error,omitempty"`
	Failures    int        `json:"failures"`
	PausedUntil *time.Time `json:"paused_until,omitempty"`
	DurationMS  int64      `json:"duration_ms"`
	// Signals the last window opened or added to.
	Signals int `json:"signals"`
}

// SiemRuleCount is a rule's signals in a workspace.
type SiemRuleCount struct {
	Open   int `json:"open"`
	Recent int `json:"recent"`
}

func customRuleID(id int64) string { return "CR-" + strconv.FormatInt(id, 10) }

func parseCustomRuleID(id string) (int64, bool) {
	if !siemCustomID.MatchString(id) {
		return 0, false
	}
	n, err := strconv.ParseInt(strings.TrimPrefix(id, "CR-"), 10, 64)
	return n, err == nil && n > 0
}

const siemRuleColumns = `id, cluster, project, title, severity, source, query, window_minutes, threshold,
	tactic, technique_id, technique, what, created_by, updated_by, updated_at`

func scanCustomRule(row interface{ Scan(...any) error }) (SiemDetectionRule, error) {
	var (
		r       SiemDetectionRule
		id      int64
		updated time.Time
	)
	if err := row.Scan(&id, &r.Cluster, &r.Project, &r.Title, &r.Severity, &r.Source, &r.Query, &r.Window, &r.Threshold,
		&r.Tactic, &r.TechniqueID, &r.Technique, &r.What, &r.CreatedBy, &r.UpdatedBy, &updated); err != nil {
		return r, err
	}
	r.ID = customRuleID(id)
	u := updated.UTC()
	r.UpdatedAt = &u
	r.Kind, r.DefaultOn = siemThreshold, true
	scope := "workload"
	if src, ok := siemSourceOf(r.Source); ok {
		scope = src.Scope
	}
	r.Logic = fmt.Sprintf("%d or more matching lines per %s in %d minutes", r.Threshold, scope, r.Window)
	r.Why = "A rule written for this workspace by " + r.CreatedBy + "."
	r.Check, r.Contain = []string{}, []string{}
	return r, nil
}

// CustomSiemRules are a workspace's custom rules, or every workspace's with
// an empty cluster.
func (a *SQLAdapter) CustomSiemRules(ctx context.Context, cluster, project string) ([]SiemDetectionRule, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT `+siemRuleColumns+` FROM observability.observability_siem_rules
		WHERE deleted_at IS NULL AND ($1 = '' OR (cluster = $1 AND project = $2)) ORDER BY id`, cluster, project)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []SiemDetectionRule{}
	for rows.Next() {
		r, err := scanCustomRule(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

func auditSiem(ctx context.Context, tx *sql.Tx, entity, action, actor string, details map[string]any) error {
	encoded, err := json.Marshal(details)
	if err != nil {
		return err
	}
	_, err = tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('observability-siem', $1, $2, $3, $4)`, entity, action, actor, string(encoded))
	return err
}

func ruleDetails(w Workspace, r SiemDetectionRule) map[string]any {
	return map[string]any{"cluster": w.Cluster, "project": w.Project, "title": r.Title, "severity": r.Severity, "source": r.Source,
		"query": r.Query, "window_minutes": r.Window, "threshold": r.Threshold, "tactic": r.Tactic, "technique_id": r.TechniqueID}
}

// CreateSiemRule saves a workspace's new custom rule.
func (a *SQLAdapter) CreateSiemRule(ctx context.Context, w Workspace, r SiemDetectionRule, actor string) (SiemDetectionRule, error) {
	if err := r.Normalize(); err != nil {
		return r, err
	}
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return r, err
	}
	defer tx.Rollback()
	// One writer per workspace at a time, so the limit holds.
	if _, err := tx.ExecContext(ctx, `SELECT pg_advisory_xact_lock(hashtext('observability-siem-rules:' || $1))`, w.Key()); err != nil {
		return r, err
	}
	var count int
	if err := tx.QueryRowContext(ctx, `SELECT COUNT(*) FROM observability.observability_siem_rules
		WHERE cluster = $1 AND project = $2 AND deleted_at IS NULL`, w.Cluster, w.Project).Scan(&count); err != nil {
		return r, err
	}
	if count >= siemMaxCustom {
		return r, invalidRule("a workspace keeps at most %d custom rules", siemMaxCustom)
	}
	row := tx.QueryRowContext(ctx, `INSERT INTO observability.observability_siem_rules
		(cluster, project, title, severity, source, query, window_minutes, threshold, tactic, technique_id, technique, what, created_by, updated_by)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $13) RETURNING `+siemRuleColumns,
		w.Cluster, w.Project, r.Title, r.Severity, r.Source, r.Query, r.Window, r.Threshold, r.Tactic, r.TechniqueID, r.Technique, r.What, actor)
	saved, err := scanCustomRule(row)
	if err != nil {
		return r, err
	}
	if err := auditSiem(ctx, tx, saved.ID, "rule-create", actor, ruleDetails(w, saved)); err != nil {
		return r, err
	}
	return saved, tx.Commit()
}

// UpdateSiemRule changes a workspace's custom rule.
func (a *SQLAdapter) UpdateSiemRule(ctx context.Context, w Workspace, r SiemDetectionRule, actor string) (SiemDetectionRule, error) {
	id, ok := parseCustomRuleID(r.ID)
	if !ok {
		return r, ErrUnknownSiemRule
	}
	if err := r.Normalize(); err != nil {
		return r, err
	}
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return r, err
	}
	defer tx.Rollback()
	row := tx.QueryRowContext(ctx, `UPDATE observability.observability_siem_rules
		SET title = $4, severity = $5, source = $6, query = $7, window_minutes = $8, threshold = $9, tactic = $10,
			technique_id = $11, technique = $12, what = $13, updated_by = $14, updated_at = NOW()
		WHERE id = $1 AND cluster = $2 AND project = $3 AND deleted_at IS NULL RETURNING `+siemRuleColumns,
		id, w.Cluster, w.Project, r.Title, r.Severity, r.Source, r.Query, r.Window, r.Threshold, r.Tactic, r.TechniqueID, r.Technique, r.What, actor)
	saved, err := scanCustomRule(row)
	if errors.Is(err, sql.ErrNoRows) {
		return r, ErrUnknownSiemRule
	}
	if err != nil {
		return r, err
	}
	if err := auditSiem(ctx, tx, saved.ID, "rule-update", actor, ruleDetails(w, saved)); err != nil {
		return r, err
	}
	return saved, tx.Commit()
}

// DeleteSiemRule removes a workspace's custom rule; its signals stay.
func (a *SQLAdapter) DeleteSiemRule(ctx context.Context, w Workspace, ruleID, actor string) error {
	id, ok := parseCustomRuleID(ruleID)
	if !ok {
		return ErrUnknownSiemRule
	}
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	var title string
	err = tx.QueryRowContext(ctx, `UPDATE observability.observability_siem_rules SET deleted_at = NOW(), updated_by = $4, updated_at = NOW()
		WHERE id = $1 AND cluster = $2 AND project = $3 AND deleted_at IS NULL RETURNING title`, id, w.Cluster, w.Project, actor).Scan(&title)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrUnknownSiemRule
	}
	if err != nil {
		return err
	}
	if err := auditSiem(ctx, tx, ruleID, "rule-delete", actor, map[string]any{"cluster": w.Cluster, "project": w.Project, "title": title}); err != nil {
		return err
	}
	return tx.Commit()
}

// SiemRuleSettings are every workspace's choices.
func (a *SQLAdapter) SiemRuleSettings(ctx context.Context) ([]SiemRuleSetting, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT cluster, project, rule, enabled, updated_by, updated_at
		FROM observability.observability_siem_rule_settings ORDER BY cluster, project, rule`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []SiemRuleSetting{}
	for rows.Next() {
		var s SiemRuleSetting
		if err := rows.Scan(&s.Cluster, &s.Project, &s.Rule, &s.Enabled, &s.UpdatedBy, &s.UpdatedAt); err != nil {
			return nil, err
		}
		s.UpdatedAt = s.UpdatedAt.UTC()
		out = append(out, s)
	}
	return out, rows.Err()
}

// SetSiemRuleSetting turns a rule on or off for a workspace.
func (a *SQLAdapter) SetSiemRuleSetting(ctx context.Context, w Workspace, rule string, enabled bool, actor string) error {
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.observability_siem_rule_settings (cluster, project, rule, enabled, updated_by, updated_at)
		VALUES ($1, $2, $3, $4, $5, NOW()) ON CONFLICT (cluster, project, rule)
		DO UPDATE SET enabled = EXCLUDED.enabled, updated_by = EXCLUDED.updated_by, updated_at = NOW()`,
		w.Cluster, w.Project, rule, enabled, actor); err != nil {
		return err
	}
	action := "rule-off"
	if enabled {
		action = "rule-on"
	}
	if err := auditSiem(ctx, tx, rule, action, actor, map[string]any{"cluster": w.Cluster, "project": w.Project}); err != nil {
		return err
	}
	return tx.Commit()
}

// SiemRuleStates are every rule's last runs.
func (a *SQLAdapter) SiemRuleStates(ctx context.Context) (map[string]SiemRuleState, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT rule, last_run, last_ok, last_error, failures, paused_until, duration_ms, signals
		FROM observability.observability_siem_rule_state`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[string]SiemRuleState{}
	for rows.Next() {
		var (
			s                   SiemRuleState
			run, ok, pausedTill sql.NullTime
		)
		if err := rows.Scan(&s.Rule, &run, &ok, &s.LastError, &s.Failures, &pausedTill, &s.DurationMS, &s.Signals); err != nil {
			return nil, err
		}
		s.LastRun, s.LastOK, s.PausedUntil = nullTime(run), nullTime(ok), nullTime(pausedTill)
		out[s.Rule] = s
	}
	return out, rows.Err()
}

func nullTime(t sql.NullTime) *time.Time {
	if !t.Valid {
		return nil
	}
	u := t.Time.UTC()
	return &u
}

// SaveSiemRuleState stores how a rule's run went.
func (a *SQLAdapter) SaveSiemRuleState(ctx context.Context, s SiemRuleState) error {
	a.ensureSchema(ctx)
	_, err := a.db.ExecContext(ctx, `INSERT INTO observability.observability_siem_rule_state
		(rule, last_run, last_ok, last_error, failures, paused_until, duration_ms, signals, updated_at)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NOW()) ON CONFLICT (rule) DO UPDATE SET
		last_run = EXCLUDED.last_run, last_ok = EXCLUDED.last_ok, last_error = EXCLUDED.last_error, failures = EXCLUDED.failures,
		paused_until = EXCLUDED.paused_until, duration_ms = EXCLUDED.duration_ms, signals = EXCLUDED.signals, updated_at = NOW()`,
		s.Rule, s.LastRun, s.LastOK, s.LastError, s.Failures, s.PausedUntil, s.DurationMS, s.Signals)
	return err
}

// SiemSeen is what a new-value rule knows of the scopes given.
func (a *SQLAdapter) SiemSeen(ctx context.Context, rule string, scopes []string) (map[string]*siemKnown, error) {
	out := map[string]*siemKnown{}
	if len(scopes) == 0 {
		return out, nil
	}
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT scope, value, first_seen FROM observability.observability_siem_seen
		WHERE rule = $1 AND scope = ANY(string_to_array($2, E'\x1f'))`, rule, strings.Join(scopes, "\x1f"))
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	for rows.Next() {
		var (
			scope, value string
			first        time.Time
		)
		if err := rows.Scan(&scope, &value, &first); err != nil {
			return nil, err
		}
		k := out[scope]
		if k == nil {
			k = &siemKnown{Values: map[string]bool{}}
			out[scope] = k
		}
		if value == "" {
			k.Since = first.UTC()
		} else {
			k.Values[value] = true
		}
	}
	// A scope with values but no mark (never expected) learns from now on.
	for scope, k := range out {
		if k.Since.IsZero() {
			delete(out, scope)
		}
	}
	return out, rows.Err()
}

// siemLearnedScope marks a rule that read its first week.
const siemLearnedScope = "*"

// SiemLearned says whether a new-value rule has read its first week.
func (a *SQLAdapter) SiemLearned(ctx context.Context, rule string) (bool, error) {
	a.ensureSchema(ctx)
	var found bool
	err := a.db.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM observability.observability_siem_seen
		WHERE rule = $1 AND scope = $2 AND value = '')`, rule, siemLearnedScope).Scan(&found)
	return found, err
}

// RecordSiemSeen remembers values; a scope seen for the first time learns
// from `since`. learned marks the rule's first week as read.
func (a *SQLAdapter) RecordSiemSeen(ctx context.Context, rule string, values []siemSeenValue, since time.Time, learned bool) error {
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	scopes := map[string]bool{}
	type key struct{ scope, value string }
	latest := map[key]time.Time{}
	for _, v := range values {
		scopes[v.Scope] = true
		if v.Value == "" {
			continue // only says the scope is watched
		}
		k := key{v.Scope, v.Value}
		if latest[k].Before(v.At) {
			latest[k] = v.At
		}
	}
	if learned {
		scopes[siemLearnedScope] = true
	}
	names := make([]string, 0, len(scopes))
	for s := range scopes {
		names = append(names, s)
	}
	sort.Strings(names)
	for _, s := range names {
		if _, err := tx.ExecContext(ctx, `INSERT INTO observability.observability_siem_seen (rule, scope, value, first_seen, last_seen)
			VALUES ($1, $2, '', $3, $3) ON CONFLICT (rule, scope, value) DO NOTHING`, rule, s, since); err != nil {
			return err
		}
	}
	for k, at := range latest {
		if _, err := tx.ExecContext(ctx, `INSERT INTO observability.observability_siem_seen (rule, scope, value, first_seen, last_seen)
			VALUES ($1, $2, $3, $4, $4) ON CONFLICT (rule, scope, value) DO UPDATE SET last_seen = GREATEST(observability_siem_seen.last_seen, EXCLUDED.last_seen)`,
			rule, k.scope, k.value, at); err != nil {
			return err
		}
	}
	// Values unused for 30 days are forgotten, so they count as new again.
	if _, err := tx.ExecContext(ctx, `DELETE FROM observability.observability_siem_seen
		WHERE rule = $1 AND value <> '' AND last_seen < NOW() - INTERVAL '30 days'`, rule); err != nil {
		return err
	}
	return tx.Commit()
}

// SiemRuleCounts are each rule's signals in a workspace: open ones, and those
// seen since `since`.
func (a *SQLAdapter) SiemRuleCounts(ctx context.Context, cluster string, namespaces []string, since time.Time) (map[string]SiemRuleCount, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT rule, COUNT(*) FILTER (WHERE status <> 'closed'), COUNT(*) FILTER (WHERE last_seen >= $3)
		FROM observability.observability_siem_signals
		WHERE cluster = $1 AND (namespace = ANY(string_to_array($2, ',')) OR namespace = '') GROUP BY rule`,
		cluster, strings.Join(namespaces, ","), since)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[string]SiemRuleCount{}
	for rows.Next() {
		var (
			rule string
			c    SiemRuleCount
		)
		if err := rows.Scan(&rule, &c.Open, &c.Recent); err != nil {
			return nil, err
		}
		out[rule] = c
	}
	return out, rows.Err()
}

// customRuleExplanations are the custom rules' explanations for signals that
// name them, keyed by rule id.
func (a *SQLAdapter) customRuleExplanations(ctx context.Context, ids []string) map[string]SiemRule {
	out := map[string]SiemRule{}
	nums := []string{}
	for _, id := range ids {
		if n, ok := parseCustomRuleID(id); ok {
			nums = append(nums, strconv.FormatInt(n, 10))
		}
	}
	if len(nums) == 0 {
		return out
	}
	rows, err := a.db.QueryContext(ctx, `SELECT `+siemRuleColumns+` FROM observability.observability_siem_rules
		WHERE id = ANY(string_to_array($1, ',')::bigint[])`, strings.Join(nums, ","))
	if err != nil {
		return out
	}
	defer rows.Close()
	for rows.Next() {
		if r, err := scanCustomRule(rows); err == nil {
			out[r.ID] = r.SiemRule
		}
	}
	return out
}
