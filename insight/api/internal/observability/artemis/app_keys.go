package artemis

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"database/sql"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"net/url"
	"regexp"
	"sort"
	"strings"
	"time"
)

// App keys and origins of mobile and web projects (workspaces plan, phase 3).
//
// A mobile or web project sends through the hub's intake with its own key.
// core-api makes the key, shows it once and keeps only its SHA-256; the hub's
// controller (artemis-hub-control) asks for the list of apps with their key
// hashes every minute and hands it to the intake. A new key replaces the old
// ones after a grace period, so a released app keeps sending until its next
// release carries the new key.

const (
	appKeyPrefix = "aem_"
	// AppKeyGraceDefault is how long the keys a new key replaces keep working.
	AppKeyGraceDefault = 7 * 24 * time.Hour
	appKeyGraceMax     = 90 * 24 * time.Hour
	maxOrigins         = 20
)

// AppKey is a key as administrators see it: never the key itself.
type AppKey struct {
	ID        int64      `json:"id"`
	ProjectID int64      `json:"project_id"`
	Hint      string     `json:"hint"`
	CreatedBy string     `json:"created_by"`
	CreatedAt time.Time  `json:"created_at"`
	ExpiresAt *time.Time `json:"expires_at,omitempty"`
	RevokedAt *time.Time `json:"revoked_at,omitempty"`
	// Kind is the app the key is for: "web" or "mobile" (a cluster project
	// may hold both).
	Kind string `json:"kind"`
}

// Active says whether the intake still accepts it.
func (k AppKey) Active(now time.Time) bool {
	return k.RevokedAt == nil && (k.ExpiresAt == nil || k.ExpiresAt.After(now))
}

// HubApp is one app the hub's intake accepts, as hub-control receives it.
type HubApp struct {
	Name      string   `json:"name"`
	Cluster   string   `json:"cluster"`
	Project   string   `json:"project"`
	Env       string   `json:"env"`
	Origins   []string `json:"origins"`
	KeySHA256 []string `json:"key_sha256"`
	// HashUserIDs makes the intake hash user id, name and email.
	HashUserIDs bool `json:"hash_user_ids,omitempty"`
	// Config is the SDK's remote config, served by the intake's /v1/config.
	Config *MobileRemoteConfig `json:"config,omitempty"`
}

// HubAppsRevision names a list of apps, so the controller applies it once.
func HubAppsRevision(apps []HubApp) string {
	encoded, _ := json.Marshal(apps)
	sum := sha256.Sum256(encoded)
	return hex.EncodeToString(sum[:8])
}

// An origin's host is a plain DNS name (no wildcard: the intake compares
// origins exactly) and its port only digits.
var (
	originHostPattern = regexp.MustCompile(`^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)*$`)
	originPortPattern = regexp.MustCompile(`^[0-9]{1,5}$`)
)

// CleanOrigins keeps https (or http://localhost) origins as scheme://host[:port],
// lower case, without duplicates. Anything else is refused.
func CleanOrigins(in []string) ([]string, error) {
	out := []string{}
	seen := map[string]bool{}
	for _, raw := range in {
		raw = strings.TrimSpace(raw)
		if raw == "" {
			continue
		}
		u, err := url.Parse(raw)
		if err != nil || u.Host == "" || u.User != nil || (u.Path != "" && u.Path != "/") || u.RawQuery != "" || u.Fragment != "" {
			return nil, ErrInvalidRegistry
		}
		host := strings.ToLower(u.Hostname())
		local := host == "localhost" || host == "127.0.0.1"
		if u.Scheme != "https" && !(u.Scheme == "http" && local) {
			return nil, ErrInvalidRegistry
		}
		if !originHostPattern.MatchString(host) || (u.Port() != "" && !originPortPattern.MatchString(u.Port())) {
			return nil, ErrInvalidRegistry
		}
		if !local && !strings.Contains(host, ".") {
			return nil, ErrInvalidRegistry
		}
		origin := u.Scheme + "://" + strings.ToLower(u.Host)
		if !seen[origin] {
			seen[origin] = true
			out = append(out, origin)
		}
	}
	if len(out) > maxOrigins {
		return nil, ErrInvalidRegistry
	}
	sort.Strings(out)
	return out, nil
}

