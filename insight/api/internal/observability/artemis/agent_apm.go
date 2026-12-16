package artemis

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Phase 17.0a/17.0b: APM per namespace. An administrator turns APM on for
// namespaces of a cluster on Manage Observability › Clusters › APM. The
// cluster's controller, through its admission webhook, then gives each new pod
// of those namespaces OpenTelemetry's zero-code instrumentation for its
// workload's language, points a Datadog tracer it already has at the agent, or
// leaves a pod with its own OpenTelemetry SDK alone. The contract is
// artemis-sensor docs/apm.md.

// Languages the zero-code instrumentation exists for, and "off".
const (
	ApmJava   = "java"
	ApmNode   = "nodejs"
	ApmPython = "python"
	ApmDotnet = "dotnet"
	ApmOff    = "off"

	ApmSourceDetected = "detected"
	ApmSourceOverride = "override"

	maxApmNamespaces = 200
	maxApmOverrides  = 2000
	maxApmReported   = 3000
	// maxApmRestartQueue bounds the restarts waiting their turn in a cluster.
	maxApmRestartQueue = 500
)

// ApmLanguages are the languages an override may name.
var ApmLanguages = []string{ApmJava, ApmNode, ApmPython, ApmDotnet}

var (
	// ErrInvalidApmPolicy is a policy with an unknown language, a bad name or
	// too many entries.
	ErrInvalidApmPolicy = errors.New("artemis: invalid APM policy")
	// ErrInvalidApmRestart is a restart of a workload that is not in an APM
	// namespace or not of a kind that restarts.
	ErrInvalidApmRestart = errors.New("artemis: invalid APM restart")

	dnsLabel     = regexp.MustCompile(`^[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?$`)
	workloadName = regexp.MustCompile(`^[a-z0-9]([-a-z0-9.]{0,251}[a-z0-9])?$`)
	apmKinds     = map[string]bool{"Deployment": true, "StatefulSet": true, "DaemonSet": true}
)

// ApmPolicy is what an administrator chose for a cluster. Overrides are keyed
// "namespace/Kind/name" and hold a language or "off".
type ApmPolicy struct {
	Revision   int64             `json:"revision"`
	Namespaces []string          `json:"namespaces"`
	Overrides  map[string]string `json:"overrides"`
}

// ApmWorkload is one workload the controller should instrument.
type ApmWorkload struct {
	Namespace string `json:"namespace"`
	Kind      string `json:"kind"`
	Name      string `json:"name"`
	Language  string `json:"language"`
	// Source is "detected" (the controller still leaves images from public
	// registries alone) or "override" (an administrator named it).
	Source string `json:"source"`
}

// ApmRestart asks the controller to restart one workload, once per ID.
type ApmRestart struct {
	ID        int64  `json:"id"`
	Namespace string `json:"namespace"`
	Kind      string `json:"kind"`
	Name      string `json:"name"`
}

// ApmRestartFailure is a restart the controller could not do: the request's
// ID and why. In the cluster row it also names the workload and when.
type ApmRestartFailure struct {
	ID        int64      `json:"id"`
	Message   string     `json:"message"`
	Namespace string     `json:"namespace,omitempty"`
	Kind      string     `json:"kind,omitempty"`
	Name      string     `json:"name,omitempty"`
	At        *time.Time `json:"at,omitempty"`
}

const maxApmRestartFailures = 50

