package artemis

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"regexp"
	"sort"
	"time"
)

// The hub's settings an administrator changes on Manage Observability › Hub.
// The hub cannot be reached from here, so a controller beside it
// (artemis-hub-control) asks for them every minute with its own key and writes
// them where the hub reads them; it reports which revision it applied, and the
// volumes it sees. Three kinds of setting, none of which restarts anything:
//   - disk guards: when each store's guard deletes its oldest data;
//   - retention: how long traces, profiles and logs are kept (the profile
//     store's guard deletes older blocks; Tempo since hub chart 1.6.17 and Loki
//     read a per-tenant override, so the trace store's guard is gone with its disk);
//   - volume sizes: the hub's volumes grow online (Longhorn), never shrink;
//   - disk alerts: how full each volume gets before the hub warns, then raises
//     a critical alert (the controller writes vmalert's rules);
//   - metric retention: the one setting that restarts a store, the metric
//     store's replicas one at a time;
//   - auto-grow: a volume grows by a step once it passes a mark, up to a cap.
//     Decided here on each check-in (this side reads how full volumes are);
//     the controller grows it as it grows any volume.
const (
	// HubControlPoll is how often the hub's controller asks, in seconds.
	HubControlPoll = 60

	hubGuardHighMin   = 50
	hubGuardHighMax   = 95
	hubGuardLowMin    = 10
	hubGuardMinGap    = 5
	hubGuardAgeMin    = 60
	hubGuardAgeMax    = 7 * 24 * 60
	hubSettingsSingle = 1

	hubRetentionMin = 24
	// The stores' own retention in the chart (hub.storeRetention); a setting
	// can shorten it, never lengthen it.
	hubRetentionMax     = 30 * 24
	hubRetentionDefault = 15 * 24
	// The longest a trace may take before it counts as slow: an hour.
	hubSlowMaxMs = 3_600_000
	// The largest size a volume can be set to, in GiB.
	hubVolumeMaxGiB = 2048

	// Disk alerts: warning between these, critical above warning and at most 99.
	hubAlertWarningMin  = 50
	hubAlertWarningMax  = 98
	hubAlertCriticalMax = 99
	// Metric retention in days. 0 keeps the chart's.
	hubMetricRetentionMin = 7
	hubMetricRetentionMax = 400
	// Auto-grow: the mark, the step and how far.
	hubGrowAtMin   = 50
	hubGrowAtMax   = 95
	hubGrowStepMax = 500
)

// DefaultHubVolumeAlert is when a volume nobody set alerts (the chart's rules).
var DefaultHubVolumeAlert = HubVolumeAlert{WarningPercent: 80, CriticalPercent: 90}

// HubRetentionStores are the kinds of data whose retention is set here, in the
// order the page lists them. Metrics are not among them: VictoriaMetrics reads
// its retention from a flag, so changing it restarts the store.
var HubRetentionStores = []string{"traces", "profiles", "logs"}

// hubGuardOfRetention is the disk guard that enforces a kind's retention; logs
// have none (Loki on object storage deletes them itself).
var hubGuardOfRetention = map[string]string{"traces": "tempo", "profiles": "pyroscope"}

// HubGuardStores are the stores with a disk guard, in the order the page lists them.
var HubGuardStores = []string{"tempo", "pyroscope", "vmstorage", "loki"}

// DefaultHubGuard is what a guard does until an administrator changes it (the
// chart's own defaults, hub.diskGuard).
var DefaultHubGuard = HubGuardSettings{Enabled: true, HighPercent: 85, LowPercent: 75, MinAgeMinutes: 360}

// ErrInvalidHubSettings carries the reason in its message.
var ErrInvalidHubSettings = errors.New("artemis: invalid hub settings")

// HubGuardSettings is one store's disk guard.
type HubGuardSettings struct {
	Enabled       bool `json:"enabled"`
	HighPercent   int  `json:"high_percent"`
	LowPercent    int  `json:"low_percent"`
	MinAgeMinutes int  `json:"min_age_minutes"`
}

