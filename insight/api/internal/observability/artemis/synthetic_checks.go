package artemis

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"regexp"
	"strings"
	"time"
)

// Phase 17.1b: checks added from Uptime Checks. core-api keeps the list;
// the hub's controller receives it on its check-in (HubControlAnswer), checks
// every field again, renders the managed Gatus's gatus-user-checks ConfigMap
// and reports the revision it wrote. Gatus reloads the file itself.
//
// Phase 17.1c: a Gatus a team already runs is registered with its URL, an
// optional token (sealed with ENCRYPTION_KEY) and the workspace it belongs
// to; its checks are read, never changed.

// SyntheticCheck is one managed check. A check's Gatus conditions follow
// from its fields: [STATUS] < StatusBelow, [RESPONSE_TIME] < MaxResponseMs and,
// for https with CertMinDays > 0, [CERTIFICATE_EXPIRATION] > CertMinDays*24h.
type SyntheticCheck struct {
	ID              int64     `json:"id,omitempty"`
	Cluster         string    `json:"cluster"`
	Project         string    `json:"project"`
	Name            string    `json:"name"`
	URL             string    `json:"url"`
	ViaProxy        bool      `json:"via_proxy"`
	IntervalSeconds int       `json:"interval_seconds"`
	MaxResponseMs   int       `json:"max_response_ms"`
	StatusBelow     int       `json:"status_below"`
	CertMinDays     int       `json:"cert_min_days"`
	CreatedBy       string    `json:"created_by,omitempty"`
	CreatedAt       time.Time `json:"created_at,omitzero"`
}

// HubSyntheticCheck is a check as the hub's controller receives it.
type HubSyntheticCheck struct {
	Name            string `json:"name"`
	Cluster         string `json:"cluster"`
	Project         string `json:"project"`
	URL             string `json:"url"`
	ViaProxy        bool   `json:"via_proxy"`
	IntervalSeconds int    `json:"interval_seconds"`
	MaxResponseMs   int    `json:"max_response_ms"`
	StatusBelow     int    `json:"status_below"`
	CertMinDays     int    `json:"cert_min_days"`
}

// SyntheticChecksState is the list and how far the hub got with it.
type SyntheticChecksState struct {
	Checks          []SyntheticCheck `json:"checks"`
	Revision        string           `json:"revision"`
	AppliedRevision string           `json:"applied_revision"`
	Sources         []GatusSource    `json:"sources"`
}

const (
	maxSyntheticChecks = 300
	maxGatusSources    = 20
)