func newAppKey() (string, string, error) {
	raw := make([]byte, 32)
	if _, err := rand.Read(raw); err != nil {
		return "", "", err
	}
	key := appKeyPrefix + base64.RawURLEncoding.EncodeToString(raw)
	sum := sha256.Sum256([]byte(key))
	return key, hex.EncodeToString(sum[:]), nil
}

// CreateAppKey makes a new key for a mobile or web project and returns it:
// the only time it is seen. The project's other active keys stop working after
// grace (0 = now).
//
// appKind says which app the key is for on a cluster project ("web" or
// "mobile"); a web or mobile project's key is for its own kind, so there it
// may be empty. Only the keys of the same app are replaced.
func (a *SQLAdapter) CreateAppKey(ctx context.Context, projectID int64, appKind string, grace time.Duration, actor string) (string, AppKey, error) {
	if projectID <= 0 || grace < 0 || grace > appKeyGraceMax {
		return "", AppKey{}, ErrInvalidRegistry
	}
	if err := a.ensureWorkspaces(ctx); err != nil {
		return "", AppKey{}, err
	}
	key, digest, err := newAppKey()
	if err != nil {
		return "", AppKey{}, err
	}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return "", AppKey{}, err
	}
	defer tx.Rollback()
	var kind, slug, cluster, project string
	err = tx.QueryRowContext(ctx, `
		SELECT p.kind, w.slug, p.cluster, p.project FROM observability.observability_projects p
		JOIN observability.observability_workspaces w ON w.id = p.workspace_id
		WHERE p.id = $1 FOR UPDATE OF p`, projectID).Scan(&kind, &slug, &cluster, &project)
	if errors.Is(err, sql.ErrNoRows) {
		return "", AppKey{}, ErrRegistryNotFound
	}
	if err != nil {
		return "", AppKey{}, err
	}
	stored := ""
	switch {
	case kind == ProjectAgent && (appKind == ProjectWeb || appKind == ProjectMobile):
		stored = appKind
	case (kind == ProjectWeb || kind == ProjectMobile) && (appKind == "" || appKind == kind):
		appKind = kind
	default:
		return "", AppKey{}, ErrInvalidRegistry
	}
	if _, err := tx.ExecContext(ctx, `
		UPDATE observability.observability_app_keys k
		SET expires_at = LEAST(COALESCE(k.expires_at, NOW() + $2 * INTERVAL '1 second'), NOW() + $2 * INTERVAL '1 second')
		FROM observability.observability_projects p
		WHERE p.id = k.project_id AND k.project_id = $1 AND `+keyKindSQL+` = $3
		  AND k.revoked_at IS NULL AND (k.expires_at IS NULL OR k.expires_at > NOW())`,
		projectID, int64(grace/time.Second), appKind); err != nil {
		return "", AppKey{}, err
	}
	k := AppKey{ProjectID: projectID, Hint: key[:len(appKeyPrefix)+4], CreatedBy: actor, Kind: appKind}
	if err := tx.QueryRowContext(ctx, `
		INSERT INTO observability.observability_app_keys (project_id, key_sha256, key_hint, created_by, app_kind)
		VALUES ($1, $2, $3, $4, $5) RETURNING id, created_at`, projectID, digest, k.Hint, actor, stored).Scan(&k.ID, &k.CreatedAt); err != nil {
		return "", AppKey{}, err
	}
	if err := auditWorkspace(ctx, tx, slug, "app-key", actor, map[string]any{
		"cluster": cluster, "project": project, "key": k.Hint, "app": appKind, "grace_hours": int64(grace / time.Hour),
	}); err != nil {
		return "", AppKey{}, err
	}
	return key, k, tx.Commit()
}

// RevokeAppKey stops one key at once.
func (a *SQLAdapter) RevokeAppKey(ctx context.Context, id int64, actor string) error {
	if id <= 0 {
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
	var hint, slug, cluster, project string
	err = tx.QueryRowContext(ctx, `
		UPDATE observability.observability_app_keys k SET revoked_at = NOW()
		FROM observability.observability_projects p, observability.observability_workspaces w
		WHERE k.id = $1 AND p.id = k.project_id AND w.id = p.workspace_id AND k.revoked_at IS NULL
		RETURNING k.key_hint, w.slug, p.cluster, p.project`, id).Scan(&hint, &slug, &cluster, &project)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrRegistryNotFound
	}
	if err != nil {
		return err
	}
	if err := auditWorkspace(ctx, tx, slug, "app-key-revoke", actor, map[string]any{"cluster": cluster, "project": project, "key": hint}); err != nil {
		return err
	}
	return tx.Commit()
}

