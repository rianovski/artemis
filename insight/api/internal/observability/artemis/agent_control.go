package artemis

import (
	"context"
	"database/sql"
	"encoding/base64"
	"encoding/json"
	"errors"
	"regexp"
	"strconv"
	"strings"
	"time"
)

// Each installed cluster runs a small controller that asks core-api, signed
// with the cluster's own certificate, what its agents should do: run, stay
// paused (stopped, nothing collected) or remove themselves. The answer can also
// name a newer agent image, which the controller rolls out within the agent's
// own image repository. Administrators decide this on Manage Observability
// Agents; the controller reports back what it did.
const (
	AgentRun     = "run"
	AgentPaused  = "paused"
	AgentRemoved = "removed"

	// A signed report older or newer than this is refused, so a captured one
	// cannot be replayed later.
	agentControlSkew = 5 * time.Minute
	// AgentControlPoll is how often a controller asks, in seconds.
	AgentControlPoll = 60
)

// Actions an administrator takes on a cluster.
const (
	AgentActionPause      = "pause"
	AgentActionResume     = "resume"
	AgentActionRemove     = "remove"
	AgentActionUpdate     = "update"
	AgentActionAutoUpdate = "auto-update-on"
	AgentActionManualOnly = "auto-update-off"
)

var (
	// ErrInvalidAgentAction is an action not on the list, or one the cluster's
	// state does not allow (a removed cluster only comes back with a new token).
	ErrInvalidAgentAction = errors.New("artemis: invalid agent action")
	// ErrNoAgentRelease means no agent build could be found to update to.
	ErrNoAgentRelease = errors.New("artemis: no agent release is known")
)

// AgentWorkload is one of the cluster's agent workloads as its controller sees it.
type AgentWorkload struct {
	Kind    string `json:"kind"`
	Name    string `json:"name"`
	Image   string `json:"image"`
	Desired int    `json:"desired"`
	Ready   int    `json:"ready"`
	Updated int    `json:"updated"`
}

// AgentReport is what a controller signs and sends.
type AgentReport struct {
	Cluster   string          `json:"cluster"`
	Time      int64           `json:"time"`
	State     string          `json:"state"`
	Image     string          `json:"image"`
	Workloads []AgentWorkload `json:"workloads"`
	Message   string          `json:"message"`
	// Namespaces the agents see and the namespace policy revision they run.
	// Controllers before agent 0.16 send neither, and then what was stored
	// before stays.
	Namespaces        *[]ReportedNamespace `json:"namespaces,omitempty"`
	NamespaceRevision *int64               `json:"namespace_revision,omitempty"`
	// ProjectRevision is the namespace → project mapping the controller
	// published (agent 0.18.16); older controllers send none.
	ProjectRevision *int64 `json:"project_revision,omitempty"`
	// APM per namespace (agent 0.17): the revision applied, why the webhook
	// does not serve ("" when it does), the APM namespaces' workloads and the
	// last restart done. Older controllers send none, and what was stored stays.
	ApmRevision    *int64         `json:"apm_revision,omitempty"`
	ApmWebhook     *string        `json:"apm_webhook,omitempty"`
	Apm            *[]ApmReported `json:"apm,omitempty"`
	ApmRestartDone *int64         `json:"apm_restart_done,omitempty"`
	// The last restart the controller could not do (agent 0.18.2); it still
	// counts as done, so the queue moves on.
	ApmRestartFailed *ApmRestartFailure `json:"apm_restart_failed,omitempty"`
	// Component "databases" is the cluster component asking for its managed
	// databases (agent 0.18.1): only Databases is read, and the controller's
	// stored state is left alone. Empty for a controller.
	Component string `json:"component,omitempty"`
	// Databases is, per managed database, the last connection or setup result.
	Databases *[]DatabaseReport `json:"databases,omitempty"`
	// KEMKey is the ML-KEM-768 public key database passwords are sealed to as
	// well, in base64 (agent 0.22, component "databases"); see dbseal.go.
	KEMKey string `json:"kem_key,omitempty"`
	// SealPoint is the P-256 public point they are sealed to, in base64, from an
	// agent whose certificate has another kind of key (agent 0.23).
	SealPoint string `json:"seal_point,omitempty"`
	// Host is set by a host install's own request (component "host").
	Host *HostReport `json:"host,omitempty"`
}