var (
	checkName      = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9 ._()-]{0,62}$`)
	gatusGroupName = regexp.MustCompile(`^[^\x00-\x1f]{1,100}$`)
	statusBelow    = map[int]bool{0: true, 300: true, 400: true, 500: true}
)

// SyntheticsSchema is the 17.1 tables, run with the rest of Schema.
var SyntheticsSchema = []string{
	`CREATE TABLE IF NOT EXISTS observability.observability_synthetic_checks (
		id BIGSERIAL PRIMARY KEY,
		cluster VARCHAR(63) NOT NULL,
		project VARCHAR(63) NOT NULL DEFAULT '',
		name VARCHAR(63) NOT NULL,
		url VARCHAR(300) NOT NULL,
		via_proxy BOOLEAN NOT NULL DEFAULT FALSE,
		interval_seconds INTEGER NOT NULL,
		max_response_ms INTEGER NOT NULL,
		status_below INTEGER NOT NULL,
		cert_min_days INTEGER NOT NULL,
		created_by VARCHAR(255) NOT NULL,
		created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		UNIQUE (cluster, project, name)
	);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_gatus_sources (
		id BIGSERIAL PRIMARY KEY,
		name VARCHAR(63) NOT NULL UNIQUE,
		url VARCHAR(300) NOT NULL,
		token TEXT NOT NULL DEFAULT '',
		cluster VARCHAR(63) NOT NULL,
		project VARCHAR(63) NOT NULL DEFAULT '',
		groups JSONB NOT NULL DEFAULT '[]'::jsonb,
		created_by VARCHAR(255) NOT NULL,
		created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
	);`,
	`ALTER TABLE observability.observability_hub_settings ADD COLUMN IF NOT EXISTS applied_synthetics_revision VARCHAR(64);`,
}

// Valid checks c against the target policy and fills ViaProxy.
func (c *SyntheticCheck) Valid(policy TargetPolicy) error {
	c.Name = strings.TrimSpace(c.Name)
	if !checkName.MatchString(c.Name) {
		return invalid("a name is 1 to 63 letters, digits, spaces and . _ ( ) -")
	}
	if !labelValue.MatchString(c.Cluster) || (c.Project != "" && !labelValue.MatchString(c.Project)) || strings.Contains(c.Cluster, "/") {
		return invalid("unknown workspace")
	}
	target, viaProxy, err := policy.Check(c.URL)
	if err != nil {
		return err
	}
	c.URL, c.ViaProxy = target, viaProxy
	switch {
	case c.IntervalSeconds < 30 || c.IntervalSeconds > 3600:
		return invalid("the interval is 30 seconds to 1 hour")
	case c.MaxResponseMs < 100 || c.MaxResponseMs > 60000:
		return invalid("the response time limit is 100 ms to 60 s")
	case !statusBelow[c.StatusBelow]:
		return invalid("the status must be below 300, 400 or 500 (or any)")
	case c.CertMinDays < 0 || c.CertMinDays > 90:
		return invalid("the certificate must be valid for 0 to 90 more days")
	}
	if !strings.HasPrefix(c.URL, "https://") {
		c.CertMinDays = 0
	}
	return nil
}

func (c SyntheticCheck) hub() HubSyntheticCheck {
	return HubSyntheticCheck{Name: c.Name, Cluster: c.Cluster, Project: c.Project, URL: c.URL, ViaProxy: c.ViaProxy,
		IntervalSeconds: c.IntervalSeconds, MaxResponseMs: c.MaxResponseMs, StatusBelow: c.StatusBelow, CertMinDays: c.CertMinDays}
}

// SyntheticsRevision names a check list, so the hub writes it once.
func SyntheticsRevision(checks []HubSyntheticCheck) string {
	encoded, _ := json.Marshal(checks)
	sum := sha256.Sum256(encoded)
	return hex.EncodeToString(sum[:8])
}

func (a *SQLAdapter) ensureSynthetics(ctx context.Context) {
	a.ensureSchema(ctx)
}

const syntheticColumns = `id, cluster, project, name, url, via_proxy, interval_seconds, max_response_ms, status_below, cert_min_days, created_by, created_at`

func scanCheck(rows interface{ Scan(...any) error }) (SyntheticCheck, error) {
	var c SyntheticCheck
	err := rows.Scan(&c.ID, &c.Cluster, &c.Project, &c.Name, &c.URL, &c.ViaProxy, &c.IntervalSeconds, &c.MaxResponseMs, &c.StatusBelow, &c.CertMinDays, &c.CreatedBy, &c.CreatedAt)
	return c, err
}

// SyntheticChecks lists every managed check, by workspace and name.
func (a *SQLAdapter) SyntheticChecks(ctx context.Context) ([]SyntheticCheck, error) {
	a.ensureSynthetics(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT `+syntheticColumns+` FROM observability.observability_synthetic_checks ORDER BY cluster, project, name`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []SyntheticCheck{}
	for rows.Next() {
		c, err := scanCheck(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, c)
	}
	return out, rows.Err()
}

// SyntheticChecksState is the list, its revision and what the hub applied.
func (a *SQLAdapter) SyntheticChecksState(ctx context.Context) (SyntheticChecksState, error) {
	checks, err := a.SyntheticChecks(ctx)
	if err != nil {
		return SyntheticChecksState{}, err
	}
	state := SyntheticChecksState{Checks: checks, Revision: SyntheticsRevision(hubChecks(checks))}
	var applied sql.NullString
	err = a.db.QueryRowContext(ctx, `SELECT applied_synthetics_revision FROM observability.observability_hub_settings WHERE id = $1`, hubSettingsSingle).Scan(&applied)
	if err != nil && !errors.Is(err, sql.ErrNoRows) {
		return SyntheticChecksState{}, err
	}
	state.AppliedRevision = applied.String
	if state.Sources, err = a.GatusSources(ctx); err != nil {
		return SyntheticChecksState{}, err
	}
	return state, nil
}

