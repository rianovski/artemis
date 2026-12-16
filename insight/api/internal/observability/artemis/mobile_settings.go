package artemis

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"math"
	"net/url"
	"regexp"
	"strings"
	"sync"
	"time"
)

// MobileSettings is what an administrator sets per mobile or web project.
// It is data, never code: one app's journeys, pipeline or privacy choices
// live in its project row (observability.observability_projects.mobile_settings),
// so the product holds nothing that belongs to one app.
type MobileSettings struct {
	// HashUserIDs makes the intake replace user id, name and email with a
	// hash before anything is stored (the default keeps them readable).
	HashUserIDs bool `json:"hash_user_ids,omitempty"`
	// Journeys are business flows as GraphQL operations in order (mobile).
	Journeys []MobileJourneyDef `json:"journeys,omitempty"`
	// R8Project is the git "Collection/Project" whose builds publish the
	// app's R8 mapping as artifact "artemis-r8-mapping" (Android).
	R8Project string `json:"r8_project,omitempty"`
	// Config is what the SDK reads from the intake's /v1/config, so a
	// running app changes without a new build.
	Config *MobileRemoteConfig `json:"config,omitempty"`
	// VitalBands replace a vital's good/poor thresholds for this app
	// (mobile), keyed by vital; an absent value keeps the default.
	VitalBands map[string]MobileVitalBand `json:"vital_bands,omitempty"`
}

// MobileVitalBand is one vital's thresholds for one app.
type MobileVitalBand struct {
	Good *float64 `json:"good,omitempty"`
	Poor *float64 `json:"poor,omitempty"`
}

// MobileRemoteConfig is the SDK's remote configuration. Every field is
// optional; an absent one keeps what the app was built with. A server value
// can only make privacy stricter (the SDKs ignore a looser one).
type MobileRemoteConfig struct {
	// Disabled stops the SDK sending anything (kill switch).
	Disabled             bool     `json:"disabled,omitempty"`
	SessionSampleRate    *float64 `json:"session_sample_rate,omitempty"`
	ReplaySampleRate     *float64 `json:"replay_sample_rate,omitempty"`
	MaskAllText          *bool    `json:"mask_all_text,omitempty"`
	BatchIntervalSeconds *int     `json:"batch_interval_seconds,omitempty"`
	// FirstPartyHosts are the hosts whose calls carry a trace header.
	FirstPartyHosts []string `json:"first_party_hosts,omitempty"`
	// Endpoints are intake addresses to try in order before the built-in one.
	Endpoints []string `json:"endpoints,omitempty"`
}

// MobileJourneyDef is one journey: steps reached by any of their operations.
// The app's developers change nothing: operation names are on every request.
type MobileJourneyDef struct {
	Key   string                 `json:"key"`
	Name  string                 `json:"name"`
	Steps []MobileJourneyStepDef `json:"steps"`
}

type MobileJourneyStepDef struct {
	Name       string   `json:"name"`
	Operations []string `json:"operations"`
}

const (
	mobileMaxJourneys      = 20
	mobileMaxJourneySteps  = 12
	mobileMaxStepOps       = 10
	mobileMaxConfigHosts   = 20
	mobileMaxConfigTargets = 4
)