// SetProjectOrigins sets the web pages allowed to send a project's browser
// RUM: a web project's, or a cluster project's that takes its own frontends'.
func (a *SQLAdapter) SetProjectOrigins(ctx context.Context, projectID int64, origins []string, actor string) error {
	clean, err := CleanOrigins(origins)
	if err != nil || projectID <= 0 {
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
	encoded, _ := json.Marshal(clean)
	var slug, cluster, project string
	err = tx.QueryRowContext(ctx, `
		UPDATE observability.observability_projects p SET origins = $2::jsonb, updated_by = $3, updated_at = NOW()
		FROM observability.observability_workspaces w
		WHERE p.id = $1 AND w.id = p.workspace_id AND p.kind IN ('web', 'agent')
		RETURNING w.slug, p.cluster, p.project`, projectID, string(encoded), actor).Scan(&slug, &cluster, &project)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrRegistryNotFound
	}
	if err != nil {
		return err
	}
	if err := auditWorkspace(ctx, tx, slug, "origins", actor, map[string]any{"cluster": cluster, "project": project, "origins": clean}); err != nil {
		return err
	}
	return tx.Commit()
}

// HubApps lists every project with an active key (mobile, web, and cluster
// projects that take their frontends' RUM), for the hub's controller. A
// project without one is left out: the intake would refuse it anyway.
func (a *SQLAdapter) HubApps(ctx context.Context) ([]HubApp, error) {
	if err := a.ensureWorkspaces(ctx); err != nil {
		return nil, err
	}
	rows, err := a.db.QueryContext(ctx, `
		SELECT p.cluster, p.project, p.kind, p.origins::text, p.mobile_settings::text, k.key_sha256
		FROM observability.observability_projects p
		JOIN observability.observability_app_keys k ON k.project_id = p.id
		WHERE p.kind IN ('mobile', 'web', 'agent') AND k.revoked_at IS NULL AND (k.expires_at IS NULL OR k.expires_at > NOW())
		ORDER BY p.cluster, p.project, k.key_sha256`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []HubApp{}
	clusterApp := []bool{}
	index := map[string]int{}
	for rows.Next() {
		var cluster, project, kind, origins, settings, digest string
		if err := rows.Scan(&cluster, &project, &kind, &origins, &settings, &digest); err != nil {
			return nil, err
		}
		key := cluster + "/" + project
		i, ok := index[key]
		if !ok {
			app := HubApp{Name: project, Cluster: cluster, Project: project, Origins: []string{}, KeySHA256: []string{}}
			var own MobileSettings
			if json.Unmarshal([]byte(settings), &own) == nil {
				app.HashUserIDs = own.HashUserIDs
				if TakesMobile(kind) {
					app.Config = own.Config
				}
			}
			if TakesWebRUM(kind) {
				_ = json.Unmarshal([]byte(origins), &app.Origins)
				if app.Origins == nil {
					app.Origins = []string{}
				}
			}
			i = len(out)
			index[key] = i
			out = append(out, app)
			clusterApp = append(clusterApp, kind == ProjectAgent)
		}
		out[i].KeySHA256 = append(out[i].KeySHA256, digest)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	return uniqueAppNames(out, clusterApp), nil
}

// hubAppNames maps each project that holds an app (cluster/project) to the
// name the hub gives it: the service_name its app data carries.
func (a *SQLAdapter) hubAppNames(ctx context.Context) (map[string]string, error) {
	apps, err := a.HubApps(ctx)
	if err != nil {
		return nil, err
	}
	out := make(map[string]string, len(apps))
	for _, app := range apps {
		out[app.Cluster+"/"+app.Project] = app.Name
	}
	return out, nil
}

// uniqueAppNames keeps every app's name its own: the intake finds an app by
// name. A mobile or web app keeps its slug; a cluster project whose label is
// already some app's name reports as cluster-project instead.
func uniqueAppNames(apps []HubApp, clusterApp []bool) []HubApp {
	taken := map[string]bool{}
	for i, app := range apps {
		if !clusterApp[i] {
			taken[app.Name] = true
		}
	}
	for i := range apps {
		if !clusterApp[i] {
			continue
		}
		if taken[apps[i].Name] {
			apps[i].Name = apps[i].Cluster + "-" + apps[i].Project
		}
		taken[apps[i].Name] = true
	}
	return apps
}

// ErrUnknownAppKey is a key no mobile project holds (or one revoked or expired).
var ErrUnknownAppKey = errors.New("artemis: unknown app key")

// MobileAppOfKey names the mobile app an active key belongs to, the name the
// intake gives its lines, for the SDK tooling's debug-file uploads.
func (a *SQLAdapter) MobileAppOfKey(ctx context.Context, key string) (string, error) {
	key = strings.TrimSpace(key)
	if !strings.HasPrefix(key, appKeyPrefix) || len(key) > 200 {
		return "", ErrUnknownAppKey
	}
	if err := a.ensureWorkspaces(ctx); err != nil {
		return "", err
	}
	sum := sha256.Sum256([]byte(key))
	var cluster, project string
	err := a.db.QueryRowContext(ctx, `
		SELECT p.cluster, p.project
		FROM observability.observability_projects p
		JOIN observability.observability_app_keys k ON k.project_id = p.id
		WHERE k.key_sha256 = $1 AND `+keyKindSQL+` = 'mobile'
		  AND k.revoked_at IS NULL AND (k.expires_at IS NULL OR k.expires_at > NOW())
		LIMIT 1`, hex.EncodeToString(sum[:])).Scan(&cluster, &project)
	if errors.Is(err, sql.ErrNoRows) {
		return "", ErrUnknownAppKey
	}
	if err != nil {
		return "", err
	}
	// A cluster project's app is named by the hub, which may differ from its label.
	names, err := a.hubAppNames(ctx)
	if err != nil {
		return "", err
	}
	if name, ok := names[cluster+"/"+project]; ok {
		return name, nil
	}
	return project, nil
}

// appKeysByProject reads every key (active or not, newest first) for the registry.
func (a *SQLAdapter) appKeysByProject(ctx context.Context) (map[int64][]AppKey, error) {
	rows, err := a.db.QueryContext(ctx, `
		SELECT k.id, k.project_id, k.key_hint, k.created_by, k.created_at, k.expires_at, k.revoked_at, `+keyKindSQL+`
		FROM observability.observability_app_keys k
		JOIN observability.observability_projects p ON p.id = k.project_id
		WHERE k.revoked_at IS NULL OR k.revoked_at > NOW() - INTERVAL '30 days'
		ORDER BY k.created_at DESC, k.id DESC`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[int64][]AppKey{}
	for rows.Next() {
		var k AppKey
		var expires, revoked sql.NullTime
		if err := rows.Scan(&k.ID, &k.ProjectID, &k.Hint, &k.CreatedBy, &k.CreatedAt, &expires, &revoked, &k.Kind); err != nil {
			return nil, err
		}
		if expires.Valid {
			k.ExpiresAt = &expires.Time
		}
		if revoked.Valid {
			k.RevokedAt = &revoked.Time
		}
		out[k.ProjectID] = append(out[k.ProjectID], k)
	}
	return out, rows.Err()
}

// HubAppsState is what the registry shows about the hub having the app list.
type HubAppsState struct {
	Revision        string     `json:"revision"`
	AppliedRevision string     `json:"applied_revision"`
	LastSeenAt      *time.Time `json:"last_seen_at"`
}

// HubAppsStatus compares the current app list with what the hub last applied.
func (a *SQLAdapter) HubAppsStatus(ctx context.Context) (HubAppsState, error) {
	apps, err := a.HubApps(ctx)
	if err != nil {
		return HubAppsState{}, err
	}
	state := HubAppsState{Revision: HubAppsRevision(apps)}
	var seen sql.NullTime
	err = a.db.QueryRowContext(ctx, `SELECT applied_apps_revision, last_seen_at FROM observability.observability_hub_settings WHERE id = $1`, hubSettingsSingle).
		Scan(&state.AppliedRevision, &seen)
	if err != nil && !errors.Is(err, sql.ErrNoRows) {
		return HubAppsState{}, err
	}
	if seen.Valid {
		state.LastSeenAt = &seen.Time
	}
	return state, nil
}