// recordApmRestartFailure keeps why the restart in the slot failed, replacing
// an older failure of the same workload.
func (a *SQLAdapter) recordApmRestartFailure(ctx context.Context, cluster string, r ApmRestart, message string) ([]ApmRestartFailure, error) {
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, err
	}
	defer tx.Rollback()
	var encoded sql.NullString
	if err := tx.QueryRowContext(ctx, `SELECT apm_restart_failures::text FROM observability.observability_agent_clusters
		WHERE cluster = $1 FOR UPDATE`, cluster).Scan(&encoded); err != nil {
		return nil, err
	}
	now := time.Now().UTC()
	kept := []ApmRestartFailure{{ID: r.ID, Message: clip(message, 300), Namespace: r.Namespace, Kind: r.Kind, Name: r.Name, At: &now}}
	for _, f := range decodeRestartFailures(encoded) {
		if f.ID == r.ID {
			return decodeRestartFailures(encoded), nil
		}
		if (ApmRestart{Namespace: f.Namespace, Kind: f.Kind, Name: f.Name}).key() != r.key() && len(kept) < maxApmRestartFailures {
			kept = append(kept, f)
		}
	}
	raw, _ := json.Marshal(kept)
	if _, err := tx.ExecContext(ctx, `UPDATE observability.observability_agent_clusters SET apm_restart_failures = $2::jsonb WHERE cluster = $1`, cluster, string(raw)); err != nil {
		return nil, err
	}
	return kept, tx.Commit()
}

// ApmAnswer is the apm part of the controller's answer. Workloads is nil when
// the languages could not be read: the controller then keeps the list it has.
type ApmAnswer struct {
	Revision   int64          `json:"revision"`
	Namespaces []string       `json:"namespaces"`
	Workloads  *[]ApmWorkload `json:"workloads,omitempty"`
	Restart    *ApmRestart    `json:"restart,omitempty"`
}

// ApmReported is one workload of an APM namespace as the controller sees it.
type ApmReported struct {
	Namespace string `json:"namespace"`
	Kind      string `json:"kind"`
	Name      string `json:"name"`
	Pods      int    `json:"pods"`
	// Tracer is "otel", "datadog" or "none", read from the pod template.
	Tracer string `json:"tracer"`
	// Action is what the webhook does for the workload's next pod.
	Action string `json:"action"`
	// Current is how many running pods already carry that action.
	Current int `json:"current"`
}

// DetectedRuntime is a container's language runtime the node agents saw.
type DetectedRuntime struct {
	Namespace string `json:"namespace"`
	Kind      string `json:"kind"`
	Name      string `json:"name"`
	Container string `json:"container"`
	Runtime   string `json:"runtime"`
}

// ApmRuntimes reads the detected runtimes of a cluster's workloads.
type ApmRuntimes interface {
	WorkloadRuntimes(ctx context.Context, cluster string) ([]DetectedRuntime, error)
}

// ApmKey is an override's key.
func ApmKey(namespace, kind, name string) string {
	return namespace + "/" + kind + "/" + name
}

func validLanguage(language string) bool {
	for _, l := range ApmLanguages {
		if l == language {
			return true
		}
	}
	return false
}

// NormalizeApmPolicy checks namespaces and overrides and returns them sorted
// and de-duplicated. An override of a namespace that is not on is kept, so
// turning the namespace off and on again does not lose it.
func NormalizeApmPolicy(namespaces []string, overrides map[string]string) ([]string, map[string]string, error) {
	seen := map[string]bool{}
	clean := []string{}
	for _, ns := range namespaces {
		ns = strings.TrimSpace(ns)
		if ns == "" || seen[ns] {
			continue
		}
		if !dnsLabel.MatchString(ns) {
			return nil, nil, ErrInvalidApmPolicy
		}
		seen[ns] = true
		clean = append(clean, ns)
	}
	if len(clean) > maxApmNamespaces || len(overrides) > maxApmOverrides {
		return nil, nil, ErrInvalidApmPolicy
	}
	sort.Strings(clean)
	out := map[string]string{}
	for key, value := range overrides {
		parts := strings.Split(key, "/")
		if len(parts) != 3 || !dnsLabel.MatchString(parts[0]) || !apmKinds[parts[1]] || !workloadName.MatchString(parts[2]) {
			return nil, nil, ErrInvalidApmPolicy
		}
		value = strings.TrimSpace(value)
		if value == "" || value == "auto" {
			continue
		}
		if value != ApmOff && !validLanguage(value) {
			return nil, nil, ErrInvalidApmPolicy
		}
		out[key] = value
	}
	return clean, out, nil
}

