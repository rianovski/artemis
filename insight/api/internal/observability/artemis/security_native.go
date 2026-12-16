package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"sort"
	"strings"
	"time"
)

// Security from the Artemis Sensor itself (agent 0.14.0), in place of the
// Kubescape operator and Tetragon: the cluster agent's posture checks
// (artemis_posture_*, also counted as kubescape_controls_*), threat rules over
// the node agent's runtime events (artemis_threat_*) and the hub's matcher of
// image SBOMs against OSV and NVD (artemis_image_vulnerabilit*, also counted
// as kubescape_vulnerabilities_*). What a person decided about a finding or a
// signal — accepted risk, false positive, resolved — is kept per workspace.

// ScannerStatus says whether each source is reporting, so an empty table
// reads as "not scanned" rather than "nothing found".
type ScannerStatus struct {
	// PostureAt is the cluster agent's last posture scan; PostureComplete
	// is false when some objects could not be read (RBAC not granted yet).
	PostureAt       *time.Time `json:"posture_at"`
	PostureComplete bool       `json:"posture_complete"`
	// VulnDBAt is the oldest of the hub's vulnerability feeds; MatchedAt is
	// its last match of the stored SBOMs.
	VulnDBAt  *time.Time `json:"vulndb_at"`
	MatchedAt *time.Time `json:"matched_at"`
	// LastMatchAt is the matcher's last match in 30 days: past
	// matcherWindow MatchedAt is empty, and this says since when it stopped.
	LastMatchAt *time.Time `json:"last_match_at"`
	// Images is how many of the workspace's running images have a match.
	Images  int `json:"images"`
	Running int `json:"running_images"`
	// ThreatLearning and ThreatWatching count workloads by baseline state.
	ThreatLearning int  `json:"threat_learning"`
	ThreatWatching int  `json:"threat_watching"`
	Threat         bool `json:"threat"`
}

// ThreatSignal is one rule firing on one workload in the range.
type ThreatSignal struct {
	Key       string        `json:"key"`
	Namespace string        `json:"namespace"`
	Workload  string        `json:"workload"`
	Rule      string        `json:"rule"`
	Title     string        `json:"title"`
	Severity  string        `json:"severity"`
	Count     float64       `json:"count"`
	State     *FindingState `json:"state,omitempty"`
}

// FindingState is what a person decided about a finding or a signal.
type FindingState struct {
	Status    string     `json:"status"`
	Reason    string     `json:"reason"`
	ExpiresAt *time.Time `json:"expires_at,omitempty"`
	UpdatedBy string     `json:"updated_by"`
	UpdatedAt time.Time  `json:"updated_at"`
}

// FindingStatuses: "open" removes the stored state. Accepted risk needs a
// reason and expires; a false positive needs a reason.
var FindingStatuses = []string{"open", "accepted", "false_positive", "resolved"}

// ErrInvalidFindingState is an unknown status, a malformed key, or a missing reason.
var ErrInvalidFindingState = errors.New("artemis: invalid finding state")

// FindingKey names one finding: kind (control, vuln, signal), namespace,
// workload and the control, vulnerability or rule id.
func FindingKey(kind, namespace, workload, id string) string {
	return kind + "|" + namespace + "|" + workload + "|" + id
}

func validFindingKey(key string) bool {
	parts := strings.Split(key, "|")
	if len(parts) != 4 || len(key) > 600 {
		return false
	}
	if parts[0] != "control" && parts[0] != "vuln" && parts[0] != "signal" {
		return false
	}
	for _, p := range parts[2:] {
		if !ValidLabel(p) {
			return false
		}
	}
	return parts[1] == "" || ValidLabel(parts[1])
}

// active is false once an accepted risk has expired: it is open again.
func (s FindingState) active(now time.Time) bool {
	return s.ExpiresAt == nil || s.ExpiresAt.After(now)
}

// FailedControl is one posture check a workload fails.
type FailedControl struct {
	Key         string        `json:"key"`
	Control     string        `json:"control"`
	Title       string        `json:"title"`
	Severity    string        `json:"severity"`
	Remediation string        `json:"remediation"`
	State       *FindingState `json:"state,omitempty"`
}