func hubChecks(checks []SyntheticCheck) []HubSyntheticCheck {
	out := make([]HubSyntheticCheck, 0, len(checks))
	for _, c := range checks {
		out = append(out, c.hub())
	}
	return out
}

// AddSyntheticCheck stores a check already made Valid.
func (a *SQLAdapter) AddSyntheticCheck(ctx context.Context, c SyntheticCheck, by string) (SyntheticCheck, error) {
	a.ensureSynthetics(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return SyntheticCheck{}, err
	}
	defer tx.Rollback()
	var count int
	if err := tx.QueryRowContext(ctx, `SELECT COUNT(*) FROM observability.observability_synthetic_checks`).Scan(&count); err != nil {
		return SyntheticCheck{}, err
	}
	if count >= maxSyntheticChecks {
		return SyntheticCheck{}, invalid("there are already %d checks", maxSyntheticChecks)
	}
	row := tx.QueryRowContext(ctx, `INSERT INTO observability.observability_synthetic_checks
		(cluster, project, name, url, via_proxy, interval_seconds, max_response_ms, status_below, cert_min_days, created_by)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
		ON CONFLICT (cluster, project, name) DO NOTHING
		RETURNING `+syntheticColumns,
		c.Cluster, c.Project, c.Name, c.URL, c.ViaProxy, c.IntervalSeconds, c.MaxResponseMs, c.StatusBelow, c.CertMinDays, clip(by, 255))
	saved, err := scanCheck(row)
	if errors.Is(err, sql.ErrNoRows) {
		return SyntheticCheck{}, invalid("this workspace already has a check named %q", c.Name)
	}
	if err != nil {
		return SyntheticCheck{}, err
	}
	details, _ := json.Marshal(saved.hub())
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('observability-synthetics', $1, 'create', $2, $3)`, saved.Cluster+"/"+saved.Project+"/"+saved.Name, clip(by, 255), string(details)); err != nil {
		return SyntheticCheck{}, err
	}
	return saved, tx.Commit()
}

// UpdateSyntheticCheck changes a check made Valid, in its own workspace;
// found is false when there is no such check. The hub's next check-in writes
// the new list to the managed Gatus.
func (a *SQLAdapter) UpdateSyntheticCheck(ctx context.Context, id int64, c SyntheticCheck, by string) (saved SyntheticCheck, found bool, err error) {
	a.ensureSynthetics(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return SyntheticCheck{}, false, err
	}
	defer tx.Rollback()
	var cluster, project string
	err = tx.QueryRowContext(ctx, `SELECT cluster, project FROM observability.observability_synthetic_checks WHERE id = $1 FOR UPDATE`, id).Scan(&cluster, &project)
	if errors.Is(err, sql.ErrNoRows) {
		return SyntheticCheck{}, false, nil
	}
	if err != nil {
		return SyntheticCheck{}, false, err
	}
	if c.Cluster != cluster || c.Project != project {
		return SyntheticCheck{}, true, invalid("the workspace cannot change; remove the check and add it in the other workspace")
	}
	var taken bool
	if err := tx.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM observability.observability_synthetic_checks WHERE cluster = $1 AND project = $2 AND name = $3 AND id <> $4)`,
		cluster, project, c.Name, id).Scan(&taken); err != nil {
		return SyntheticCheck{}, true, err
	}
	if taken {
		return SyntheticCheck{}, true, invalid("this workspace already has a check named %q", c.Name)
	}
	saved, err = scanCheck(tx.QueryRowContext(ctx, `UPDATE observability.observability_synthetic_checks
		SET name = $2, url = $3, via_proxy = $4, interval_seconds = $5, max_response_ms = $6, status_below = $7, cert_min_days = $8
		WHERE id = $1 RETURNING `+syntheticColumns,
		id, c.Name, c.URL, c.ViaProxy, c.IntervalSeconds, c.MaxResponseMs, c.StatusBelow, c.CertMinDays))
	if err != nil {
		return SyntheticCheck{}, true, err
	}
	details, _ := json.Marshal(saved.hub())
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('observability-synthetics', $1, 'update', $2, $3)`, saved.Cluster+"/"+saved.Project+"/"+saved.Name, clip(by, 255), string(details)); err != nil {
		return SyntheticCheck{}, true, err
	}
	return saved, true, tx.Commit()
}

// DeleteSyntheticCheck removes a check; false when there was none.
func (a *SQLAdapter) DeleteSyntheticCheck(ctx context.Context, id int64, by string) (bool, error) {
	a.ensureSynthetics(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return false, err
	}
	defer tx.Rollback()
	row := tx.QueryRowContext(ctx, `DELETE FROM observability.observability_synthetic_checks WHERE id = $1 RETURNING `+syntheticColumns, id)
	gone, err := scanCheck(row)
	if errors.Is(err, sql.ErrNoRows) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	details, _ := json.Marshal(gone.hub())
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('observability-synthetics', $1, 'delete', $2, $3)`, gone.Cluster+"/"+gone.Project+"/"+gone.Name, clip(by, 255), string(details)); err != nil {
		return false, err
	}
	return true, tx.Commit()
}