// languageOfRuntime maps the agent's runtime name to an instrumentation.
func languageOfRuntime(runtime string) string {
	if validLanguage(runtime) {
		return runtime
	}
	return ""
}

// ApmWorkloads is the list the controller instruments: every workload of an
// APM namespace with an override naming a language, or with a detected
// runtime and no override. A workload with several languages takes the first
// in ApmLanguages' order, as the agent picks per container.
func ApmWorkloads(policy ApmPolicy, detected []DetectedRuntime) []ApmWorkload {
	on := map[string]bool{}
	for _, ns := range policy.Namespaces {
		on[ns] = true
	}
	languages := map[string]map[string]bool{}
	type ref struct{ ns, kind, name string }
	refs := map[string]ref{}
	for _, d := range detected {
		if !on[d.Namespace] || !apmKinds[d.Kind] {
			continue
		}
		language := languageOfRuntime(d.Runtime)
		if language == "" {
			continue
		}
		key := ApmKey(d.Namespace, d.Kind, d.Name)
		if languages[key] == nil {
			languages[key] = map[string]bool{}
		}
		languages[key][language] = true
		refs[key] = ref{d.Namespace, d.Kind, d.Name}
	}
	out := []ApmWorkload{}
	for key, value := range policy.Overrides {
		parts := strings.SplitN(key, "/", 3)
		if len(parts) != 3 || !on[parts[0]] || value == ApmOff || !validLanguage(value) {
			continue
		}
		out = append(out, ApmWorkload{Namespace: parts[0], Kind: parts[1], Name: parts[2], Language: value, Source: ApmSourceOverride})
	}
	for key, set := range languages {
		if _, overridden := policy.Overrides[key]; overridden {
			continue
		}
		for _, language := range ApmLanguages {
			if set[language] {
				r := refs[key]
				out = append(out, ApmWorkload{Namespace: r.ns, Kind: r.kind, Name: r.name, Language: language, Source: ApmSourceDetected})
				break
			}
		}
	}
	sort.Slice(out, func(i, j int) bool {
		return ApmKey(out[i].Namespace, out[i].Kind, out[i].Name) < ApmKey(out[j].Namespace, out[j].Kind, out[j].Name)
	})
	return out
}

// WorkloadRuntimes is ApmRuntimes over the metrics: artemis_container_runtime
// (agent 0.17) joined with each pod's owner, over the last 30 minutes so a
// workload between restarts keeps its language.
func (s *Service) WorkloadRuntimes(ctx context.Context, cluster string) ([]DetectedRuntime, error) {
	key := "apm-runtimes|" + cluster
	if value, ok := s.cached(key); ok {
		return value.([]DetectedRuntime), nil
	}
	at := s.now()
	c := quote(cluster)
	runtimes, err := s.q.Query(ctx, fmt.Sprintf(`max by (namespace, pod, container, runtime) (last_over_time(artemis_container_runtime{cluster=%s}[30m]))`, c), at)
	if err != nil {
		return nil, err
	}
	owners, err := s.q.Query(ctx, fmt.Sprintf(`max by (namespace, pod, owner_kind, owner_name) (last_over_time(artemis_pod_owner{cluster=%s}[30m]))`, c), at)
	if err != nil {
		return nil, err
	}
	owner := map[string][2]string{}
	for _, o := range owners {
		if o.Labels["owner_kind"] == "" {
			continue
		}
		kind, name := workloadOf(o.Labels["owner_kind"], o.Labels["owner_name"])
		owner[o.Labels["namespace"]+"/"+o.Labels["pod"]] = [2]string{kind, name}
	}
	seen := map[string]bool{}
	out := []DetectedRuntime{}
	for _, r := range runtimes {
		w, ok := owner[r.Labels["namespace"]+"/"+r.Labels["pod"]]
		if !ok {
			continue
		}
		d := DetectedRuntime{Namespace: r.Labels["namespace"], Kind: w[0], Name: w[1], Container: r.Labels["container"], Runtime: r.Labels["runtime"]}
		k := d.Namespace + "/" + d.Kind + "/" + d.Name + "/" + d.Container + "/" + d.Runtime
		if !seen[k] {
			seen[k] = true
			out = append(out, d)
		}
	}
	sort.Slice(out, func(i, j int) bool {
		a, b := out[i], out[j]
		return a.Namespace+a.Kind+a.Name+a.Container+a.Runtime < b.Namespace+b.Kind+b.Name+b.Container+b.Runtime
	})
	s.remember(key, out)
	return out, nil
}