// ImageVulnerability is one critical or high vulnerability in a workload's image.
type ImageVulnerability struct {
	Key       string        `json:"key"`
	Container string        `json:"container"`
	ID        string        `json:"id"`
	Package   string        `json:"package"`
	Version   string        `json:"version"`
	Fixed     string        `json:"fixed"`
	Severity  string        `json:"severity"`
	State     *FindingState `json:"state,omitempty"`
}

// SecurityWorkload is one workload's findings in detail.
type SecurityWorkload struct {
	Namespace       string               `json:"namespace"`
	Workload        string               `json:"workload"`
	Kind            string               `json:"kind"`
	Controls        []FailedControl      `json:"controls"`
	Vulnerabilities []ImageVulnerability `json:"vulnerabilities"`
	// Counts are every severity of the workload's images, detail or not.
	Counts SeverityCounts `json:"counts"`
}

// remediations: what to change for each posture control.
var remediations = map[string]string{
	"AE-001": "Remove securityContext.privileged; grant only the capabilities the container needs.",
	"AE-002": "Do not mount the container runtime socket; use the Kubernetes API with a scoped service account.",
	"AE-003": "Set runAsNonRoot: true and a non-zero runAsUser; build the image with a USER.",
	"AE-004": "Remove hostPID and hostIPC.",
	"AE-005": "Mount hostPath read-only, or use a PersistentVolume or emptyDir instead.",
	"AE-006": "Drop SYS_ADMIN, NET_ADMIN, SYS_PTRACE and similar capabilities from capabilities.add.",
	"AE-007": "Move the credential into a Secret and reference it with valueFrom.secretKeyRef.",
	"AE-008": "Set allowPrivilegeEscalation: false.",
	"AE-009": "Remove hostNetwork; expose the port through a Service.",
	"AE-010": "Set resources.limits.memory (and CPU where it matters).",
	"AE-011": "Pin the image to a version tag or a digest instead of latest or no tag.",
	"AE-012": "Prefer a ConfigMap, Secret or PersistentVolume to a hostPath mount.",
	"AE-013": "Set readOnlyRootFilesystem: true and mount emptyDir where the app writes.",
	"AE-014": "Add capabilities.drop: [ALL] and add back only what is needed.",
	"AE-015": "Set seccompProfile.type: RuntimeDefault in the pod or container securityContext.",
	"AE-016": "Add readiness and liveness probes.",
	"AE-017": "Set automountServiceAccountToken: false unless the app calls the Kubernetes API.",
	"AE-018": "Move the workload out of the default namespace.",
	"AE-101": "Add a NetworkPolicy that allows only the traffic the namespace needs.",
	"AE-102": "Limit the role to the named secrets it needs (resourceNames), or drop secrets access.",
	"AE-103": "Replace * in verbs, resources or apiGroups with the exact ones used.",
	"AE-201": "Bind a narrower ClusterRole than cluster-admin, or a Role in one namespace.",
	"AE-202": "Remove system:anonymous and system:unauthenticated from the binding's subjects.",
	"AE-203": "Replace * in verbs, resources or apiGroups with the exact ones used.",
	"AE-204": "Limit the role to the named secrets it needs (resourceNames), or drop secrets access.",
}

// maxSignals keeps the signal table to the noisiest workload/rule pairs.
const maxSignals = 50

// securityExtras adds the native sources to the security page.
func (s *Service) securityExtras(b *batch, w Workspace, r Range) {
	// The agents label Kubernetes series with their cluster only; a
	// workspace is its namespaces (artemis_pod_tags). Detail goes through
	// them, cluster-wide status only to workspaces with pods in the cluster.
	sel := nodeSelector(w)
	b.instant("posture_at", inCluster(w, fmt.Sprintf("max(artemis_posture_scan_timestamp_seconds%s)", sel)))
	b.instant("posture_complete", inCluster(w, fmt.Sprintf("min(artemis_posture_scan_complete%s)", sel)))
	// The hub's matcher is one for every workspace: its series carry no cluster.
	b.instant("vulndb_at", "min("+fromMatcher("artemis_vulndb_updated_timestamp_seconds")+")")
	b.instant("matched_at", "max("+fromMatcher("artemis_vulns_match_timestamp_seconds")+")")
	b.instant("last_match_at", lastMatchExpr)
	images := inNamespaces(w, fmt.Sprintf("max by (cluster, namespace, image_id) (artemis_container_image_info%s)", sel))
	b.instant("running_images", fmt.Sprintf("count(count by (image_id) (%s))", images))
	b.instant("matched_images", fmt.Sprintf("count(count by (image_id) (%s) and on (image_id) group by (image_id) (%s))", images, fromMatcher("artemis_vulns_image_matched")))
	b.instant("threat_state", inCluster(w, fmt.Sprintf("sum by (state) (artemis_threat_workloads%s)", sel)))
	b.instant("signals", topPods(inNamespaces(w, fmt.Sprintf("sum by (cluster, namespace, workload, rule, severity) (increase(artemis_threat_signals_total%s[%s]))", sel, promDuration(r.Duration))), maxSignals))
	b.instant("rule_info", inCluster(w, fmt.Sprintf("max by (rule, title) (artemis_threat_rule_info%s)", sel)))
}