// hubSynthetics is the list for the hub's answer.
func (a *SQLAdapter) hubSynthetics(ctx context.Context) ([]HubSyntheticCheck, error) {
	checks, err := a.SyntheticChecks(ctx)
	if err != nil {
		return nil, err
	}
	return hubChecks(checks), nil
}

func (a *SQLAdapter) setAppliedSynthetics(ctx context.Context, revision string) error {
	_, err := a.db.ExecContext(ctx, `UPDATE observability.observability_hub_settings SET applied_synthetics_revision = $2 WHERE id = $1`,
		hubSettingsSingle, clip(revision, 64))
	return err
}

// --- Connected Gatus (17.1c) ---

// SecretBox seals what core-api keeps but must not store in clear.
type SecretBox interface {
	Encrypt(plain string) (string, error)
	Decrypt(sealed string) (string, error)
}

// WithSecretBox lets a connected Gatus carry a token.
func (a *SQLAdapter) WithSecretBox(box SecretBox) *SQLAdapter {
	a.box = box
	return a
}

var gatusSourceName = regexp.MustCompile(`^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$`)

// GatusSourceInput is what an administrator registers.
type GatusSourceInput struct {
	Name    string   `json:"name"`
	URL     string   `json:"url"`
	Token   string   `json:"token"`
	Cluster string   `json:"cluster"`
	Project string   `json:"project"`
	Groups  []string `json:"groups"`
}

// Valid checks the input; the URL passes the same policy as a check.
func (in *GatusSourceInput) Valid(policy TargetPolicy) error {
	in.Name = strings.ToLower(strings.TrimSpace(in.Name))
	if !gatusSourceName.MatchString(in.Name) {
		return invalid("a name is lowercase letters, digits and dashes")
	}
	if !labelValue.MatchString(in.Cluster) || (in.Project != "" && !labelValue.MatchString(in.Project)) {
		return invalid("unknown workspace")
	}
	target, _, err := policy.Check(in.URL)
	if err != nil {
		return err
	}
	in.URL = strings.TrimRight(target, "/")
	if len(in.Token) > 4096 || strings.ContainsAny(in.Token, "\r\n") {
		return invalid("the token is not a single line")
	}
	in.Token = strings.TrimSpace(in.Token)
	if len(in.Groups) > 100 {
		return invalid("at most 100 groups")
	}
	for i, g := range in.Groups {
		in.Groups[i] = strings.TrimSpace(g)
		if !gatusGroupName.MatchString(in.Groups[i]) {
			return invalid("group %q is not valid", g)
		}
	}
	return nil
}