// AgentControlAnswer tells a controller what to do.
type AgentControlAnswer struct {
	State string `json:"state"`
	Image string `json:"image,omitempty"`
	// ImageSignature is the release's signature on Image (release_sign.go);
	// controllers built without a release key ignore it.
	ImageSignature string `json:"image_signature,omitempty"`
	PollSeconds    int    `json:"poll_seconds"`
	// Namespaces is the cluster's namespace policy; older controllers ignore it.
	Namespaces *NamespacePolicy `json:"namespaces,omitempty"`
	// Apm is the cluster's APM choice; older controllers ignore it.
	Apm *ApmAnswer `json:"apm,omitempty"`
	// Projects maps namespaces to projects; older controllers ignore it, and
	// it is left out when it cannot be read whole.
	Projects *ProjectMap `json:"projects,omitempty"`
	// Databases is the cluster's managed databases, passwords sealed to its
	// key; older controllers ignore it.
	Databases *DatabasesAnswer `json:"databases,omitempty"`
	// Update names a host package to move to (component "host").
	Update *HostUpdate `json:"update,omitempty"`
	// HostApm is the group's APM choice per target (component "host");
	// agents before 0.19.11 ignore it.
	HostApm []HostApmOrder `json:"apm_targets,omitempty"`
}

// AgentCluster is a cluster as administrators see it.
type AgentCluster struct {
	Cluster string `json:"cluster"`
	// Platform is "kubernetes", or "hosts" for a group of VMs and Windows hosts.
	Platform string      `json:"platform"`
	Hosts    []AgentHost `json:"hosts"`
	// HostApm is a host group's APM choice per target.
	HostApm       map[string]HostApmChoice `json:"host_apm,omitempty"`
	DesiredState  string                   `json:"desired_state"`
	AutoUpdate    bool                     `json:"auto_update"`
	UpdateTo      string                   `json:"update_to"`
	ChangedBy     string                   `json:"changed_by"`
	ChangedAt     *time.Time               `json:"changed_at"`
	ReportedState string                   `json:"reported_state"`
	Version       string                   `json:"version"`
	Workloads     []AgentWorkload          `json:"workloads"`
	Message       string                   `json:"message"`
	LastSeenAt    *time.Time               `json:"last_seen_at"`
	// NamespacePolicy is what the administrator chose; AppliedNamespaceRevision
	// is the revision the cluster last reported running (nil: its controller
	// does not report one yet), SeenNamespaces what its agents last saw.
	NamespacePolicy          NamespacePolicy     `json:"namespace_policy"`
	AppliedNamespaceRevision *int64              `json:"applied_namespace_revision"`
	SeenNamespaces           []ReportedNamespace `json:"seen_namespaces"`
	// APM per namespace: the choice, the revision the controller last
	// applied, why its webhook does not serve, what it reports per workload,
	// and the pending and last done restart.
	ApmPolicy          ApmPolicy     `json:"apm_policy"`
	AppliedApmRevision *int64        `json:"applied_apm_revision"`
	ApmWebhook         *string       `json:"apm_webhook"`
	ApmWorkloads       []ApmReported `json:"apm_workloads"`
	ApmRestart         *ApmRestart   `json:"apm_restart"`
	ApmRestartDone     *int64        `json:"apm_restart_done"`
	// Restarts waiting for the one above to be done, in order.
	ApmRestartQueue []ApmRestart `json:"apm_restart_queue"`
	// Restarts the controller could not do, newest first, one per workload.
	ApmRestartFailures []ApmRestartFailure `json:"apm_restart_failures"`
	// AppliedProjectRevision is the namespace → project mapping the
	// controller last published (nil: it does not report one).
	AppliedProjectRevision *int64 `json:"applied_project_revision"`
}