// inCluster keeps a cluster-wide answer for a workspace with pods in that cluster.
// The hub's vulnerability matcher writes its series (kubescape_vulnerabilities_*,
// artemis_image_vulnerabilit*, artemis_vulns_*, artemis_vulndb_*) once every 10 minutes,
// while an instant query only sees a sample from the last 5. Read without a window,
// CVE rows and "Not scanned yet" flipped every five minutes. matcherWindow covers
// one cycle plus a missed run.
const matcherWindow = "25m"

// lastMatchExpr is the matcher's last match in 30 days: the one matcher read
// with a long window, so a matcher that stopped still says when.
const lastMatchExpr = "max(max_over_time(artemis_vulns_match_timestamp_seconds[30d]))"

// fromMatcher reads a matcher series at its latest value within matcherWindow.
func fromMatcher(selector string) string {
	return "last_over_time(" + selector + "[" + matcherWindow + "])"
}

func inCluster(w Workspace, expr string) string {
	return fmt.Sprintf("(%s) and on () (count(artemis_pod_tags%s) > 0)", expr, integrationSelector(w))
}

func sampleTime(samples []Sample) *time.Time {
	if len(samples) == 0 || samples[0].Value <= 0 {
		return nil
	}
	t := time.Unix(int64(samples[0].Value), 0).UTC()
	return &t
}

func (s *Service) fillSecurityExtras(b *batch, out *Security) {
	st := ScannerStatus{
		PostureAt:   sampleTime(b.samples["posture_at"]),
		VulnDBAt:    sampleTime(b.samples["vulndb_at"]),
		MatchedAt:   sampleTime(b.samples["matched_at"]),
		LastMatchAt: sampleTime(b.samples["last_match_at"]),
	}
	if v := b.samples["posture_complete"]; len(v) > 0 {
		st.PostureComplete = v[0].Value >= 1
	}
	if v := b.samples["running_images"]; len(v) > 0 {
		st.Running = int(v[0].Value)
	}
	if v := b.samples["matched_images"]; len(v) > 0 {
		st.Images = int(v[0].Value)
	}
	for _, sample := range b.samples["threat_state"] {
		st.Threat = true
		switch sample.Labels["state"] {
		case "learning":
			st.ThreatLearning = int(sample.Value)
		case "watching":
			st.ThreatWatching = int(sample.Value)
		}
	}
	out.Scanners = st
	titles := map[string]string{}
	for _, sample := range b.samples["rule_info"] {
		titles[sample.Labels["rule"]] = sample.Labels["title"]
	}
	out.Signals = []ThreatSignal{}
	for _, sample := range b.samples["signals"] {
		if sample.Value < 0.5 {
			continue
		}
		l := sample.Labels
		out.Signals = append(out.Signals, ThreatSignal{
			Key: FindingKey("signal", l["namespace"], l["workload"], l["rule"]), Namespace: l["namespace"], Workload: l["workload"],
			Rule: l["rule"], Title: titles[l["rule"]], Severity: l["severity"], Count: sample.Value,
		})
	}
	rank := map[string]int{"critical": 0, "high": 1, "medium": 2, "low": 3}
	sort.Slice(out.Signals, func(i, j int) bool {
		a, b := out.Signals[i], out.Signals[j]
		if rank[a.Severity] != rank[b.Severity] {
			return rank[a.Severity] < rank[b.Severity]
		}
		return a.Count > b.Count
	})
}

