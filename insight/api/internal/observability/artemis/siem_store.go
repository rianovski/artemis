package artemis

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"
)

// siemSchema is appended to Schema (and to init_db.py's Observability block).
var siemSchema = []string{
	`CREATE TABLE IF NOT EXISTS observability.observability_siem_signals (
		id BIGSERIAL PRIMARY KEY,
		cluster VARCHAR(253) NOT NULL,
		namespace VARCHAR(253) NOT NULL,
		workload VARCHAR(253) NOT NULL,
		rule VARCHAR(32) NOT NULL,
		severity VARCHAR(16) NOT NULL,
		status VARCHAR(16) NOT NULL DEFAULT 'open',
		resolution VARCHAR(20) NOT NULL DEFAULT '',
		assignee VARCHAR(255) NOT NULL DEFAULT '',
		suppressed_until TIMESTAMP WITH TIME ZONE,
		first_seen TIMESTAMP WITH TIME ZONE NOT NULL,
		last_seen TIMESTAMP WITH TIME ZONE NOT NULL,
		matches BIGINT NOT NULL DEFAULT 0,
		suppressed_matches BIGINT NOT NULL DEFAULT 0,
		entities JSONB NOT NULL DEFAULT '{}'::jsonb,
		samples JSONB NOT NULL DEFAULT '[]'::jsonb,
		created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
	);`,
	`CREATE INDEX IF NOT EXISTS observability_siem_signals_group_idx
		ON observability.observability_siem_signals (cluster, namespace, workload, rule, id DESC);`,
	`CREATE INDEX IF NOT EXISTS observability_siem_signals_seen_idx
		ON observability.observability_siem_signals (cluster, last_seen DESC);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_siem_signal_events (
		id BIGSERIAL PRIMARY KEY,
		signal_id BIGINT NOT NULL REFERENCES observability.observability_siem_signals (id) ON DELETE CASCADE,
		at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		actor VARCHAR(255) NOT NULL DEFAULT '',
		kind VARCHAR(20) NOT NULL,
		detail TEXT NOT NULL DEFAULT ''
	);`,
	`CREATE INDEX IF NOT EXISTS observability_siem_signal_events_signal_idx
		ON observability.observability_siem_signal_events (signal_id, at);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_siem_cursor (
		source VARCHAR(32) PRIMARY KEY,
		ingested_until TIMESTAMP WITH TIME ZONE NOT NULL,
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
	);`,
	// When detection rules fired, for the Detections chart (siem_trend.go):
	// one row per signal and window that found something, at its newest
	// detection. The agents' detections are lines in the log store.
	`CREATE TABLE IF NOT EXISTS observability.observability_siem_rule_detections (
		signal_id BIGINT NOT NULL REFERENCES observability.observability_siem_signals (id) ON DELETE CASCADE,
		at TIMESTAMP WITH TIME ZONE NOT NULL,
		severity VARCHAR(16) NOT NULL,
		detections BIGINT NOT NULL,
		PRIMARY KEY (signal_id, at)
	);`,
	`CREATE INDEX IF NOT EXISTS observability_siem_rule_detections_at_idx
		ON observability.observability_siem_rule_detections (at);`,
}

func init() { Schema = append(Schema, siemSchema...) }

// siemRetention: closed signals are deleted a year after their last
// detection, and a rule's detection a year after it was counted.
const siemRetention = "365 days"

// SiemCursor is where the last pass stopped reading, nil before the first.
func (a *SQLAdapter) SiemCursor(ctx context.Context, source string) (*time.Time, error) {
	a.ensureSchema(ctx)
	var at time.Time
	err := a.db.QueryRowContext(ctx, `SELECT ingested_until FROM observability.observability_siem_cursor WHERE source = $1`, source).Scan(&at)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	at = at.UTC()
	return &at, nil
}