// AgentRelease is an agent build clusters can update to.
type AgentRelease struct {
	Version string `json:"version"`
	Image   string `json:"image"`
}

// AgentReleases finds the newest agent build.
type AgentReleases interface {
	Latest(ctx context.Context) (AgentRelease, error)
}

var agentVersionPattern = regexp.MustCompile(`^v(\d+)\.(\d+)\.(\d+)(?:-shadow\.(\d+))?$`)

// IsAgentRelease reports whether a version is a release (vX.Y.Z), not a
// test build.
func IsAgentRelease(version string) bool {
	m := agentVersionPattern.FindStringSubmatch(version)
	return m != nil && m[4] == ""
}

// ImageVersion is the tag of an image reference, without a digest.
func ImageVersion(image string) string {
	image, _, _ = strings.Cut(image, "@")
	slash := strings.LastIndex(image, "/")
	if colon := strings.LastIndex(image, ":"); colon > slash {
		return image[colon+1:]
	}
	return ""
}

// imageRepository is an image reference without its tag and digest.
func imageRepository(image string) string {
	image, _, _ = strings.Cut(image, "@")
	slash := strings.LastIndex(image, "/")
	if colon := strings.LastIndex(image, ":"); colon > slash {
		return image[:colon]
	}
	return image
}

// agentVersionKey orders agent versions; a release sorts after its shadow builds.
func agentVersionKey(version string) ([4]int, bool) {
	m := agentVersionPattern.FindStringSubmatch(version)
	if m == nil {
		return [4]int{}, false
	}
	var key [4]int
	for i := 0; i < 3; i++ {
		key[i], _ = strconv.Atoi(m[i+1])
	}
	key[3] = 1 << 30
	if m[4] != "" {
		key[3], _ = strconv.Atoi(m[4])
	}
	return key, true
}

// NewerVersion reports whether a is a later agent version than b. Versions
// that do not parse are never newer, so nothing updates to or from a guess.
func NewerVersion(a, b string) bool {
	ka, okA := agentVersionKey(a)
	kb, okB := agentVersionKey(b)
	if !okA || !okB {
		return false
	}
	for i := range ka {
		if ka[i] != kb[i] {
			return ka[i] > kb[i]
		}
	}
	return false
}

// Control answers a cluster's controller. The report must be signed by the key
// of a current agent certificate for the cluster it names.
func (e *Enrollment) Control(ctx context.Context, certPEM, payload, signature string) (AgentControlAnswer, error) {
	ca, err := e.ca()
	if err != nil {
		return AgentControlAnswer{}, err
	}
	leaf, cluster, err := ca.verifyAgent(certPEM)
	if err != nil {
		return AgentControlAnswer{}, err
	}
	sig, err := base64.StdEncoding.DecodeString(signature)
	if err != nil {
		return AgentControlAnswer{}, ErrEnrollRefused
	}
	if !signedBy(leaf.PublicKey, []byte(payload), sig) {
		return AgentControlAnswer{}, ErrEnrollRefused
	}
	var report AgentReport
	if err := json.Unmarshal([]byte(payload), &report); err != nil || report.Cluster != cluster {
		return AgentControlAnswer{}, ErrEnrollRefused
	}
	if skew := ca.now().Sub(time.Unix(report.Time, 0)); skew > agentControlSkew || skew < -agentControlSkew {
		return AgentControlAnswer{}, ErrEnrollRefused
	}
	if report.Component == DatabasesComponent {
		return e.databasesAnswer(ctx, leaf, cluster, certPEM, report)
	}
	if report.Component == HostComponent {
		return e.hostAnswer(ctx, certSerial(leaf), cluster, report)
	}
	state, err := e.store.agentCheckIn(ctx, cluster, report)
	if err != nil {
		return AgentControlAnswer{}, err
	}
	answer := AgentControlAnswer{State: state.DesiredState, PollSeconds: AgentControlPoll}
	policy := state.NamespacePolicy
	answer.Namespaces = &policy
	answer.Apm = e.apmAnswer(ctx, state)
	answer.Projects = e.projectsAnswer(ctx, cluster)
	// A certificate of a removed install stays removed, even after the cluster
	// was installed again with a new one.
	revoked, err := e.store.serialRevoked(ctx, certSerial(leaf))
	if err != nil {
		return AgentControlAnswer{}, err
	}
	if revoked {
		answer.State = AgentRemoved
	}
	if answer.State == AgentRun {
		answer.Image = e.updateImage(ctx, state, report.Image)
		if signer, ok := e.releases.(ReleaseSignatures); ok && answer.Image != "" {
			// Without one the controller says why it does not update.
			answer.ImageSignature, _ = signer.ImageSignature(ctx, answer.Image)
		}
	}
	return answer, nil
}