var (
	journeyKeyPattern = regexp.MustCompile(`^[a-z0-9][a-z0-9_-]{0,39}$`)
	operationPattern  = regexp.MustCompile(`^[A-Za-z_][A-Za-z0-9_]{0,127}$`)
	tfsProjectPattern = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9 ._-]{0,63}/[A-Za-z0-9][A-Za-z0-9 ._-]{0,63}$`)
)

// CleanMobileSettings checks settings for a project of the given kind and
// returns them trimmed. Journeys, R8 and remote config are mobile only.
func CleanMobileSettings(kind string, in MobileSettings) (MobileSettings, error) {
	out := MobileSettings{HashUserIDs: in.HashUserIDs}
	if !TakesMobile(kind) && !TakesWebRUM(kind) {
		return out, ErrInvalidRegistry
	}
	// A cluster project takes both: its web app's hashing and its mobile app's settings.
	if kind == ProjectWeb && (len(in.Journeys) > 0 || in.R8Project != "" || in.Config != nil || len(in.VitalBands) > 0) {
		return out, ErrInvalidRegistry
	}
	if len(in.Journeys) > mobileMaxJourneys {
		return out, ErrInvalidRegistry
	}
	seen := map[string]bool{}
	for _, j := range in.Journeys {
		name, ok := cleanName(j.Name)
		if !ok || !journeyKeyPattern.MatchString(j.Key) || seen[j.Key] || len(j.Steps) == 0 || len(j.Steps) > mobileMaxJourneySteps {
			return out, ErrInvalidRegistry
		}
		seen[j.Key] = true
		clean := MobileJourneyDef{Key: j.Key, Name: name}
		for _, step := range j.Steps {
			stepName, ok := cleanName(step.Name)
			if !ok || len(step.Operations) == 0 || len(step.Operations) > mobileMaxStepOps {
				return out, ErrInvalidRegistry
			}
			ops := make([]string, 0, len(step.Operations))
			for _, op := range step.Operations {
				op = strings.TrimSpace(op)
				if !operationPattern.MatchString(op) {
					return out, ErrInvalidRegistry
				}
				ops = append(ops, op)
			}
			clean.Steps = append(clean.Steps, MobileJourneyStepDef{Name: stepName, Operations: ops})
		}
		out.Journeys = append(out.Journeys, clean)
	}
	if r8 := strings.TrimSpace(in.R8Project); r8 != "" {
		if !tfsProjectPattern.MatchString(r8) {
			return out, ErrInvalidRegistry
		}
		out.R8Project = r8
	}
	if in.Config != nil {
		c, err := cleanRemoteConfig(*in.Config)
		if err != nil {
			return out, err
		}
		out.Config = &c
	}
	bands, err := cleanVitalBands(in.VitalBands)
	if err != nil {
		return out, err
	}
	out.VitalBands = bands
	return out, nil
}

// cleanVitalBands keeps bands of known vitals that have bands, each value
// finite and not negative (a percentage at most 100), and good below poor
// once merged with the defaults. A band that changes nothing is dropped.
func cleanVitalBands(in map[string]MobileVitalBand) (map[string]MobileVitalBand, error) {
	out := map[string]MobileVitalBand{}
	for key, band := range in {
		def, ok := mobileVitalByKey(key)
		if !ok || def.Poor == nil {
			return nil, ErrInvalidRegistry
		}
		clean := MobileVitalBand{}
		for _, pair := range []struct {
			in   *float64
			out  **float64
			base *float64
		}{{band.Good, &clean.Good, def.Good}, {band.Poor, &clean.Poor, def.Poor}} {
			if pair.in == nil {
				continue
			}
			v := *pair.in
			if math.IsNaN(v) || math.IsInf(v, 0) || v < 0 || (def.Unit == "percent" && v > 100) || v > 1e7 {
				return nil, ErrInvalidRegistry
			}
			if pair.base == nil || v != *pair.base {
				*pair.out = &v
			}
		}
		merged := def.withBand(clean)
		if merged.Good != nil && *merged.Good >= *merged.Poor {
			return nil, ErrInvalidRegistry
		}
		if clean.Good != nil || clean.Poor != nil {
			out[key] = clean
		}
	}
	if len(out) == 0 {
		return nil, nil
	}
	return out, nil
}

func cleanRemoteConfig(in MobileRemoteConfig) (MobileRemoteConfig, error) {
	out := MobileRemoteConfig{Disabled: in.Disabled, MaskAllText: in.MaskAllText}
	for _, rate := range []*float64{in.SessionSampleRate, in.ReplaySampleRate} {
		if rate != nil && (*rate < 0 || *rate > 1) {
			return out, ErrInvalidRegistry
		}
	}
	out.SessionSampleRate, out.ReplaySampleRate = in.SessionSampleRate, in.ReplaySampleRate
	if in.BatchIntervalSeconds != nil {
		if *in.BatchIntervalSeconds < 5 || *in.BatchIntervalSeconds > 300 {
			return out, ErrInvalidRegistry
		}
		out.BatchIntervalSeconds = in.BatchIntervalSeconds
	}
	if len(in.FirstPartyHosts) > mobileMaxConfigHosts || len(in.Endpoints) > mobileMaxConfigTargets {
		return out, ErrInvalidRegistry
	}
	for _, host := range in.FirstPartyHosts {
		host = strings.ToLower(strings.TrimSpace(host))
		if !originHostPattern.MatchString(strings.TrimPrefix(host, "*.")) {
			return out, ErrInvalidRegistry
		}
		out.FirstPartyHosts = append(out.FirstPartyHosts, host)
	}
	for _, endpoint := range in.Endpoints {
		clean, ok := CleanIntakeURL(endpoint)
		if !ok {
			return out, ErrInvalidRegistry
		}
		out.Endpoints = append(out.Endpoints, clean)
	}
	return out, nil
}

// DefaultPublicIntake is the public address mobile apps send to when
// ARTEMIS_MOBILE_PUBLIC_URL names none ("<base>/mobile/v1/…",
// "<base>/mobile/v1/config"). It is for mobile apps only, not web RUM.
const DefaultPublicIntake = "https://intake.example.com/artemis"

// CleanIntakeURL accepts an https address with a DNS host and an optional
// path, nothing else (no credentials, query or fragment).
func CleanIntakeURL(raw string) (string, bool) {
	u, err := url.Parse(strings.TrimSpace(raw))
	if err != nil || u.Scheme != "https" || u.User != nil || u.RawQuery != "" || u.Fragment != "" || u.Opaque != "" {
		return "", false
	}
	host := strings.ToLower(u.Hostname())
	if !originHostPattern.MatchString(host) || (u.Port() != "" && !originPortPattern.MatchString(u.Port())) {
		return "", false
	}
	u.Host = strings.ToLower(u.Host)
	return strings.TrimRight(u.String(), "/"), true
}

// SetMobileSettings replaces a mobile or web project's settings.
func (a *SQLAdapter) SetMobileSettings(ctx context.Context, projectID int64, in MobileSettings, actor string) error {
	if projectID <= 0 {
		return ErrInvalidRegistry
	}
	if err := a.ensureWorkspaces(ctx); err != nil {
		return err
	}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	var kind, slug, cluster, project string
	err = tx.QueryRowContext(ctx, `
		SELECT p.kind, w.slug, p.cluster, p.project FROM observability.observability_projects p
		JOIN observability.observability_workspaces w ON w.id = p.workspace_id
		WHERE p.id = $1 FOR UPDATE OF p`, projectID).Scan(&kind, &slug, &cluster, &project)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrRegistryNotFound
	}
	if err != nil {
		return err
	}
	clean, err := CleanMobileSettings(kind, in)
	if err != nil {
		return err
	}
	encoded, _ := json.Marshal(clean)
	if _, err := tx.ExecContext(ctx, `
		UPDATE observability.observability_projects SET mobile_settings = $2::jsonb, updated_by = $3, updated_at = NOW()
		WHERE id = $1`, projectID, string(encoded), actor); err != nil {
		return err
	}
	journeys := make([]string, 0, len(clean.Journeys))
	for _, j := range clean.Journeys {
		journeys = append(journeys, j.Key)
	}
	details := map[string]any{"cluster": cluster, "project": project, "hash_user_ids": clean.HashUserIDs,
		"journeys": journeys, "r8_project": clean.R8Project, "config": clean.Config, "vital_bands": clean.VitalBands}
	if err := auditWorkspace(ctx, tx, slug, "mobile-settings", actor, details); err != nil {
		return err
	}
	return tx.Commit()
}

// MobileSettingsByApp reads every app's settings, keyed by the app's name
// (the service_name its data carries): a mobile or web project's label, or the
// name the hub gives a cluster project that holds an app.
func (a *SQLAdapter) MobileSettingsByApp(ctx context.Context) (map[string]MobileSettings, error) {
	names, err := a.hubAppNames(ctx)
	if err != nil {
		return nil, err
	}
	rows, err := a.db.QueryContext(ctx, `
		SELECT cluster, project, mobile_settings::text FROM observability.observability_projects
		WHERE kind IN ('mobile', 'web', 'agent') AND mobile_settings <> '{}'::jsonb`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[string]MobileSettings{}
	for rows.Next() {
		var cluster, app, raw string
		if err := rows.Scan(&cluster, &app, &raw); err != nil {
			return nil, err
		}
		if name, ok := names[cluster+"/"+app]; ok {
			app = name
		}
		var s MobileSettings
		if json.Unmarshal([]byte(raw), &s) == nil {
			out[app] = s
		}
	}
	return out, rows.Err()
}

// MobileSettingsSource gives every app's settings; SQLAdapter is the real one.
type MobileSettingsSource interface {
	MobileSettingsByApp(ctx context.Context) (map[string]MobileSettings, error)
}

// mobileSettingsCache keeps the settings a minute, so a page read does not
// query the registry each time; a failed read keeps the last answer.
type mobileSettingsCache struct {
	src  MobileSettingsSource
	mu   sync.Mutex
	at   time.Time
	data map[string]MobileSettings
}

const mobileSettingsTTL = time.Minute

func (c *mobileSettingsCache) get(ctx context.Context) map[string]MobileSettings {
	if c == nil || c.src == nil {
		return nil
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.data != nil && time.Since(c.at) < mobileSettingsTTL {
		return c.data
	}
	data, err := c.src.MobileSettingsByApp(ctx)
	if err != nil {
		return c.data
	}
	c.data, c.at = data, time.Now()
	return data
}

// WithMobileSettings gives the Mobile page each app's journeys and R8 project.
func (s *Service) WithMobileSettings(src MobileSettingsSource) *Service {
	s.mobileSettings = &mobileSettingsCache{src: src}
	return s
}

// MobileSettingsOf is one app's settings (zero when none are set).
func (s *Service) MobileSettingsOf(ctx context.Context, app string) MobileSettings {
	return s.mobileSettings.get(ctx)[app]
}