// HubSettings is everything an administrator sets for the hub.
type HubSettings struct {
	Guards map[string]HubGuardSettings `json:"guards"`
	// RetentionHours per HubRetentionStores kind.
	RetentionHours map[string]int `json:"retention_hours"`
	// VolumeGiB is the size asked for a volume, by claim name. A volume not
	// listed keeps its size.
	VolumeGiB map[string]int `json:"volume_gib"`
	// VolumeAlerts is when a volume alerts, by claim name; a volume not listed
	// alerts at DefaultHubVolumeAlert.
	VolumeAlerts map[string]HubVolumeAlert `json:"volume_alerts"`
	// MetricRetentionDays is how long the metric store keeps data at full
	// resolution; 0 keeps the chart's. Changing it restarts the metric store.
	MetricRetentionDays int `json:"metric_retention_days"`
	// AutoGrow is what grows on its own, by claim; a volume not listed only alerts.
	AutoGrow map[string]HubAutoGrow `json:"auto_grow"`
	// TraceThin is nil until an administrator sets it: the trace store then
	// keeps what it was started with.
	TraceThin *HubTraceThin `json:"trace_thin,omitempty"`
}

// HubAutoGrow grows a volume by StepGiB once it is AtPercent full, never past MaxGiB.
type HubAutoGrow struct {
	AtPercent int `json:"at_percent"`
	StepGiB   int `json:"step_gib"`
	MaxGiB    int `json:"max_gib"`
}

// HubTraceThin is what stays of traces older than FullDays, up to their
// retention: those with an error, those of SlowMs or more that are slow for
// their endpoint, examples of every endpoint, and SamplePercent of the rest.
type HubTraceThin struct {
	Enabled       bool    `json:"enabled"`
	FullDays      int     `json:"full_days"`
	SlowMs        int     `json:"slow_ms"`
	SamplePercent float64 `json:"sample_percent"`
}

// HubVolumeAlert is how full a volume gets before the hub alerts.
type HubVolumeAlert struct {
	WarningPercent  int `json:"warning_percent"`
	CriticalPercent int `json:"critical_percent"`
}

// HubClaim is one of the hub's volumes as its controller sees it.
type HubClaim struct {
	Name string `json:"name"`
	// Store is the workload that mounts it (tempo, loki-write, …), when known.
	Store        string `json:"store"`
	CapacityGiB  int    `json:"capacity_gib"`
	RequestedGiB int    `json:"requested_gib"`
	// MaxGrowthGiB is how much the volume can still grow on the disks its
	// replicas sit on; -1 when the controller cannot tell.
	MaxGrowthGiB int  `json:"max_growth_gib"`
	Replicas     int  `json:"replicas"`
	Resizing     bool `json:"resizing"`
	// Expandable is false when the volume's storage class does not allow growth.
	Expandable bool `json:"expandable"`
}

// HubSettingsState is the settings and how far the hub got with them.
type HubSettingsState struct {
	Settings        HubSettings `json:"settings"`
	Revision        int64       `json:"revision"`
	ChangedBy       string      `json:"changed_by"`
	ChangedAt       *time.Time  `json:"changed_at"`
	AppliedRevision int64       `json:"applied_revision"`
	Message         string      `json:"message"`
	LastSeenAt      *time.Time  `json:"last_seen_at"`
	PollSeconds     int         `json:"poll_seconds"`
	Volumes         []HubClaim  `json:"volumes"`
	// MetricRetention is the metric store's retention as the controller
	// last saw it ("30d"), empty from an older controller.
	MetricRetention string `json:"metric_retention"`
}

// HubControlReport is what the hub's controller sends.
type HubControlReport struct {
	// AppliedAppsRevision is the mobile/web app list the intake runs, from a
	// controller that knows about apps (nil from an older one).
	AppliedAppsRevision *string `json:"applied_apps_revision"`
	AppliedRevision     int64   `json:"applied_revision"`
	// AppliedSyntheticsRevision is the check list the managed Gatus runs,
	// from a controller that writes it (nil from an older one).
	AppliedSyntheticsRevision *string    `json:"applied_synthetics_revision"`
	Message                   string     `json:"message"`
	Volumes                   []HubClaim `json:"volumes"`
	// MetricRetention is vmstorage's -retentionPeriod ("30d"), from a
	// controller that manages it (nil from an older one).
	MetricRetention *string `json:"metric_retention"`
}