// IngestSiem stores a pass's batches and moves the cursor in one transaction,
// so a pass that fails is read again whole. It returns how many signals it
// opened.
func (a *SQLAdapter) IngestSiem(ctx context.Context, source string, until time.Time, batches []siemBatch, now time.Time) (int, error) {
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return 0, err
	}
	defer tx.Rollback()
	created := 0
	for _, b := range batches {
		var (
			id                 int64
			status, severity   string
			suppressedUntil    sql.NullTime
			entitiesRaw, rawSm []byte
		)
		err := tx.QueryRowContext(ctx, `SELECT id, status, severity, suppressed_until, entities, samples
			FROM observability.observability_siem_signals
			WHERE cluster = $1 AND namespace = $2 AND workload = $3 AND rule = $4
			ORDER BY id DESC LIMIT 1 FOR UPDATE`, b.Key.Cluster, b.Key.Namespace, b.Key.Workload, b.Key.Rule).
			Scan(&id, &status, &severity, &suppressedUntil, &entitiesRaw, &rawSm)
		found := err == nil
		if err != nil && !errors.Is(err, sql.ErrNoRows) {
			return 0, err
		}
		var until *time.Time
		if suppressedUntil.Valid {
			until = &suppressedUntil.Time
		}
		signal := id
		switch siemAction(found, status, until, now) {
		case "update":
			var oldEntities SiemEntities
			var oldSamples []SiemSample
			_ = json.Unmarshal(entitiesRaw, &oldEntities)
			_ = json.Unmarshal(rawSm, &oldSamples)
			if siemSeverities[b.Severity] < siemSeverities[severity] {
				severity = b.Severity
			}
			entities, _ := json.Marshal(mergeEntities(oldEntities, b.Entities))
			samples, _ := json.Marshal(newestSamples(oldSamples, b.Samples))
			if _, err := tx.ExecContext(ctx, `UPDATE observability.observability_siem_signals
				SET matches = matches + $2, last_seen = GREATEST(last_seen, $3), first_seen = LEAST(first_seen, $4),
					severity = $5, entities = $6, samples = $7, updated_at = NOW()
				WHERE id = $1`, id, b.Count, b.Last, b.First, severity, string(entities), string(samples)); err != nil {
				return 0, err
			}
		case "suppress":
			if _, err := tx.ExecContext(ctx, `UPDATE observability.observability_siem_signals
				SET suppressed_matches = suppressed_matches + $2, last_seen = GREATEST(last_seen, $3)
				WHERE id = $1`, id, b.Count, b.Last); err != nil {
				return 0, err
			}
		default:
			entities, _ := json.Marshal(b.Entities)
			samples, _ := json.Marshal(b.Samples)
			var newID int64
			if err := tx.QueryRowContext(ctx, `INSERT INTO observability.observability_siem_signals
				(cluster, namespace, workload, rule, severity, first_seen, last_seen, matches, entities, samples)
				VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING id`,
				b.Key.Cluster, b.Key.Namespace, b.Key.Workload, b.Key.Rule, b.Severity, b.First, b.Last, b.Count, string(entities), string(samples)).Scan(&newID); err != nil {
				return 0, err
			}
			detail := "First detection."
			if found {
				detail = fmt.Sprintf("Detected again after signal #%d was closed.", id)
			}
			if _, err := tx.ExecContext(ctx, `INSERT INTO observability.observability_siem_signal_events (signal_id, at, kind, detail)
				VALUES ($1, $2, 'created', $3)`, newID, b.First, detail); err != nil {
				return 0, err
			}
			signal = newID
			created++
		}
		if strings.HasPrefix(source, siemRuleSource) && b.Count > 0 {
			// Suppressed ones count too, as the agents' do. No two windows of
			// a rule have the same newest detection; if they ever did, a
			// refused row would stop the rule, not just its line on a chart.
			if _, err := tx.ExecContext(ctx, `INSERT INTO observability.observability_siem_rule_detections AS d (signal_id, at, severity, detections)
				VALUES ($1, $2, $3, $4) ON CONFLICT (signal_id, at) DO UPDATE SET detections = d.detections + EXCLUDED.detections`,
				signal, b.Last, b.Severity, b.Count); err != nil {
				return 0, err
			}
		}
	}
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.observability_siem_cursor (source, ingested_until, updated_at)
		VALUES ($1, $2, NOW()) ON CONFLICT (source) DO UPDATE SET ingested_until = EXCLUDED.ingested_until, updated_at = NOW()`, source, until); err != nil {
		return 0, err
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM observability.observability_siem_signals
		WHERE status = 'closed' AND last_seen < NOW() - INTERVAL '`+siemRetention+`'`); err != nil {
		return 0, err
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM observability.observability_siem_rule_detections
		WHERE at < NOW() - INTERVAL '`+siemRetention+`'`); err != nil {
		return 0, err
	}
	return created, tx.Commit()
}

// SiemRuleTrend implements SiemRuleDetections.
func (a *SQLAdapter) SiemRuleTrend(ctx context.Context, cluster string, namespaces []string, after, until time.Time, step time.Duration) (SiemRuleCounts, error) {
	a.ensureSchema(ctx)
	var (
		out   SiemRuleCounts
		since sql.NullTime
	)
	visible := strings.Join(namespaces, ",")
	if err := a.db.QueryRowContext(ctx, `SELECT (SELECT MIN(at) FROM observability.observability_siem_rule_detections),
		EXISTS (SELECT 1 FROM observability.observability_siem_signals s
			WHERE s.cluster = $1 AND (s.namespace = ANY(string_to_array($2, ',')) OR s.namespace = '')
			AND s.rule NOT LIKE 'TD-%' AND s.last_seen > $3 AND s.matches + s.suppressed_matches >
				(SELECT COALESCE(SUM(d.detections), 0) FROM observability.observability_siem_rule_detections d WHERE d.signal_id = s.id))`,
		cluster, visible, after).Scan(&since, &out.Uncounted); err != nil {
		return SiemRuleCounts{}, err
	}
	if since.Valid {
		at := since.Time.UTC()
		out.Since = &at
	}
	rows, err := a.db.QueryContext(ctx, `SELECT d.severity, (CEIL(EXTRACT(EPOCH FROM d.at) / $5::bigint) * $5::bigint)::bigint, SUM(d.detections)::bigint
		FROM observability.observability_siem_rule_detections d
		JOIN observability.observability_siem_signals s ON s.id = d.signal_id
		WHERE s.cluster = $1 AND (s.namespace = ANY(string_to_array($2, ',')) OR s.namespace = '') AND d.at > $3 AND d.at <= $4
		GROUP BY 1, 2 ORDER BY 1, 2`, cluster, visible, after, until, int64(step/time.Second))
	if err != nil {
		return SiemRuleCounts{}, err
	}
	defer rows.Close()
	for rows.Next() {
		var severity string
		var at, count int64
		if err := rows.Scan(&severity, &at, &count); err != nil {
			return SiemRuleCounts{}, err
		}
		if n := len(out.Series); n == 0 || out.Series[n-1].Name != severity {
			out.Series = append(out.Series, NamedSeries{Name: severity})
		}
		one := &out.Series[len(out.Series)-1]
		one.Points = append(one.Points, Point{T: at, V: float64(count)})
	}
	if err := rows.Err(); err != nil {
		return SiemRuleCounts{}, err
	}
	return out, nil
}

const siemColumns = `id, cluster, namespace, workload, rule, severity, status, resolution, assignee, suppressed_until,
	first_seen, last_seen, matches, suppressed_matches, entities, samples, updated_at`

func scanSiemSignal(row interface{ Scan(...any) error }, withSamples bool) (SiemSignal, error) {
	var (
		s                 SiemSignal
		until             sql.NullTime
		entities, samples []byte
	)
	if err := row.Scan(&s.ID, &s.Cluster, &s.Namespace, &s.Workload, &s.Rule, &s.Severity, &s.Status, &s.Resolution, &s.Assignee, &until,
		&s.FirstSeen, &s.LastSeen, &s.Matches, &s.SuppressedMatches, &entities, &samples, &s.UpdatedAt); err != nil {
		return s, err
	}
	if until.Valid {
		t := until.Time.UTC()
		s.SuppressedUntil = &t
	}
	_ = json.Unmarshal(entities, &s.Entities)
	if withSamples {
		_ = json.Unmarshal(samples, &s.Samples)
	}
	if s.Entities.Pods == nil {
		s.Entities.Pods = []NameCount{}
	}
	if s.Entities.Nodes == nil {
		s.Entities.Nodes = []NameCount{}
	}
	if s.Entities.Binaries == nil {
		s.Entities.Binaries = []NameCount{}
	}
	if s.Entities.Parents == nil {
		s.Entities.Parents = []NameCount{}
	}
	if s.Entities.Users == nil {
		s.Entities.Users = []NameCount{}
	}
	if s.Entities.IPs == nil {
		s.Entities.IPs = []NameCount{}
	}
	if s.Entities.Paths == nil {
		s.Entities.Paths = []NameCount{}
	}
	s.FirstSeen, s.LastSeen, s.UpdatedAt = s.FirstSeen.UTC(), s.LastSeen.UTC(), s.UpdatedAt.UTC()
	rule := siemRuleOf(s.Rule, s.Severity)
	s.Title, s.Tactic, s.TechniqueID, s.Technique = rule.Title, rule.Tactic, rule.TechniqueID, rule.Technique
	return s, nil
}

// SiemSignalList is a cluster's signals in the namespaces given, and the
// cluster's own (hosts, cluster-wide objects: namespace ”): every one still
// open or under review, and closed ones last seen since `since`.
func (a *SQLAdapter) SiemSignalList(ctx context.Context, cluster string, namespaces []string, since time.Time) ([]SiemSignal, error) {
	out := []SiemSignal{}
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT `+siemColumns+` FROM observability.observability_siem_signals
		WHERE cluster = $1 AND (namespace = ANY(string_to_array($2, ',')) OR namespace = '') AND (status <> 'closed' OR last_seen >= $3)
		ORDER BY last_seen DESC LIMIT $4`, cluster, strings.Join(namespaces, ","), since, siemListLimit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	for rows.Next() {
		s, err := scanSiemSignal(rows, false)
		if err != nil {
			return nil, err
		}
		out = append(out, s)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	a.explainCustom(ctx, out)
	return out, nil
}

// explainCustom gives signals of custom rules their rule's title and tactic.
func (a *SQLAdapter) explainCustom(ctx context.Context, signals []SiemSignal) {
	ids := []string{}
	for _, s := range signals {
		if strings.HasPrefix(s.Rule, "CR-") {
			ids = append(ids, s.Rule)
		}
	}
	rules := a.customRuleExplanations(ctx, ids)
	for i, s := range signals {
		if r, ok := rules[s.Rule]; ok {
			signals[i].Title, signals[i].Tactic, signals[i].TechniqueID, signals[i].Technique = r.Title, r.Tactic, r.TechniqueID, r.Technique
		}
	}
}

// SiemSignalDetail is one signal of the cluster's namespaces with its rule,
// timeline and the other signals on the same workload in the last 30 days.
func (a *SQLAdapter) SiemSignalDetail(ctx context.Context, cluster string, namespaces []string, id int64) (*SiemSignalDetail, error) {
	a.ensureSchema(ctx)
	s, err := scanSiemSignal(a.db.QueryRowContext(ctx, `SELECT `+siemColumns+` FROM observability.observability_siem_signals
		WHERE id = $1 AND cluster = $2 AND (namespace = ANY(string_to_array($3, ',')) OR namespace = '')`, id, cluster, strings.Join(namespaces, ",")), true)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrUnknownSignal
	}
	if err != nil {
		return nil, err
	}
	out := &SiemSignalDetail{Signal: s, Rule: siemRuleOf(s.Rule, s.Severity), Events: []SiemEvent{}, Related: []SiemSignal{}}
	if r, ok := a.customRuleExplanations(ctx, []string{s.Rule})[s.Rule]; ok {
		one := []SiemSignal{s}
		a.explainCustom(ctx, one)
		out.Signal, out.Rule = one[0], r
	}
	rows, err := a.db.QueryContext(ctx, `SELECT at, actor, kind, detail FROM observability.observability_siem_signal_events
		WHERE signal_id = $1 ORDER BY at, id`, id)
	if err != nil {
		return nil, err
	}
	for rows.Next() {
		var e SiemEvent
		if err := rows.Scan(&e.At, &e.Actor, &e.Kind, &e.Detail); err != nil {
			rows.Close()
			return nil, err
		}
		e.At = e.At.UTC()
		out.Events = append(out.Events, e)
	}
	rows.Close()
	related, err := a.db.QueryContext(ctx, `SELECT `+siemColumns+` FROM observability.observability_siem_signals
		WHERE cluster = $1 AND namespace = $2 AND workload = $3 AND id <> $4 AND last_seen >= NOW() - INTERVAL '30 days'
		ORDER BY last_seen DESC LIMIT 10`, s.Cluster, s.Namespace, s.Workload, id)
	if err != nil {
		return nil, err
	}
	defer related.Close()
	for related.Next() {
		r, err := scanSiemSignal(related, false)
		if err != nil {
			return nil, err
		}
		out.Related = append(out.Related, r)
	}
	if err := related.Err(); err != nil {
		return nil, err
	}
	a.explainCustom(ctx, out.Related)
	return out, nil
}