func decodeOverrides(encoded string) map[string]string {
	out := map[string]string{}
	if err := json.Unmarshal([]byte(encoded), &out); err != nil || out == nil {
		return map[string]string{}
	}
	return out
}

func cleanApmReported(list []ApmReported) []ApmReported {
	out := []ApmReported{}
	for _, r := range list {
		if !dnsLabel.MatchString(r.Namespace) || !apmKinds[r.Kind] || !workloadName.MatchString(r.Name) {
			continue
		}
		r.Tracer, r.Action = clip(r.Tracer, 16), clip(r.Action, 32)
		if r.Pods < 0 {
			r.Pods = 0
		}
		if r.Current < 0 || r.Current > r.Pods {
			r.Current = 0
		}
		out = append(out, r)
		if len(out) == maxApmReported {
			break
		}
	}
	return out
}

// SetAgentApm saves an administrator's APM choice for a cluster and raises its
// revision. Saving what the cluster already has changes nothing.
func (a *SQLAdapter) SetAgentApm(ctx context.Context, cluster string, namespaces []string, overrides map[string]string, by string) (ApmPolicy, error) {
	if !enrollClusterPattern.MatchString(cluster) {
		return ApmPolicy{}, ErrInvalidEnrollCluster
	}
	namespaces, overrides, err := NormalizeApmPolicy(namespaces, overrides)
	if err != nil {
		return ApmPolicy{}, err
	}
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return ApmPolicy{}, err
	}
	defer tx.Rollback()
	var state, currentList, currentOverrides string
	var revision int64
	if err := tx.QueryRowContext(ctx, `
		INSERT INTO observability.observability_agent_clusters (cluster) VALUES ($1)
		ON CONFLICT (cluster) DO UPDATE SET cluster = EXCLUDED.cluster
		RETURNING desired_state, apm_namespaces::text, apm_overrides::text, apm_revision`, cluster).
		Scan(&state, &currentList, &currentOverrides, &revision); err != nil {
		return ApmPolicy{}, err
	}
	if state == AgentRemoved {
		return ApmPolicy{}, ErrInvalidAgentAction
	}
	list, _ := json.Marshal(namespaces)
	over, _ := json.Marshal(overrides)
	before := decodeOverrides(currentOverrides)
	beforeList, _ := json.Marshal(decodeNames(currentList))
	beforeOver, _ := json.Marshal(before)
	if string(list) == string(beforeList) && string(over) == string(beforeOver) {
		return ApmPolicy{Revision: revision, Namespaces: namespaces, Overrides: overrides}, nil
	}
	if err := tx.QueryRowContext(ctx, `
		UPDATE observability.observability_agent_clusters
		SET apm_namespaces = $2::jsonb, apm_overrides = $3::jsonb, apm_revision = apm_revision + 1,
			changed_by = $4, changed_at = NOW()
		WHERE cluster = $1 RETURNING apm_revision`, cluster, string(list), string(over), by).Scan(&revision); err != nil {
		return ApmPolicy{}, err
	}
	if err := agentAudit(ctx, tx, cluster, "apm", by, map[string]any{
		"namespaces": namespaces, "overrides": overrides, "revision": revision,
		"previous_namespaces": decodeNames(currentList), "previous_overrides": before,
	}); err != nil {
		return ApmPolicy{}, err
	}
	if err := tx.Commit(); err != nil {
		return ApmPolicy{}, err
	}
	return ApmPolicy{Revision: revision, Namespaces: namespaces, Overrides: overrides}, nil
}