// HubControlAnswer tells the hub's controller what to apply. Revision 0 means
// nobody has changed anything: the chart's values stand.
type HubControlAnswer struct {
	Revision       int64                       `json:"revision"`
	Guards         map[string]HubGuardSettings `json:"guards"`
	RetentionHours map[string]int              `json:"retention_hours"`
	VolumeGiB      map[string]int              `json:"volume_gib"`
	// VolumeAlerts is sent on every answer, revision 0 included: the
	// controller writes the disk alert rules from it.
	VolumeAlerts        map[string]HubVolumeAlert `json:"volume_alerts"`
	MetricRetentionDays int                       `json:"metric_retention_days,omitempty"`
	TraceThin           *HubTraceThin             `json:"trace_thin,omitempty"`
	PollSeconds         int                       `json:"poll_seconds"`
	// MobileApps is every mobile and web project with an active key, and its
	// revision. Left out when it cannot be read, so the hub keeps what it has.
	// A pointer, so an empty list is still sent (every key revoked).
	MobileApps         *[]HubApp `json:"mobile_apps,omitempty"`
	MobileAppsRevision string    `json:"mobile_apps_revision,omitempty"`
	// SyntheticChecks is the managed Gatus's checks added from Uptime Checks
	// (phase 17.1b), left out when they cannot be read.
	SyntheticChecks         *[]HubSyntheticCheck `json:"synthetic_checks,omitempty"`
	SyntheticChecksRevision string               `json:"synthetic_checks_revision,omitempty"`
}

// withDefaults fills in a store nobody set.
func (s HubSettings) withDefaults() HubSettings {
	guards := make(map[string]HubGuardSettings, len(HubGuardStores))
	for _, store := range HubGuardStores {
		guard, ok := s.Guards[store]
		if !ok {
			guard = DefaultHubGuard
		}
		guards[store] = guard
	}
	retention := make(map[string]int, len(HubRetentionStores))
	for _, store := range HubRetentionStores {
		hours, ok := s.RetentionHours[store]
		if !ok {
			hours = hubRetentionDefault
		}
		retention[store] = hours
	}
	volumes := make(map[string]int, len(s.VolumeGiB))
	for name, gib := range s.VolumeGiB {
		volumes[name] = gib
	}
	alerts := make(map[string]HubVolumeAlert, len(s.VolumeAlerts))
	for name, alert := range s.VolumeAlerts {
		if alert != DefaultHubVolumeAlert {
			alerts[name] = alert
		}
	}
	grow := make(map[string]HubAutoGrow, len(s.AutoGrow))
	for name, g := range s.AutoGrow {
		grow[name] = g
	}
	return HubSettings{Guards: guards, RetentionHours: retention, VolumeGiB: volumes, VolumeAlerts: alerts, MetricRetentionDays: s.MetricRetentionDays, AutoGrow: grow, TraceThin: s.TraceThin}
}