// updateImage is the image a running cluster should move to, or "": the newest
// of its pinned update and, when it updates by itself, the newest release, if
// that is newer than what runs and in the same repository.
func (e *Enrollment) updateImage(ctx context.Context, state AgentCluster, running string) string {
	target := state.UpdateTo
	if state.AutoUpdate && e.releases != nil {
		if release, err := e.releases.Latest(ctx); err == nil && (target == "" || NewerVersion(release.Version, ImageVersion(target))) {
			target = release.Image
		}
	}
	if target == "" || running == "" || imageRepository(target) != imageRepository(running) {
		return ""
	}
	if !NewerVersion(ImageVersion(target), ImageVersion(running)) {
		return ""
	}
	return target
}

// agentCheckIn stores a report and returns what the cluster should do.
func (a *SQLAdapter) agentCheckIn(ctx context.Context, cluster string, report AgentReport) (AgentCluster, error) {
	a.ensureSchema(ctx)
	if report.Workloads == nil {
		report.Workloads = []AgentWorkload{}
	}
	workloads, err := json.Marshal(report.Workloads)
	if err != nil {
		return AgentCluster{}, err
	}
	// NULL keeps what was stored: a controller that does not report namespaces
	// must not wipe the list a newer one sent.
	var namespaces sql.NullString
	if report.Namespaces != nil {
		encoded, err := json.Marshal(cleanReportedNamespaces(*report.Namespaces))
		if err != nil {
			return AgentCluster{}, err
		}
		namespaces = sql.NullString{String: string(encoded), Valid: true}
	}
	var applied sql.NullInt64
	if report.NamespaceRevision != nil {
		applied = sql.NullInt64{Int64: *report.NamespaceRevision, Valid: true}
	}
	var projectsApplied sql.NullInt64
	if report.ProjectRevision != nil {
		projectsApplied = sql.NullInt64{Int64: *report.ProjectRevision, Valid: true}
	}
	var apmApplied, apmDone sql.NullInt64
	if report.ApmRevision != nil {
		apmApplied = sql.NullInt64{Int64: *report.ApmRevision, Valid: true}
	}
	if report.ApmRestartDone != nil {
		apmDone = sql.NullInt64{Int64: *report.ApmRestartDone, Valid: true}
	}
	var apmWebhook sql.NullString
	if report.ApmWebhook != nil {
		apmWebhook = sql.NullString{String: clip(*report.ApmWebhook, 512), Valid: true}
	}
	var apmReported sql.NullString
	if report.Apm != nil {
		encoded, err := json.Marshal(cleanApmReported(*report.Apm))
		if err != nil {
			return AgentCluster{}, err
		}
		apmReported = sql.NullString{String: string(encoded), Valid: true}
	}
	state := AgentCluster{Cluster: cluster}
	var list, apmList, apmOverrides string
	var restart, queue, failures sql.NullString
	var done sql.NullInt64
	err = a.db.QueryRowContext(ctx, `
		INSERT INTO observability.observability_agent_clusters
			(cluster, reported_state, reported_image, reported_workloads, reported_message, last_seen_at,
			 reported_namespaces, applied_namespace_revision, applied_apm_revision, apm_webhook, reported_apm, apm_restart_done,
			 applied_project_revision)
		VALUES ($1, $2, $3, $4::jsonb, $5, NOW(), COALESCE($6::jsonb, '[]'::jsonb), $7, $8, $9, COALESCE($10::jsonb, '[]'::jsonb), $11, $12)
		ON CONFLICT (cluster) DO UPDATE SET reported_state = EXCLUDED.reported_state, reported_image = EXCLUDED.reported_image,
			reported_workloads = EXCLUDED.reported_workloads, reported_message = EXCLUDED.reported_message, last_seen_at = NOW(),
			reported_namespaces = COALESCE($6::jsonb, observability.observability_agent_clusters.reported_namespaces),
			applied_namespace_revision = COALESCE($7, observability.observability_agent_clusters.applied_namespace_revision),
			applied_apm_revision = COALESCE($8, observability.observability_agent_clusters.applied_apm_revision),
			apm_webhook = COALESCE($9, observability.observability_agent_clusters.apm_webhook),
			reported_apm = COALESCE($10::jsonb, observability.observability_agent_clusters.reported_apm),
			apm_restart_done = GREATEST($11, observability.observability_agent_clusters.apm_restart_done),
			applied_project_revision = COALESCE($12, observability.observability_agent_clusters.applied_project_revision)
		RETURNING desired_state, auto_update, update_to, namespace_mode, namespace_list::text, namespace_revision,
			apm_namespaces::text, apm_overrides::text, apm_revision, apm_restart::text, apm_restart_done, apm_restart_queue::text, apm_restart_failures::text`,
		cluster, clip(report.State, 16), clip(report.Image, 512), string(workloads), clip(report.Message, 1024), namespaces, applied,
		apmApplied, apmWebhook, apmReported, apmDone, projectsApplied).
		Scan(&state.DesiredState, &state.AutoUpdate, &state.UpdateTo, &state.NamespacePolicy.Mode, &list, &state.NamespacePolicy.Revision,
			&apmList, &apmOverrides, &state.ApmPolicy.Revision, &restart, &done, &queue, &failures)
	if err != nil {
		return AgentCluster{}, err
	}
	state.NamespacePolicy.Namespaces = decodeNames(list)
	state.ApmPolicy.Namespaces = decodeNames(apmList)
	state.ApmPolicy.Overrides = decodeOverrides(apmOverrides)
	state.ApmRestart = decodeRestart(restart)
	if done.Valid {
		state.ApmRestartDone = &done.Int64
	}
	state.ApmRestartQueue = decodeRestartQueue(queue)
	state.ApmRestartFailures = decodeRestartFailures(failures)
	// A restart the controller could not do is kept for the page, by workload,
	// while the slot still names it (before the queue moves on below).
	if f := report.ApmRestartFailed; f != nil && state.ApmRestart != nil && f.ID == state.ApmRestart.ID && !hasFailure(state.ApmRestartFailures, f.ID) {
		kept, err := a.recordApmRestartFailure(ctx, cluster, *state.ApmRestart, f.Message)
		if err != nil {
			return AgentCluster{}, err
		}
		state.ApmRestartFailures = kept
	}
	// The controller just said which restart it did: hand it the next queued one in this answer.
	if _, _, moves := NextApmRestart(state.ApmRestart, state.ApmRestartDone, state.ApmRestartQueue); moves {
		next, rest, err := a.advanceApmRestart(ctx, cluster)
		if err != nil {
			return AgentCluster{}, err
		}
		state.ApmRestart, state.ApmRestartQueue = next, rest
	}
	return state, nil
}