// UpdateSiemSignal applies one triage action, writes it to the signal's
// timeline and to audit_events (domain observability-siem). The signal must
// be in the cluster's namespaces given.
func (a *SQLAdapter) UpdateSiemSignal(ctx context.Context, cluster string, namespaces []string, change SiemChange, actor string) error {
	if err := change.Validate(); err != nil {
		return err
	}
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	var status, assignee string
	err = tx.QueryRowContext(ctx, `SELECT status, assignee FROM observability.observability_siem_signals
		WHERE id = $1 AND cluster = $2 AND (namespace = ANY(string_to_array($3, ',')) OR namespace = '') FOR UPDATE`,
		change.ID, cluster, strings.Join(namespaces, ",")).Scan(&status, &assignee)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrUnknownSignal
	}
	if err != nil {
		return err
	}
	type entry struct{ kind, detail string }
	entries := []entry{}
	switch change.Action {
	case "status":
		var until any
		if change.SuppressDays > 0 {
			until = time.Now().UTC().Add(time.Duration(change.SuppressDays) * 24 * time.Hour)
		}
		if _, err := tx.ExecContext(ctx, `UPDATE observability.observability_siem_signals
			SET status = $2, resolution = $3, suppressed_until = $4, updated_at = NOW() WHERE id = $1`,
			change.ID, change.Status, change.Resolution, until); err != nil {
			return err
		}
		detail := siemStatusText(change.Status, change.Resolution)
		if status == "closed" && change.Status != "closed" {
			detail = "Reopened: " + strings.ToLower(detail[:1]) + detail[1:]
		}
		entries = append(entries, entry{"status", detail})
		if change.SuppressDays > 0 {
			entries = append(entries, entry{"suppress", fmt.Sprintf("Suppressed for %d days: %s", change.SuppressDays, change.SuppressReason)})
		}
		if change.Note != "" {
			entries = append(entries, entry{"note", change.Note})
		}
	case "assign":
		if _, err := tx.ExecContext(ctx, `UPDATE observability.observability_siem_signals SET assignee = $2, updated_at = NOW() WHERE id = $1`,
			change.ID, change.Assignee); err != nil {
			return err
		}
		detail := "Unassigned"
		if change.Assignee != "" {
			detail = "Assigned to " + change.Assignee
		}
		entries = append(entries, entry{"assign", detail})
	case "note":
		if _, err := tx.ExecContext(ctx, `UPDATE observability.observability_siem_signals SET updated_at = NOW() WHERE id = $1`, change.ID); err != nil {
			return err
		}
		entries = append(entries, entry{"note", change.Note})
	}
	for _, e := range entries {
		if _, err := tx.ExecContext(ctx, `INSERT INTO observability.observability_siem_signal_events (signal_id, actor, kind, detail)
			VALUES ($1, $2, $3, $4)`, change.ID, actor, e.kind, e.detail); err != nil {
			return err
		}
	}
	details, _ := json.Marshal(map[string]any{"signal": change.ID, "cluster": cluster, "action": change.Action, "status": change.Status,
		"resolution": change.Resolution, "assignee": change.Assignee, "suppress_days": change.SuppressDays})
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('observability-siem', $1, $2, $3, $4)`, fmt.Sprintf("signal-%d", change.ID), "signal-"+change.Action, actor, string(details)); err != nil {
		return err
	}
	return tx.Commit()
}

func siemStatusText(status, resolution string) string {
	switch status {
	case "open":
		return "Marked open"
	case "review":
		return "Under review"
	}
	return map[string]string{"true_positive": "Closed as a true positive", "false_positive": "Closed as a false positive", "benign": "Closed as benign"}[resolution]
}