// ValidateHubSettings checks every store is known and its limits make sense:
// the guard deletes down to low once used passes high, so low sits clearly
// below high, and recent data is never eligible. Retention never goes below
// what the store's guard keeps anyway. Volumes are checked against what the
// controller reported, by validateHubVolumes.
func ValidateHubSettings(s HubSettings) error {
	known := map[string]bool{}
	for _, store := range HubGuardStores {
		known[store] = true
	}
	for store, g := range s.Guards {
		if !known[store] {
			return fmt.Errorf("%w: unknown store %q", ErrInvalidHubSettings, store)
		}
		switch {
		case g.HighPercent < hubGuardHighMin || g.HighPercent > hubGuardHighMax:
			return fmt.Errorf("%w: %s starts deleting between %d%% and %d%%", ErrInvalidHubSettings, store, hubGuardHighMin, hubGuardHighMax)
		case g.LowPercent < hubGuardLowMin || g.LowPercent > g.HighPercent-hubGuardMinGap:
			return fmt.Errorf("%w: %s deletes down to between %d%% and %d points below where it starts", ErrInvalidHubSettings, store, hubGuardLowMin, hubGuardMinGap)
		case g.MinAgeMinutes < hubGuardAgeMin || g.MinAgeMinutes > hubGuardAgeMax:
			return fmt.Errorf("%w: %s keeps data younger than 1 hour to 7 days", ErrInvalidHubSettings, store)
		}
	}
	known = map[string]bool{}
	for _, store := range HubRetentionStores {
		known[store] = true
	}
	full := s.withDefaults()
	for store, hours := range s.RetentionHours {
		if !known[store] {
			return fmt.Errorf("%w: unknown kind of data %q", ErrInvalidHubSettings, store)
		}
		if hours < hubRetentionMin || hours > hubRetentionMax {
			return fmt.Errorf("%w: %s are kept between 1 and 30 days", ErrInvalidHubSettings, store)
		}
		if guard, ok := hubGuardOfRetention[store]; ok && hours*60 < full.Guards[guard].MinAgeMinutes {
			return fmt.Errorf("%w: %s are kept at least as long as their disk guard never deletes", ErrInvalidHubSettings, store)
		}
	}
	if thin := s.TraceThin; thin != nil {
		switch {
		case thin.FullDays < 1 || thin.FullDays > hubRetentionMax/24:
			return fmt.Errorf("%w: every trace is kept for 1 to %d days", ErrInvalidHubSettings, hubRetentionMax/24)
		case thin.Enabled && thin.FullDays*24 >= full.RetentionHours["traces"]:
			return fmt.Errorf("%w: every trace is kept for fewer days than traces are kept at all", ErrInvalidHubSettings)
		case thin.SlowMs < 1 || thin.SlowMs > hubSlowMaxMs:
			return fmt.Errorf("%w: a slow trace takes 1 to %d ms", ErrInvalidHubSettings, hubSlowMaxMs)
		case !(thin.SamplePercent >= 0 && thin.SamplePercent <= 100):
			return fmt.Errorf("%w: the sample is between 0%% and 100%%", ErrInvalidHubSettings)
		}
	}
	for name, alert := range s.VolumeAlerts {
		if !hubClaimName.MatchString(name) {
			return fmt.Errorf("%w: volume name %q", ErrInvalidHubSettings, name)
		}
		if alert.WarningPercent < hubAlertWarningMin || alert.WarningPercent > hubAlertWarningMax ||
			alert.CriticalPercent <= alert.WarningPercent || alert.CriticalPercent > hubAlertCriticalMax {
			return fmt.Errorf("%w: %s warns between %d%% and %d%%, and is critical above that, at most %d%%", ErrInvalidHubSettings, name, hubAlertWarningMin, hubAlertWarningMax, hubAlertCriticalMax)
		}
	}
	for name, g := range s.AutoGrow {
		if !hubClaimName.MatchString(name) {
			return fmt.Errorf("%w: volume name %q", ErrInvalidHubSettings, name)
		}
		if g.AtPercent < hubGrowAtMin || g.AtPercent > hubGrowAtMax || g.StepGiB < 1 || g.StepGiB > hubGrowStepMax || g.MaxGiB < 1 || g.MaxGiB > hubVolumeMaxGiB {
			return fmt.Errorf("%w: %s grows from %d%% to %d%% full, by 1 to %d GiB, up to at most %d GiB", ErrInvalidHubSettings, name, hubGrowAtMin, hubGrowAtMax, hubGrowStepMax, hubVolumeMaxGiB)
		}
	}
	if d := s.MetricRetentionDays; d != 0 && (d < hubMetricRetentionMin || d > hubMetricRetentionMax) {
		return fmt.Errorf("%w: metrics are kept between %d and %d days", ErrInvalidHubSettings, hubMetricRetentionMin, hubMetricRetentionMax)
	}
	return nil
}