func decodeRestartFailures(encoded sql.NullString) []ApmRestartFailure {
	out := []ApmRestartFailure{}
	if encoded.Valid && encoded.String != "" {
		_ = json.Unmarshal([]byte(encoded.String), &out)
	}
	if out == nil {
		out = []ApmRestartFailure{}
	}
	return out
}

func hasFailure(list []ApmRestartFailure, id int64) bool {
	for _, f := range list {
		if f.ID == id {
			return true
		}
	}
	return false
}

func decodeRestartQueue(encoded sql.NullString) []ApmRestart {
	queue := []ApmRestart{}
	if encoded.Valid && encoded.String != "" {
		_ = json.Unmarshal([]byte(encoded.String), &queue)
	}
	if queue == nil {
		queue = []ApmRestart{}
	}
	return queue
}

func decodeRestart(encoded sql.NullString) *ApmRestart {
	if !encoded.Valid || encoded.String == "" || encoded.String == "null" {
		return nil
	}
	var r ApmRestart
	if err := json.Unmarshal([]byte(encoded.String), &r); err != nil || r.ID == 0 {
		return nil
	}
	return &r
}

func decodeNames(encoded string) []string {
	var names []string
	if err := json.Unmarshal([]byte(encoded), &names); err != nil || names == nil {
		return []string{}
	}
	return names
}