// GatusSources lists the connected Gatus with their tokens opened (the
// token never leaves core-api: it is not serialized).
func (a *SQLAdapter) GatusSources(ctx context.Context) ([]GatusSource, error) {
	a.ensureSynthetics(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT id, name, url, token, cluster, project, groups, created_by, created_at
		FROM observability.observability_gatus_sources ORDER BY name`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []GatusSource{}
	for rows.Next() {
		var s GatusSource
		var sealed, groups string
		if err := rows.Scan(&s.ID, &s.Name, &s.URL, &sealed, &s.Cluster, &s.Project, &groups, &s.CreatedBy, &s.CreatedAt); err != nil {
			return nil, err
		}
		_ = json.Unmarshal([]byte(groups), &s.Groups)
		if s.Groups == nil {
			s.Groups = []string{}
		}
		if sealed != "" {
			s.HasToken = true
			if a.box != nil {
				s.token, _ = a.box.Decrypt(sealed)
			}
		}
		out = append(out, s)
	}
	return out, rows.Err()
}

// AddGatusSource registers a Gatus made Valid.
func (a *SQLAdapter) AddGatusSource(ctx context.Context, in GatusSourceInput, by string) (GatusSource, error) {
	a.ensureSynthetics(ctx)
	sealed := ""
	if in.Token != "" {
		if a.box == nil {
			return GatusSource{}, invalid("a token cannot be kept here: ENCRYPTION_KEY is not set")
		}
		var err error
		if sealed, err = a.box.Encrypt(in.Token); err != nil {
			return GatusSource{}, err
		}
	}
	if in.Groups == nil {
		in.Groups = []string{}
	}
	groups, _ := json.Marshal(in.Groups)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return GatusSource{}, err
	}
	defer tx.Rollback()
	var count int
	if err := tx.QueryRowContext(ctx, `SELECT COUNT(*) FROM observability.observability_gatus_sources`).Scan(&count); err != nil {
		return GatusSource{}, err
	}
	if count >= maxGatusSources {
		return GatusSource{}, invalid("there are already %d connected Gatus", maxGatusSources)
	}
	s := GatusSource{Name: in.Name, URL: in.URL, Cluster: in.Cluster, Project: in.Project, Groups: in.Groups, HasToken: sealed != "", CreatedBy: clip(by, 255)}
	err = tx.QueryRowContext(ctx, `INSERT INTO observability.observability_gatus_sources (name, url, token, cluster, project, groups, created_by)
		VALUES ($1, $2, $3, $4, $5, $6::jsonb, $7) ON CONFLICT (name) DO NOTHING RETURNING id, created_at`,
		s.Name, s.URL, sealed, s.Cluster, s.Project, string(groups), s.CreatedBy).Scan(&s.ID, &s.CreatedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return GatusSource{}, invalid("a Gatus named %q is already connected", s.Name)
	}
	if err != nil {
		return GatusSource{}, err
	}
	details, _ := json.Marshal(map[string]any{"url": s.URL, "cluster": s.Cluster, "project": s.Project, "groups": s.Groups, "token": s.HasToken})
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('observability-gatus', $1, 'create', $2, $3)`, s.Name, s.CreatedBy, string(details)); err != nil {
		return GatusSource{}, err
	}
	return s, tx.Commit()
}

// DeleteGatusSource disconnects a Gatus; false when there was none.
func (a *SQLAdapter) DeleteGatusSource(ctx context.Context, id int64, by string) (bool, error) {
	a.ensureSynthetics(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return false, err
	}
	defer tx.Rollback()
	var name string
	err = tx.QueryRowContext(ctx, `DELETE FROM observability.observability_gatus_sources WHERE id = $1 RETURNING name`, id).Scan(&name)
	if errors.Is(err, sql.ErrNoRows) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('observability-gatus', $1, 'delete', $2, '{}')`, name, clip(by, 255)); err != nil {
		return false, err
	}
	return true, tx.Commit()
}