// hubClaimName is a Kubernetes object name, which the controller writes into a
// PromQL label matcher: nothing that could end the string.
var hubClaimName = regexp.MustCompile(`^[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?$`)

// validateHubGrowth checks each auto-grow names a volume that can grow, and
// a cap no smaller than the volume already is.
func validateHubGrowth(grow map[string]HubAutoGrow, reported []HubClaim) error {
	byName := make(map[string]HubClaim, len(reported))
	for _, volume := range reported {
		byName[volume.Name] = volume
	}
	for name, g := range grow {
		volume, ok := byName[name]
		switch {
		case !ok:
			return fmt.Errorf("%w: the hub reports no volume %q", ErrInvalidHubSettings, name)
		case !volume.Expandable:
			return fmt.Errorf("%w: %s cannot grow (its storage class does not allow it)", ErrInvalidHubSettings, name)
		case g.MaxGiB < volume.RequestedGiB:
			return fmt.Errorf("%w: %s is already %d GiB, more than it may grow to", ErrInvalidHubSettings, name, volume.RequestedGiB)
		}
	}
	return nil
}

// HubGrowth is what auto-grow asks of one volume on a check-in.
type HubGrowth struct {
	Claim string
	From  int
	To    int
}

// hubFilesystemShare is how much of a claim's size its filesystem shows at
// least once it has caught up with a resize (ext4 keeps a few percent).
const hubFilesystemShare = 0.9

// hubAutoGrowth is the volumes to grow now: set to grow, past their mark, not
// already growing, and below their cap and the room on their disks. One step
// at a time: the next waits until the volume and its filesystem have grown and
// it passes the mark again. A volume whose room the controller cannot tell
// never grows on its own (Longhorn would leave it stuck resizing).
func hubAutoGrowth(grow map[string]HubAutoGrow, reported []HubClaim, usage map[string]HubVolumeUse) []HubGrowth {
	var out []HubGrowth
	for _, volume := range reported {
		g, ok := grow[volume.Name]
		if !ok || !volume.Expandable || volume.Resizing || volume.CapacityGiB < volume.RequestedGiB || volume.MaxGrowthGiB <= 0 {
			continue
		}
		use, ok := usage[volume.Name]
		// The kubelet still shows the filesystem from before the last resize:
		// its percentage would ask for a second step at once.
		if !ok || use.CapacityBytes < hubFilesystemShare*float64(volume.CapacityGiB)*(1<<30) {
			continue
		}
		if 100*use.UsedBytes/use.CapacityBytes < float64(g.AtPercent) {
			continue
		}
		to := min(volume.RequestedGiB+g.StepGiB, g.MaxGiB, hubVolumeMaxGiB, volume.RequestedGiB+volume.MaxGrowthGiB)
		if to > volume.RequestedGiB {
			out = append(out, HubGrowth{Claim: volume.Name, From: volume.RequestedGiB, To: to})
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Claim < out[j].Claim })
	return out
}

// validateHubAlerts checks each volume alert names a volume the hub reported,
// when it reported any.
func validateHubAlerts(alerts map[string]HubVolumeAlert, reported []HubClaim) error {
	if len(reported) == 0 {
		return nil
	}
	known := make(map[string]bool, len(reported))
	for _, volume := range reported {
		known[volume.Name] = true
	}
	for name := range alerts {
		if !known[name] {
			return fmt.Errorf("%w: the hub reports no volume %q", ErrInvalidHubSettings, name)
		}
	}
	return nil
}

