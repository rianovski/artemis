package artemis

import (
	"context"
	"encoding/json"
	"fmt"
	"sort"
	"strings"
	"time"
)

// More of the Security page: which workloads take traffic from outside
// (exposure), cluster-wide findings in detail, decisions in bulk and the
// accepted risks about to lapse, and monitors for known exploited
// vulnerabilities, threat signals and a stale vulnerability database.

// --- Exposure ---

// Exposure says how a workload is reached from outside the cluster.
const (
	ExposedInternet = "internet"
	ExposedIngress  = "ingress"
)

// ingressPeers are the ends that hand outside traffic on: an ingress
// controller or gateway, by namespace or by pod name.
const ingressPeers = `(ingress-nginx|ingress|traefik|nginx-gateway|nginx-gateway-fabric|kong|istio-system|istio-ingress|envoy-gateway-system|gateway-system)/.*|.*/[^/]*(ingress|traefik)[^/]*`

// exposureWindow is how far back a connection from outside counts.
const exposureWindow = time.Hour

// SecurityExposureOf maps "namespace/workload" to how it is reached from
// outside: from a public address (internet) or through an ingress
// controller (ingress), as the flows exporter saw its pods accept
// connections in the last hour. Empty without a flows exporter.
func (s *Service) SecurityExposureOf(ctx context.Context, w Workspace, r Range) (map[string]string, error) {
	key := "security-exposure|" + w.Key()
	value, err := s.sharedSlow(ctx, key, r, func(ctx context.Context) (any, error) { return s.securityExposureRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(map[string]string), nil
}

func exposureQuery(w Workspace, peer string) string {
	conns := fmt.Sprintf(`label_replace(label_replace(last_over_time(unified_pixie_conn_active{cluster=%s,role="server",%s}[%s]), "namespace", "$1", "src_namespace", "(.*)"), "pod", "$1", "src_pod", "(?:.*/)?(.*)")`,
		quote(w.Cluster), peer, promDuration(exposureWindow))
	pods := fmt.Sprintf("group by (cluster, namespace, pod) (%s)", conns)
	owners := fmt.Sprintf("max by (cluster, namespace, pod, owner_kind, owner_name) (artemis_pod_owner%s)", nodeSelector(w))
	return inNamespaces(w, fmt.Sprintf("group by (cluster, namespace, owner_kind, owner_name) (%s * on (cluster, namespace, pod) group_left () %s)", owners, pods))
}

func (s *Service) securityExposureRead(ctx context.Context, w Workspace, r Range) (map[string]string, error) {
	b := s.newBatch(ctx, r)
	b.instant("internet", exposureQuery(w, `remote_service="external"`))
	b.instant("ingress", exposureQuery(w, fmt.Sprintf("remote_pod=~%q", ingressPeers)))
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := map[string]string{}
	for _, kind := range []string{"ingress", "internet"} {
		for _, sample := range b.samples[kind] {
			l := sample.Labels
			workload := ownerWorkload(l["owner_kind"], l["owner_name"])
			if workload == "" {
				continue
			}
			k := l["namespace"] + "/" + workload
			// The internet wins over an ingress for the same workload.
			if kind == "internet" || out[k] == "" {
				out[k] = map[string]string{"internet": ExposedInternet, "ingress": ExposedIngress}[kind]
			}
		}
	}
	return out, nil
}

// ownerWorkload is the workload a pod's owner names (usm.go's workloadOf);
// a pod without an owner has none.
func ownerWorkload(kind, name string) string {
	if kind == "" || name == "" {
		return ""
	}
	_, workload := workloadOf(kind, name)
	return workload
}

// exposureOf is the strongest exposure among placements.
func exposureOf(exposure map[string]string, list []ImagePlacement) string {
	best := ""
	for _, p := range list {
		switch exposure[p.Namespace+"/"+p.Workload] {
		case ExposedInternet:
			return ExposedInternet
		case ExposedIngress:
			best = ExposedIngress
		}
	}
	return best
}

// --- Cluster-wide findings ---

// ClusterFinding is one posture check a cluster-wide object (a role, a
// binding, a webhook) fails.
type ClusterFinding struct {
	Key         string `json:"key"`
	Object      string `json:"object"`
	Kind        string `json:"kind"`
	Control     string `json:"control"`
	Title       string `json:"title"`
	Severity    string `json:"severity"`
	Remediation string `json:"remediation"`
	// Default is set on an object Kubernetes ships with, failing the control
	// by design (KubernetesDefault): its severity is info and it counts nowhere.
	Default bool          `json:"default,omitempty"`
	State   *FindingState `json:"state,omitempty"`
}

// maxClusterFindings keeps the list to what a page can show.
const maxClusterFindings = 300

// ClusterFindingsOf lists the cluster's own findings, worst first.
func (s *Service) ClusterFindingsOf(ctx context.Context, w Workspace, r Range) ([]ClusterFinding, error) {
	key := "security-cluster|" + w.Key()
	value, err := s.sharedSlow(ctx, key, r, func(ctx context.Context) (any, error) {
		b := s.newBatch(ctx, r)
		b.instant("controls", inCluster(w, fmt.Sprintf(`max by (workload, workload_kind, control, severity) (artemis_posture_control_failed%s)`, nodeSelector(w, `namespace=""`))))
		b.instant("titles", inCluster(w, fmt.Sprintf("max by (control, title) (artemis_posture_control_info%s)", nodeSelector(w))))
		if err := b.wait(); err != nil {
			return nil, err
		}
		titles := map[string]string{}
		for _, sample := range b.samples["titles"] {
			titles[sample.Labels["control"]] = sample.Labels["title"]
		}
		out := []ClusterFinding{}
		for _, sample := range b.samples["controls"] {
			l := sample.Labels
			f := ClusterFinding{Key: FindingKey("control", "", l["workload"], l["control"]), Object: l["workload"], Kind: l["workload_kind"],
				Control: l["control"], Title: titles[l["control"]], Severity: l["severity"], Remediation: remediations[l["control"]]}
			if KubernetesDefault(f.Kind, f.Object, f.Control) {
				f.Default, f.Severity = true, "info"
			}
			out = append(out, f)
		}
		sort.Slice(out, func(i, j int) bool {
			a, b := out[i], out[j]
			if rankOf(a.Severity) != rankOf(b.Severity) {
				return rankOf(a.Severity) < rankOf(b.Severity)
			}
			return a.Kind+"/"+a.Object+"/"+a.Control < b.Kind+"/"+b.Object+"/"+b.Control
		})
		if len(out) > maxClusterFindings {
			out = out[:maxClusterFindings]
		}
		return out, nil
	})
	if err != nil {
		return nil, err
	}
	return value.([]ClusterFinding), nil
}

// ApplyClusterStates marks cluster findings with stored decisions (a copy).
func ApplyClusterStates(list []ClusterFinding, states map[string]FindingState) []ClusterFinding {
	out := make([]ClusterFinding, len(list))
	copy(out, list)
	for i := range out {
		if st, ok := states[out[i].Key]; ok {
			st := st
			out[i].State = &st
		}
	}
	return out
}

// --- Decisions ---

// FindingDecision is one stored decision, for the list of decisions.
type FindingDecision struct {
	Key string `json:"key"`
	FindingState
}

// maxBulkFindings is how many findings one bulk decision may cover.
const maxBulkFindings = 500

// FindingDecisions lists the workspace's decisions that still hold, accepted
// risks soonest to lapse first.
func (a *SQLAdapter) FindingDecisions(ctx context.Context, w Workspace) ([]FindingDecision, error) {
	states, err := a.FindingStates(ctx, w)
	if err != nil {
		return nil, err
	}
	out := make([]FindingDecision, 0, len(states))
	for k, st := range states {
		out = append(out, FindingDecision{Key: k, FindingState: st})
	}
	sort.Slice(out, func(i, j int) bool {
		a, b := out[i], out[j]
		if (a.ExpiresAt == nil) != (b.ExpiresAt == nil) {
			return a.ExpiresAt != nil
		}
		if a.ExpiresAt != nil && !a.ExpiresAt.Equal(*b.ExpiresAt) {
			return a.ExpiresAt.Before(*b.ExpiresAt)
		}
		return a.Key < b.Key
	})
	return out, nil
}

// SetFindingStates stores one decision on many findings at once, with one
// audit row; nothing is stored when any key is invalid.
func (a *SQLAdapter) SetFindingStates(ctx context.Context, w Workspace, keys []string, status, reason string, expires *time.Time, actor string) error {
	reason = strings.TrimSpace(reason)
	if len(keys) == 0 || len(keys) > maxBulkFindings || !contains(FindingStatuses, status) || len(reason) > 1000 {
		return ErrInvalidFindingState
	}
	for _, k := range keys {
		if !validFindingKey(k) {
			return ErrInvalidFindingState
		}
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
	for _, key := range keys {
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
	}
	details, _ := json.Marshal(map[string]any{"cluster": w.Cluster, "project": w.Project, "keys": keys, "status": status, "reason": reason, "expires_at": expires})
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('observability-security', $1, $2, $3, $4)`, w.Cluster+"/"+w.Project, "findings-"+status, actor, string(details)); err != nil {
		return err
	}
	return tx.Commit()
}

// --- Monitors ---

// ExploitReader says which vulnerabilities are known to be exploited.
type ExploitReader interface {
	Exploits(ctx context.Context, ids []string) (map[string]Exploitability, map[string]string)
}

// WithExploits lets the known-exploited monitor read CISA KEV.
func (s *Service) WithExploits(r ExploitReader) *Service {
	s.exploits = r
	return s
}

// knownExploitedRunning gives one reading per known exploited vulnerability
// in the workspace's running images: how many workloads run it.
func knownExploitedRunning(ctx context.Context, s *Service, w Workspace, _ Monitor) ([]Sample, error) {
	if s.exploits == nil {
		return nil, fmt.Errorf("artemis: CISA KEV cannot be read")
	}
	r, _ := ParseRange("1h")
	inv, err := s.SecurityInventoryOf(ctx, w, r)
	if err != nil {
		return nil, err
	}
	found, sources := s.exploits.Exploits(ctx, inv.VulnIDs())
	if sources["kev"] != "ok" {
		return nil, fmt.Errorf("artemis: CISA KEV is %s", sources["kev"])
	}
	byImage := map[string][]ImagePlacement{}
	for _, p := range inv.Placements {
		byImage[p.ImageID] = append(byImage[p.ImageID], p)
	}
	workloads := map[string]map[string]bool{}
	for _, f := range inv.Vulns {
		x, ok := found[f.ID]
		if !ok {
			x = found[CVEOf(f.ID)]
		}
		if x.KEV == nil {
			continue
		}
		if workloads[f.ID] == nil {
			workloads[f.ID] = map[string]bool{}
		}
		for _, p := range byImage[f.ImageID] {
			workloads[f.ID][p.Namespace+"/"+p.Workload] = true
		}
	}
	out := []Sample{}
	for id, set := range workloads {
		out = append(out, Sample{Labels: map[string]string{"vuln": id}, Value: float64(len(set))})
	}
	return out, nil
}

// threatSignalsExpr counts each workload's high and critical threat signals
// over the monitor window.
func threatSignalsExpr(w Workspace, _ Monitor) string {
	return inNamespaces(w, fmt.Sprintf(`sum by (cluster, namespace, workload) (increase(artemis_threat_signals_total%s[%s])) > 0`,
		nodeSelector(w, `severity=~"critical|high"`), promDuration(monitorWindow)))
}

// vulnDBAgeExpr is each vulnerability feed's age in hours; the hub's feeds
// serve every workspace, so the workspace only has to have pods.
func vulnDBAgeExpr(w Workspace, _ Monitor) string {
	return fmt.Sprintf(`(max by (source) ((time() - %s) / 3600)) and on () (count(artemis_pod_tags%s) > 0)`,
		fromMatcher("artemis_vulndb_updated_timestamp_seconds"), integrationSelector(w))
}