// ErrUnknownWorkload is a workload outside the workspace's namespaces or without findings.
var ErrUnknownWorkload = errors.New("artemis: unknown workload")

// SecurityWorkloadOf is one workload's failed controls and image vulnerabilities.
func (s *Service) SecurityWorkloadOf(ctx context.Context, w Workspace, r Range, namespace, workload, kind string) (*SecurityWorkload, error) {
	if !ValidLabel(workload) || (namespace != "" && !ValidLabel(namespace)) || (kind != "" && !ValidLabel(kind)) {
		return nil, ErrUnknownWorkload
	}
	key := "security-workload|" + w.Key() + "|" + namespace + "|" + kind + "|" + workload
	if value, ok := s.cached(key); ok {
		return value.(*SecurityWorkload), nil
	}
	extra := []string{"workload=" + quote(workload)}
	if kind != "" {
		extra = append(extra, "workload_kind="+quote(kind))
	}
	b := s.newBatch(ctx, r)
	if namespace == "" {
		// Cluster-wide objects (roles, bindings): the cluster's own findings.
		b.instant("controls", inCluster(w, fmt.Sprintf(`max by (control, severity) (artemis_posture_control_failed%s)`, nodeSelector(w, append(extra, `namespace=""`)...))))
	} else {
		nsExtra := append(extra, "namespace="+quote(namespace))
		b.instant("controls", inNamespaces(w, fmt.Sprintf(`max by (cluster, namespace, control, severity) (artemis_posture_control_failed%s)`, nodeSelector(w, nsExtra...))))
		images := inNamespaces(w, fmt.Sprintf("max by (cluster, namespace, image_id, container) (artemis_container_image_info%s)", nodeSelector(w, nsExtra...)))
		b.instant("vulns", fmt.Sprintf("max by (image_id, container, vuln, package, version, fixed, severity) (%s * on (image_id) group_left (container) max by (image_id, container) (%s))", fromMatcher("artemis_image_vulnerability"), images))
		b.instant("counts", fmt.Sprintf("max by (image_id, severity) (%s * on (image_id) group_left () group by (image_id) (%s))", fromMatcher("artemis_image_vulnerabilities"), images))
	}
	b.instant("titles", inCluster(w, fmt.Sprintf("max by (control, title) (artemis_posture_control_info%s)", nodeSelector(w))))
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := &SecurityWorkload{Namespace: namespace, Workload: workload, Kind: kind, Controls: []FailedControl{}, Vulnerabilities: []ImageVulnerability{}}
	titles := map[string]string{}
	for _, sample := range b.samples["titles"] {
		titles[sample.Labels["control"]] = sample.Labels["title"]
	}
	for _, sample := range b.samples["controls"] {
		id := sample.Labels["control"]
		out.Controls = append(out.Controls, FailedControl{
			Key: FindingKey("control", namespace, workload, id), Control: id, Title: titles[id], Severity: sample.Labels["severity"], Remediation: remediations[id],
		})
	}
	seen := map[string]bool{}
	for _, sample := range b.samples["vulns"] {
		l := sample.Labels
		k := l["container"] + "|" + l["vuln"] + "|" + l["package"]
		if seen[k] {
			continue
		}
		seen[k] = true
		out.Vulnerabilities = append(out.Vulnerabilities, ImageVulnerability{
			Key: FindingKey("vuln", namespace, workload, l["vuln"]), Container: l["container"], ID: l["vuln"], Package: l["package"],
			Version: l["version"], Fixed: l["fixed"], Severity: l["severity"],
		})
	}
	for _, sample := range b.samples["counts"] {
		out.Counts.add(sample.Labels["severity"], sample.Value)
	}
	if len(out.Controls) == 0 && len(out.Vulnerabilities) == 0 && out.Counts == (SeverityCounts{}) {
		return nil, ErrUnknownWorkload
	}
	rank := map[string]int{"critical": 0, "high": 1, "medium": 2, "low": 3}
	sort.Slice(out.Controls, func(i, j int) bool {
		a, b := out.Controls[i], out.Controls[j]
		if rank[a.Severity] != rank[b.Severity] {
			return rank[a.Severity] < rank[b.Severity]
		}
		return a.Control < b.Control
	})
	sort.Slice(out.Vulnerabilities, func(i, j int) bool {
		a, b := out.Vulnerabilities[i], out.Vulnerabilities[j]
		if rank[a.Severity] != rank[b.Severity] {
			return rank[a.Severity] < rank[b.Severity]
		}
		if (a.Fixed != "") != (b.Fixed != "") {
			return a.Fixed != ""
		}
		return a.ID+a.Package+a.Container < b.ID+b.Package+b.Container
	})
	s.remember(key, out)
	return out, nil
}