// validateHubVolumes checks each size against the volume the controller last
// reported: a known volume, never smaller than it is, and within the room left
// on the disks its replicas sit on.
func validateHubVolumes(sizes map[string]int, reported []HubClaim) error {
	byName := make(map[string]HubClaim, len(reported))
	for _, volume := range reported {
		byName[volume.Name] = volume
	}
	for name, gib := range sizes {
		volume, ok := byName[name]
		switch {
		case !ok:
			return fmt.Errorf("%w: the hub reports no volume %q", ErrInvalidHubSettings, name)
		case gib < volume.RequestedGiB:
			return fmt.Errorf("%w: %s is %d GiB and volumes never shrink", ErrInvalidHubSettings, name, volume.RequestedGiB)
		case gib == volume.RequestedGiB:
			continue
		case !volume.Expandable:
			return fmt.Errorf("%w: %s cannot grow (its storage class does not allow it)", ErrInvalidHubSettings, name)
		case gib > hubVolumeMaxGiB:
			return fmt.Errorf("%w: %s can be at most %d GiB", ErrInvalidHubSettings, name, hubVolumeMaxGiB)
		case volume.MaxGrowthGiB >= 0 && gib-volume.RequestedGiB > volume.MaxGrowthGiB:
			return fmt.Errorf("%w: %s can grow by at most %d GiB on the disks it sits on", ErrInvalidHubSettings, name, volume.MaxGrowthGiB)
		}
	}
	return nil
}

// grownVolumes keeps the sizes that ask for more than the volume has, so a
// volume that has since grown past a saved size is left alone.
func grownVolumes(sizes map[string]int, reported []HubClaim) map[string]int {
	requested := make(map[string]int, len(reported))
	for _, volume := range reported {
		requested[volume.Name] = volume.RequestedGiB
	}
	grow := map[string]int{}
	for name, gib := range sizes {
		if current, ok := requested[name]; ok && gib > current {
			grow[name] = gib
		}
	}
	return grow
}

// HubSettings reads the settings, the defaults while nobody has changed them.
func (a *SQLAdapter) HubSettings(ctx context.Context) (HubSettingsState, error) {
	a.ensureSchema(ctx)
	return readHubSettings(ctx, a.db)
}

type rowQuerier interface {
	QueryRowContext(ctx context.Context, query string, args ...any) *sql.Row
}

func readHubSettings(ctx context.Context, db rowQuerier) (HubSettingsState, error) {
	state := HubSettingsState{PollSeconds: HubControlPoll}
	var settings, volumes string
	var changedAt, lastSeen sql.NullTime
	err := db.QueryRowContext(ctx, `
		SELECT settings::text, revision, changed_by, changed_at, applied_revision, reported_message, last_seen_at, reported_volumes::text, reported_metric_retention
		FROM observability.observability_hub_settings WHERE id = $1`, hubSettingsSingle).
		Scan(&settings, &state.Revision, &state.ChangedBy, &changedAt, &state.AppliedRevision, &state.Message, &lastSeen, &volumes, &state.MetricRetention)
	if errors.Is(err, sql.ErrNoRows) {
		state.Settings = HubSettings{}.withDefaults()
		state.Volumes = []HubClaim{}
		return state, nil
	}
	if err != nil {
		return HubSettingsState{}, err
	}
	var stored HubSettings
	if err := json.Unmarshal([]byte(settings), &stored); err != nil {
		stored = HubSettings{}
	}
	state.Settings = stored.withDefaults()
	if err := json.Unmarshal([]byte(volumes), &state.Volumes); err != nil || state.Volumes == nil {
		state.Volumes = []HubClaim{}
	}
	if changedAt.Valid {
		state.ChangedAt = &changedAt.Time
	}
	if lastSeen.Valid {
		state.LastSeenAt = &lastSeen.Time
	}
	return state, nil
}