func clip(text string, limit int) string {
	if len(text) <= limit {
		return text
	}
	return text[:limit]
}

func (a *SQLAdapter) serialRevoked(ctx context.Context, serial string) (bool, error) {
	a.ensureSchema(ctx)
	var revoked bool
	err := a.db.QueryRowContext(ctx, `
		SELECT EXISTS (SELECT 1 FROM observability.observability_agent_certs WHERE serial = $1 AND revoked_at IS NOT NULL)`, serial).Scan(&revoked)
	return revoked, err
}

// RevokedAgentSerials are the unexpired certificates of removed clusters, which
// the edge refuses.
func (a *SQLAdapter) RevokedAgentSerials(ctx context.Context) ([]string, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `
		SELECT serial FROM observability.observability_agent_certs
		WHERE revoked_at IS NOT NULL AND not_after > NOW() ORDER BY serial`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	serials := []string{}
	for rows.Next() {
		var serial string
		if err := rows.Scan(&serial); err != nil {
			return nil, err
		}
		serials = append(serials, serial)
	}
	return serials, rows.Err()
}

// AgentClusters lists every cluster that reported or was enrolled.
func (a *SQLAdapter) AgentClusters(ctx context.Context) ([]AgentCluster, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `
		SELECT cluster, desired_state, auto_update, update_to, changed_by, changed_at, reported_state, reported_image,
			reported_workloads::text, reported_message, last_seen_at,
			namespace_mode, namespace_list::text, namespace_revision, applied_namespace_revision, reported_namespaces::text,
			apm_namespaces::text, apm_overrides::text, apm_revision, applied_apm_revision, apm_webhook, reported_apm::text,
			apm_restart::text, apm_restart_done, apm_restart_queue::text, apm_restart_failures::text, applied_project_revision, platform
		FROM observability.observability_agent_clusters
		UNION ALL
		SELECT DISTINCT t.cluster, 'run', TRUE, '', '', NULL::timestamptz, '', '', '[]', '', NULL::timestamptz,
			'all', '[]', 0::bigint, NULL::bigint, '[]',
			'[]', '{}', 0::bigint, NULL::bigint, NULL::text, '[]', NULL::text, NULL::bigint, '[]', '[]', NULL::bigint,
			CASE WHEN t.kind = 'hosts' THEN 'hosts' ELSE 'kubernetes' END
		FROM observability.observability_enroll_tokens t
		WHERE t.used_at IS NOT NULL AND NOT EXISTS (
			SELECT 1 FROM observability.observability_agent_clusters c WHERE c.cluster = t.cluster)
		ORDER BY 1`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	clusters := []AgentCluster{}
	for rows.Next() {
		var c AgentCluster
		var image, workloads, list, seen string
		var changedAt, lastSeen sql.NullTime
		var applied, apmApplied, apmDone, projectsApplied sql.NullInt64
		var apmList, apmOverrides, apmReported string
		var apmWebhook, apmRestart, apmQueue, apmFailures sql.NullString
		if err := rows.Scan(&c.Cluster, &c.DesiredState, &c.AutoUpdate, &c.UpdateTo, &c.ChangedBy, &changedAt, &c.ReportedState,
			&image, &workloads, &c.Message, &lastSeen,
			&c.NamespacePolicy.Mode, &list, &c.NamespacePolicy.Revision, &applied, &seen,
			&apmList, &apmOverrides, &c.ApmPolicy.Revision, &apmApplied, &apmWebhook, &apmReported, &apmRestart, &apmDone, &apmQueue, &apmFailures, &projectsApplied,
			&c.Platform); err != nil {
			return nil, err
		}
		if projectsApplied.Valid {
			c.AppliedProjectRevision = &projectsApplied.Int64
		}
		c.ApmPolicy.Namespaces = decodeNames(apmList)
		c.ApmPolicy.Overrides = decodeOverrides(apmOverrides)
		if apmApplied.Valid {
			c.AppliedApmRevision = &apmApplied.Int64
		}
		if apmWebhook.Valid {
			c.ApmWebhook = &apmWebhook.String
		}
		if err := json.Unmarshal([]byte(apmReported), &c.ApmWorkloads); err != nil || c.ApmWorkloads == nil {
			c.ApmWorkloads = []ApmReported{}
		}
		c.ApmRestart = decodeRestart(apmRestart)
		if apmDone.Valid {
			c.ApmRestartDone = &apmDone.Int64
		}
		c.ApmRestartQueue = decodeRestartQueue(apmQueue)
		c.ApmRestartFailures = decodeRestartFailures(apmFailures)
		c.NamespacePolicy.Namespaces = decodeNames(list)
		if applied.Valid {
			c.AppliedNamespaceRevision = &applied.Int64
		}
		if err := json.Unmarshal([]byte(seen), &c.SeenNamespaces); err != nil || c.SeenNamespaces == nil {
			c.SeenNamespaces = []ReportedNamespace{}
		}
		c.Version = ImageVersion(image)
		if changedAt.Valid {
			c.ChangedAt = &changedAt.Time
		}
		if lastSeen.Valid {
			c.LastSeenAt = &lastSeen.Time
		}
		if err := json.Unmarshal([]byte(workloads), &c.Workloads); err != nil || c.Workloads == nil {
			c.Workloads = []AgentWorkload{}
		}
		c.UpdateTo = ImageVersion(c.UpdateTo)
		clusters = append(clusters, c)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	hosts, err := a.AgentHosts(ctx)
	if err != nil {
		return nil, err
	}
	choices, err := a.hostApmChoices(ctx)
	if err != nil {
		return nil, err
	}
	for i := range clusters {
		clusters[i].HostApm = choices[clusters[i].Cluster]
		clusters[i].Hosts = hosts[clusters[i].Cluster]
		if clusters[i].Hosts == nil {
			clusters[i].Hosts = []AgentHost{}
		}
	}
	return clusters, nil
}

// SetAgentCluster applies an administrator's action. update needs release.
func (a *SQLAdapter) SetAgentCluster(ctx context.Context, cluster, action, by string, release *AgentRelease) error {
	if !enrollClusterPattern.MatchString(cluster) {
		return ErrInvalidEnrollCluster
	}
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	var current string
	err = tx.QueryRowContext(ctx, `
		INSERT INTO observability.observability_agent_clusters (cluster) VALUES ($1)
		ON CONFLICT (cluster) DO UPDATE SET cluster = EXCLUDED.cluster
		RETURNING desired_state`, cluster).Scan(&current)
	if err != nil {
		return err
	}
	if current == AgentRemoved && action != AgentActionRemove {
		return ErrInvalidAgentAction
	}
	details := map[string]any{}
	switch action {
	case AgentActionPause, AgentActionResume:
		state := map[string]string{AgentActionPause: AgentPaused, AgentActionResume: AgentRun}[action]
		_, err = tx.ExecContext(ctx, `UPDATE observability.observability_agent_clusters
			SET desired_state = $2, changed_by = $3, changed_at = NOW() WHERE cluster = $1`, cluster, state, by)
	case AgentActionAutoUpdate, AgentActionManualOnly:
		_, err = tx.ExecContext(ctx, `UPDATE observability.observability_agent_clusters
			SET auto_update = $2, changed_by = $3, changed_at = NOW() WHERE cluster = $1`, cluster, action == AgentActionAutoUpdate, by)
	case AgentActionUpdate:
		if release == nil || release.Image == "" {
			return ErrNoAgentRelease
		}
		details["image"] = release.Image
		_, err = tx.ExecContext(ctx, `UPDATE observability.observability_agent_clusters
			SET update_to = $2, changed_by = $3, changed_at = NOW() WHERE cluster = $1`, cluster, release.Image, by)
	case AgentActionRemove:
		if current == AgentRemoved {
			return nil
		}
		return finish(tx, removeAgentCluster(ctx, tx, cluster, by))
	default:
		return ErrInvalidAgentAction
	}
	if err != nil {
		return err
	}
	if err := agentAudit(ctx, tx, cluster, action, by, details); err != nil {
		return err
	}
	return tx.Commit()
}

func finish(tx *sql.Tx, err error) error {
	if err != nil {
		return err
	}
	return tx.Commit()
}

// removeAgentCluster tells the cluster's agents to uninstall themselves,
// revokes its certificates (the edge refuses them) and its tokens (nothing
// renews). Installing it again needs a new token.
func removeAgentCluster(ctx context.Context, tx *sql.Tx, cluster, by string) error {
	if _, err := tx.ExecContext(ctx, `
		INSERT INTO observability.observability_agent_clusters (cluster, desired_state, changed_by, changed_at) VALUES ($1, 'removed', $2, NOW())
		ON CONFLICT (cluster) DO UPDATE SET desired_state = 'removed', update_to = '', changed_by = $2, changed_at = NOW()`, cluster, by); err != nil {
		return err
	}
	certs, err := tx.ExecContext(ctx, `UPDATE observability.observability_agent_certs SET revoked_at = NOW()
		WHERE cluster = $1 AND revoked_at IS NULL`, cluster)
	if err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `UPDATE observability.observability_enroll_tokens SET revoked_at = NOW()
		WHERE cluster = $1 AND revoked_at IS NULL`, cluster); err != nil {
		return err
	}
	revoked, _ := certs.RowsAffected()
	return agentAudit(ctx, tx, cluster, AgentActionRemove, by, map[string]any{"certificates_revoked": revoked})
}

func agentAudit(ctx context.Context, tx *sql.Tx, cluster, action, actor string, details map[string]any) error {
	encoded, err := json.Marshal(details)
	if err != nil {
		return err
	}
	_, err = tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('artemis-sensor', $1, $2, $3, $4)`, cluster, action, actor, string(encoded))
	return err
}

// RevokedAgentSerials is SQLAdapter.RevokedAgentSerials.
func (e *Enrollment) RevokedAgentSerials(ctx context.Context) ([]string, error) {
	return e.store.RevokedAgentSerials(ctx)
}