// --- Stored decisions ---

// FindingStates returns the workspace's stored decisions by finding key,
// expired accepted risks left out.
func (a *SQLAdapter) FindingStates(ctx context.Context, w Workspace) (map[string]FindingState, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT finding_key, status, reason, expires_at, updated_by, updated_at
		FROM observability.observability_security_states WHERE cluster = $1 AND project = $2`, w.Cluster, w.Project)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	now := time.Now()
	out := map[string]FindingState{}
	for rows.Next() {
		var key string
		var st FindingState
		if err := rows.Scan(&key, &st.Status, &st.Reason, &st.ExpiresAt, &st.UpdatedBy, &st.UpdatedAt); err != nil {
			return nil, err
		}
		if st.active(now) {
			out[key] = st
		}
	}
	return out, rows.Err()
}

// SetFindingState stores a decision (open removes it) with an audit row.
func (a *SQLAdapter) SetFindingState(ctx context.Context, w Workspace, key, status, reason string, expires *time.Time, actor string) error {
	reason = strings.TrimSpace(reason)
	if !validFindingKey(key) || !contains(FindingStatuses, status) || len(reason) > 1000 {
		return ErrInvalidFindingState
	}
	if (status == "accepted" || status == "false_positive") && reason == "" {
		return ErrInvalidFindingState
	}
	if status == "accepted" && (expires == nil || !expires.After(time.Now()) || expires.After(time.Now().AddDate(1, 0, 1))) {
		return ErrInvalidFindingState
	}
	if status != "accepted" {
		expires = nil
	}
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if status == "open" {
		_, err = tx.ExecContext(ctx, `DELETE FROM observability.observability_security_states WHERE cluster = $1 AND project = $2 AND finding_key = $3`, w.Cluster, w.Project, key)
	} else {
		_, err = tx.ExecContext(ctx, `INSERT INTO observability.observability_security_states (cluster, project, finding_key, status, reason, expires_at, updated_by, updated_at)
			VALUES ($1, $2, $3, $4, $5, $6, $7, NOW())
			ON CONFLICT (cluster, project, finding_key) DO UPDATE SET status = EXCLUDED.status, reason = EXCLUDED.reason,
				expires_at = EXCLUDED.expires_at, updated_by = EXCLUDED.updated_by, updated_at = NOW()`,
			w.Cluster, w.Project, key, status, reason, expires, actor)
	}
	if err != nil {
		return err
	}
	details, _ := json.Marshal(map[string]any{"cluster": w.Cluster, "project": w.Project, "key": key, "status": status, "reason": reason, "expires_at": expires})
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('observability-security', $1, $2, $3, $4)`, w.Cluster+"/"+w.Project, "finding-"+status, actor, string(details)); err != nil {
		return err
	}
	return tx.Commit()
}

// ApplyFindingStates marks the security page's signals with stored decisions.
func ApplyFindingStates(sec *Security, states map[string]FindingState) {
	for i := range sec.Signals {
		if st, ok := states[sec.Signals[i].Key]; ok {
			st := st
			sec.Signals[i].State = &st
		}
	}
}

// ApplyWorkloadStates marks a workload's controls and vulnerabilities.
func ApplyWorkloadStates(d *SecurityWorkload, states map[string]FindingState) {
	for i := range d.Controls {
		if st, ok := states[d.Controls[i].Key]; ok {
			st := st
			d.Controls[i].State = &st
		}
	}
	for i := range d.Vulnerabilities {
		if st, ok := states[d.Vulnerabilities[i].Key]; ok {
			st := st
			d.Vulnerabilities[i].State = &st
		}
	}
}