// SetHubSettings saves an administrator's settings as a new revision, audited.
func (a *SQLAdapter) SetHubSettings(ctx context.Context, settings HubSettings, by string) (HubSettingsState, error) {
	if err := ValidateHubSettings(settings); err != nil {
		return HubSettingsState{}, err
	}
	settings = settings.withDefaults()
	encoded, err := json.Marshal(settings)
	if err != nil {
		return HubSettingsState{}, err
	}
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return HubSettingsState{}, err
	}
	defer tx.Rollback()
	before, err := readHubSettings(ctx, tx)
	if err != nil {
		return HubSettingsState{}, err
	}
	if err := validateHubVolumes(settings.VolumeGiB, before.Volumes); err != nil {
		return HubSettingsState{}, err
	}
	if err := validateHubAlerts(settings.VolumeAlerts, before.Volumes); err != nil {
		return HubSettingsState{}, err
	}
	if err := validateHubGrowth(settings.AutoGrow, before.Volumes); err != nil {
		return HubSettingsState{}, err
	}
	settings.VolumeGiB = grownVolumes(settings.VolumeGiB, before.Volumes)
	encoded, err = json.Marshal(settings)
	if err != nil {
		return HubSettingsState{}, err
	}
	var revision int64
	if err := tx.QueryRowContext(ctx, `
		INSERT INTO observability.observability_hub_settings (id, settings, revision, changed_by, changed_at)
		VALUES ($1, $2::jsonb, 1, $3, NOW())
		ON CONFLICT (id) DO UPDATE SET settings = EXCLUDED.settings,
			revision = observability.observability_hub_settings.revision + 1,
			changed_by = EXCLUDED.changed_by, changed_at = NOW()
		RETURNING revision`, hubSettingsSingle, string(encoded), by).Scan(&revision); err != nil {
		return HubSettingsState{}, err
	}
	details, err := json.Marshal(map[string]any{"revision": revision, "before": before.Settings, "after": settings})
	if err != nil {
		return HubSettingsState{}, err
	}
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('artemis-hub', 'settings', 'update', $1, $2)`, by, string(details)); err != nil {
		return HubSettingsState{}, err
	}
	state, err := readHubSettings(ctx, tx)
	if err != nil {
		return HubSettingsState{}, err
	}
	return state, tx.Commit()
}

// HubCheckIn stores the controller's report and answers what to apply.
func (a *SQLAdapter) HubCheckIn(ctx context.Context, report HubControlReport) (HubControlAnswer, error) {
	a.ensureSchema(ctx)
	// The app list and applied_apps_revision live with the workspaces; a
	// failure there must not stop the hub's own settings.
	appsReady := a.ensureWorkspaces(ctx) == nil
	volumes := cleanHubVolumes(report.Volumes)
	encoded, err := json.Marshal(volumes)
	if err != nil {
		return HubControlAnswer{}, err
	}
	// A controller older than the volume report sends none: keep the last list.
	if _, err := a.db.ExecContext(ctx, `
		INSERT INTO observability.observability_hub_settings (id, applied_revision, reported_message, last_seen_at, reported_volumes)
		VALUES ($1, $2, $3, NOW(), $4::jsonb)
		ON CONFLICT (id) DO UPDATE SET applied_revision = EXCLUDED.applied_revision,
			reported_message = EXCLUDED.reported_message, last_seen_at = NOW(),
			reported_volumes = CASE WHEN $5 THEN EXCLUDED.reported_volumes ELSE observability.observability_hub_settings.reported_volumes END`,
		hubSettingsSingle, max(report.AppliedRevision, 0), clip(report.Message, 1024), string(encoded), report.Volumes != nil); err != nil {
		return HubControlAnswer{}, err
	}
	if report.MetricRetention != nil {
		if _, err := a.db.ExecContext(ctx, `UPDATE observability.observability_hub_settings SET reported_metric_retention = $2 WHERE id = $1`,
			hubSettingsSingle, clip(*report.MetricRetention, 32)); err != nil {
			return HubControlAnswer{}, err
		}
	}
	if report.AppliedAppsRevision != nil && appsReady {
		if _, err := a.db.ExecContext(ctx, `UPDATE observability.observability_hub_settings SET applied_apps_revision = $2 WHERE id = $1`,
			hubSettingsSingle, clip(*report.AppliedAppsRevision, 64)); err != nil {
			return HubControlAnswer{}, err
		}
	}
	state, err := readHubSettings(ctx, a.db)
	if err != nil {
		return HubControlAnswer{}, err
	}
	if grown, err := a.autoGrow(ctx, state); err != nil {
		// Growth waits for the next check-in; the settings still go out.
		slog.Default().WarnContext(ctx, "hub auto-grow failed", "cause", err.Error())
	} else if grown {
		if state, err = readHubSettings(ctx, a.db); err != nil {
			return HubControlAnswer{}, err
		}
	}
	answer := HubControlAnswer{
		Revision:       state.Revision,
		Guards:         state.Settings.Guards,
		RetentionHours: state.Settings.RetentionHours,
		TraceThin:      state.Settings.TraceThin,
		VolumeGiB:      grownVolumes(state.Settings.VolumeGiB, state.Volumes),
		VolumeAlerts:   state.Settings.VolumeAlerts,
		PollSeconds:    HubControlPoll,
	}
	// Revision 0 keeps the chart's retention, as for every other setting.
	if state.Revision > 0 {
		answer.MetricRetentionDays = state.Settings.MetricRetentionDays
	}
	// The app list is best effort: a failure leaves it out rather than
	// telling the hub there are no apps.
	if !appsReady {
		return answer, nil
	}
	if apps, err := a.HubApps(ctx); err == nil {
		answer.MobileApps, answer.MobileAppsRevision = &apps, HubAppsRevision(apps)
	}
	if report.AppliedSyntheticsRevision != nil {
		if err := a.setAppliedSynthetics(ctx, *report.AppliedSyntheticsRevision); err != nil {
			return HubControlAnswer{}, err
		}
	}
	if checks, err := a.hubSynthetics(ctx); err == nil {
		answer.SyntheticChecks, answer.SyntheticChecksRevision = &checks, SyntheticsRevision(checks)
	}
	return answer, nil
}

// autoGrow raises the saved size of each volume auto-grow asks for, audited,
// so the answer carries it like a size an administrator set. Reports whether
// anything grew.
func (a *SQLAdapter) autoGrow(ctx context.Context, state HubSettingsState) (bool, error) {
	if a.hubUsage == nil || state.Revision == 0 || len(state.Settings.AutoGrow) == 0 {
		return false, nil
	}
	usage, err := a.hubUsage(ctx)
	if err != nil {
		return false, err
	}
	plan := hubAutoGrowth(state.Settings.AutoGrow, state.Volumes, usage)
	if len(plan) == 0 {
		return false, nil
	}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return false, err
	}
	defer tx.Rollback()
	for _, g := range plan {
		if _, err := tx.ExecContext(ctx, `UPDATE observability.observability_hub_settings
			SET settings = jsonb_set(
				CASE WHEN jsonb_typeof(settings->'volume_gib') = 'object' THEN settings ELSE jsonb_set(settings, '{volume_gib}', '{}'::jsonb, true) END,
				ARRAY['volume_gib', $2::text], to_jsonb($3::int), true)
			WHERE id = $1`, hubSettingsSingle, g.Claim, g.To); err != nil {
			return false, err
		}
		use := usage[g.Claim]
		details, err := json.Marshal(map[string]any{"claim": g.Claim, "from_gib": g.From, "to_gib": g.To, "used_percent": 100 * use.UsedBytes / use.CapacityBytes})
		if err != nil {
			return false, err
		}
		if _, err := tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
			VALUES ('artemis-hub', $1, 'auto-grow', 'artemis-hub-control', $2)`, g.Claim, string(details)); err != nil {
			return false, err
		}
	}
	return true, tx.Commit()
}

// cleanHubVolumes keeps a sane, bounded list from the controller's report.
func cleanHubVolumes(volumes []HubClaim) []HubClaim {
	clean := make([]HubClaim, 0, min(len(volumes), 64))
	for _, volume := range volumes {
		if len(clean) == 64 {
			break
		}
		if volume.Name == "" || len(volume.Name) > 253 || volume.CapacityGiB < 0 || volume.RequestedGiB < 0 {
			continue
		}
		volume.Store = clip(volume.Store, 63)
		if volume.MaxGrowthGiB < -1 {
			volume.MaxGrowthGiB = -1
		}
		clean = append(clean, volume)
	}
	return clean
}