// RestartApmWorkloads queues restarts of workloads of APM namespaces, so their
// new pods are instrumented now. The controller restarts one per request ID
// and reports the last it did; the hub hands it the next queued one then, so
// "restart all" needs nothing new from the controller. A workload already
// pending or queued is not queued twice. Returns how many were queued.
func (a *SQLAdapter) RestartApmWorkloads(ctx context.Context, cluster string, targets []ApmRestart, by string) (int, error) {
	if !enrollClusterPattern.MatchString(cluster) {
		return 0, ErrInvalidEnrollCluster
	}
	if len(targets) == 0 || len(targets) > maxApmRestartQueue {
		return 0, ErrInvalidApmRestart
	}
	for _, t := range targets {
		if !dnsLabel.MatchString(t.Namespace) || (t.Kind != "Deployment" && t.Kind != "StatefulSet" && t.Kind != "DaemonSet") || !workloadName.MatchString(t.Name) {
			return 0, ErrInvalidApmRestart
		}
	}
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return 0, err
	}
	defer tx.Rollback()
	var list, state string
	var restart, queue sql.NullString
	var done sql.NullInt64
	err = tx.QueryRowContext(ctx, `SELECT desired_state, apm_namespaces::text, apm_restart::text, apm_restart_done, apm_restart_queue::text
		FROM observability.observability_agent_clusters WHERE cluster = $1 FOR UPDATE`, cluster).Scan(&state, &list, &restart, &done, &queue)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, ErrInvalidApmRestart
	}
	if err != nil {
		return 0, err
	}
	if state != AgentRun {
		return 0, ErrInvalidApmRestart
	}
	on := map[string]bool{}
	for _, ns := range decodeNames(list) {
		on[ns] = true
	}
	current, waiting := decodeRestart(restart), decodeRestartQueue(queue)
	var last *int64
	if done.Valid {
		last = &done.Int64
	}
	seen := map[string]bool{}
	for _, q := range waiting {
		seen[q.key()] = true
	}
	if restartPending(current, last) {
		seen[current.key()] = true
	}
	added := []ApmRestart{}
	for _, t := range targets {
		if !on[t.Namespace] {
			return 0, ErrInvalidApmRestart
		}
		item := ApmRestart{Namespace: t.Namespace, Kind: t.Kind, Name: t.Name}
		if seen[item.key()] {
			continue
		}
		seen[item.key()] = true
		added = append(added, item)
	}
	if len(added) == 0 {
		return 0, tx.Commit()
	}
	waiting = append(waiting, added...)
	if len(waiting) > maxApmRestartQueue {
		return 0, ErrInvalidApmRestart
	}
	next, rest, _ := NextApmRestart(current, last, waiting)
	if err := storeApmRestart(ctx, tx, cluster, next, rest); err != nil {
		return 0, err
	}
	// Asking again clears what failed before for those workloads.
	if _, err := tx.ExecContext(ctx, `UPDATE observability.observability_agent_clusters SET apm_restart_failures = COALESCE((
			SELECT jsonb_agg(f) FROM jsonb_array_elements(apm_restart_failures) f
			WHERE NOT ((f->>'namespace') || '/' || (f->>'kind') || '/' || (f->>'name') IN (SELECT jsonb_array_elements_text($2::jsonb)))), '[]'::jsonb)
		WHERE cluster = $1`, cluster, jsonText(addedKeys(added))); err != nil {
		return 0, err
	}
	names := make([]string, 0, len(added))
	for _, item := range added {
		names = append(names, item.key())
	}
	if err := agentAudit(ctx, tx, cluster, "apm-restart", by, map[string]any{"workloads": names}); err != nil {
		return 0, err
	}
	return len(added), tx.Commit()
}

func jsonText(v any) string {
	raw, _ := json.Marshal(v)
	return string(raw)
}

func addedKeys(list []ApmRestart) []string {
	out := make([]string, 0, len(list))
	for _, r := range list {
		out = append(out, r.key())
	}
	return out
}

func (r ApmRestart) key() string { return r.Namespace + "/" + r.Kind + "/" + r.Name }

// restartPending reports whether the controller has a restart it has not done.
func restartPending(current *ApmRestart, done *int64) bool {
	return current != nil && (done == nil || *done < current.ID)
}

// NextApmRestart moves the first queued restart into the controller's slot
// once the one there is done, with the next ID. It reports whether it moved one.
func NextApmRestart(current *ApmRestart, done *int64, queue []ApmRestart) (*ApmRestart, []ApmRestart, bool) {
	if restartPending(current, done) || len(queue) == 0 {
		return current, queue, false
	}
	var base int64
	if current != nil {
		base = current.ID
	}
	if done != nil && *done > base {
		base = *done
	}
	next := queue[0]
	next.ID = base + 1
	return &next, append([]ApmRestart{}, queue[1:]...), true
}

func storeApmRestart(ctx context.Context, tx *sql.Tx, cluster string, current *ApmRestart, queue []ApmRestart) error {
	var encoded any
	if current != nil {
		raw, _ := json.Marshal(current)
		encoded = string(raw)
	}
	if queue == nil {
		queue = []ApmRestart{}
	}
	rawQueue, _ := json.Marshal(queue)
	_, err := tx.ExecContext(ctx, `UPDATE observability.observability_agent_clusters SET apm_restart = $2::jsonb, apm_restart_queue = $3::jsonb
		WHERE cluster = $1`, cluster, encoded, string(rawQueue))
	return err
}

// advanceApmRestart hands the controller the next queued restart if the one
// it had is done, re-reading the row under a lock. It returns what is pending
// and queued afterwards.
func (a *SQLAdapter) advanceApmRestart(ctx context.Context, cluster string) (*ApmRestart, []ApmRestart, error) {
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, nil, err
	}
	defer tx.Rollback()
	var restart, queue sql.NullString
	var done sql.NullInt64
	if err := tx.QueryRowContext(ctx, `SELECT apm_restart::text, apm_restart_done, apm_restart_queue::text
		FROM observability.observability_agent_clusters WHERE cluster = $1 FOR UPDATE`, cluster).Scan(&restart, &done, &queue); err != nil {
		return nil, nil, err
	}
	var last *int64
	if done.Valid {
		last = &done.Int64
	}
	next, rest, moved := NextApmRestart(decodeRestart(restart), last, decodeRestartQueue(queue))
	if !moved {
		return next, rest, nil
	}
	if err := storeApmRestart(ctx, tx, cluster, next, rest); err != nil {
		return nil, nil, err
	}
	return next, rest, tx.Commit()
}

// apmAnswer is the apm part of the answer to a cluster's controller.
func (e *Enrollment) apmAnswer(ctx context.Context, state AgentCluster) *ApmAnswer {
	answer := &ApmAnswer{Revision: state.ApmPolicy.Revision, Namespaces: state.ApmPolicy.Namespaces}
	if state.ApmRestart != nil && (state.ApmRestartDone == nil || *state.ApmRestartDone < state.ApmRestart.ID) {
		answer.Restart = state.ApmRestart
	}
	if len(state.ApmPolicy.Namespaces) == 0 {
		empty := []ApmWorkload{}
		answer.Workloads = &empty
		return answer
	}
	var detected []DetectedRuntime
	if e.runtimes != nil {
		list, err := e.runtimes.WorkloadRuntimes(ctx, state.Cluster)
		if err != nil {
			// Without the languages the controller keeps the list it has.
			return answer
		}
		detected = list
	}
	workloads := ApmWorkloads(state.ApmPolicy, detected)
	answer.Workloads = &workloads
	return answer
}
