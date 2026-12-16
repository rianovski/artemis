package artemis

// Posture that can be acted on (security improvement, 2026-12-15):
//
//   - Kubernetes defaults: objects Kubernetes itself creates fail a few
//     controls by design. They are not anyone's mistake, cannot be fixed, and
//     used to put a critical finding on every cluster; they now show apart, as
//     information, and count nowhere.
//   - By check: one row per control across the workspace's workloads, with
//     the fix to paste, instead of hundreds of workload rows that all fail
//     the same few hygiene checks.

import (
	"context"
	"fmt"
	"sort"
)

// kubernetesDefaults are cluster objects Kubernetes creates, with the
// controls they fail by design:
//   - system:public-info-viewer lets anyone read /version, /healthz,
//     /livez and /readyz;
//   - system:discovery and system:basic-user were bound to unauthenticated
//     callers before Kubernetes 1.14, and still are on clusters created then;
//   - admin and edit are the roles Kubernetes ships for namespace users, and
//     both read secrets.
//
// They are matched by kind and exact name: the agent does not say who made an
// object, so the list stays this short (a role of someone's named "admin"
// would be hidden too).
var kubernetesDefaults = map[string][]string{
	"ClusterRoleBinding/system:public-info-viewer": {"AE-202"},
	"ClusterRoleBinding/system:discovery":          {"AE-202"},
	"ClusterRoleBinding/system:basic-user":         {"AE-202"},
	"ClusterRole/admin":                            {"AE-204"},
	"ClusterRole/edit":                             {"AE-204"},
}

// KubernetesDefault says whether a failed control on a cluster-wide object
// is one Kubernetes ships with.
func KubernetesDefault(kind, name, control string) bool {
	for _, c := range kubernetesDefaults[kind+"/"+name] {
		if c == control {
			return true
		}
	}
	return false
}

// controlSnippets are the manifest lines that fix a control, ready to paste
// into the workload (pod spec or container) or to apply as they are.
var controlSnippets = map[string]string{
	"AE-001": `# container
securityContext:
  privileged: false
  capabilities:
    drop: ["ALL"]`,
	"AE-003": `# pod or container
securityContext:
  runAsNonRoot: true
  runAsUser: 10001`,
	"AE-004": `# pod spec
hostPID: false
hostIPC: false`,
	"AE-005": `# container: mount the host path read-only
volumeMounts:
- name: host-data
  mountPath: /data
  readOnly: true`,
	"AE-006": `# container: drop everything, add back only what the app needs
securityContext:
  capabilities:
    drop: ["ALL"]
    add: ["NET_BIND_SERVICE"]`,
	"AE-007": `# container
env:
- name: DB_PASSWORD
  valueFrom:
    secretKeyRef:
      name: app-secrets
      key: db-password`,
	"AE-008": `# container
securityContext:
  allowPrivilegeEscalation: false`,
	"AE-009": `# pod spec
hostNetwork: false`,
	"AE-010": `# container
resources:
  requests:
    cpu: 100m
    memory: 256Mi
  limits:
    memory: 512Mi`,
	"AE-011": `# container: a version tag or a digest
image: registry.example.com/team/app:1.4.2`,
	"AE-012": `# pod spec: a ConfigMap instead of a host path
volumes:
- name: config
  configMap:
    name: app-config`,
	"AE-013": `# container, with a writable /tmp
securityContext:
  readOnlyRootFilesystem: true
volumeMounts:
- name: tmp
  mountPath: /tmp
# pod spec
volumes:
- name: tmp
  emptyDir: {}`,
	"AE-014": `# container
securityContext:
  capabilities:
    drop: ["ALL"]`,
	"AE-015": `# pod or container
securityContext:
  seccompProfile:
    type: RuntimeDefault`,
	"AE-016": `# container: point the probes at the app's health endpoint
readinessProbe:
  httpGet: {path: /healthz, port: 8080}
  periodSeconds: 10
livenessProbe:
  httpGet: {path: /healthz, port: 8080}
  initialDelaySeconds: 30
  periodSeconds: 20`,
	"AE-017": `# pod spec (or the ServiceAccount)
automountServiceAccountToken: false`,
	"AE-018": `metadata:
  namespace: my-app`,
	"AE-101": `# allows traffic from the namespace's own pods only; add the
# ingress controller's namespace if the namespace serves traffic
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata:
  name: default-deny-ingress
spec:
  podSelector: {}
  policyTypes: [Ingress]
  ingress:
  - from:
    - podSelector: {}`,
	"AE-102": `rules:
- apiGroups: [""]
  resources: ["secrets"]
  resourceNames: ["app-config"]
  verbs: ["get"]`,
	"AE-103": `rules:
- apiGroups: ["apps"]
  resources: ["deployments"]
  verbs: ["get", "list", "watch"]`,
	"AE-201": `# a namespace's edit role instead of cluster-admin
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata:
  name: team-edit
  namespace: my-app
roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: ClusterRole
  name: edit
subjects:
- kind: Group
  name: my-team`,
	"AE-203": `rules:
- apiGroups: ["apps"]
  resources: ["deployments"]
  verbs: ["get", "list", "watch"]`,
	"AE-204": `rules:
- apiGroups: [""]
  resources: ["secrets"]
  resourceNames: ["app-config"]
  verbs: ["get"]`,
}

// hardeningControls are the hygiene checks most workloads fail together; one
// securityContext fixes them all (hardeningSnippet).
var hardeningControls = []string{"AE-003", "AE-008", "AE-013", "AE-014", "AE-015", "AE-017"}

const hardeningSnippet = `spec:
  automountServiceAccountToken: false   # AE-017, unless the app calls the Kubernetes API
  securityContext:
    runAsNonRoot: true                  # AE-003
    runAsUser: 10001
    seccompProfile:
      type: RuntimeDefault              # AE-015
  containers:
  - name: app
    securityContext:
      allowPrivilegeEscalation: false   # AE-008
      readOnlyRootFilesystem: true      # AE-013
      capabilities:
        drop: ["ALL"]                   # AE-014
    volumeMounts:
    - name: tmp
      mountPath: /tmp
  volumes:
  - name: tmp
    emptyDir: {}`

// PostureFailure is one workload failing one control.
type PostureFailure struct {
	Namespace string
	Workload  string
	Kind      string
	Control   string
	Severity  string
}

// Key is the finding's decision key.
func (f PostureFailure) Key() string {
	return FindingKey("control", f.Namespace, f.Workload, f.Control)
}

// PostureFailures are the workspace's failed controls on its workloads, and
// the controls' titles.
type PostureFailures struct {
	Failures []PostureFailure
	Titles   map[string]string
}

// PostureFailuresOf reads every failed control in the workspace's namespaces
// (a few thousand rows on a busy cluster), through sharedSlow.
func (s *Service) PostureFailuresOf(ctx context.Context, w Workspace, r Range) (*PostureFailures, error) {
	key := "security-checks|" + w.Key()
	value, err := s.sharedSlow(ctx, key, r, func(ctx context.Context) (any, error) {
		b := s.newBatch(ctx, r)
		b.instant("controls", inNamespaces(w, fmt.Sprintf(`max by (cluster, namespace, workload, workload_kind, control, severity) (artemis_posture_control_failed%s)`, nodeSelector(w, `namespace!=""`))))
		b.instant("titles", inCluster(w, fmt.Sprintf("max by (control, title) (artemis_posture_control_info%s)", nodeSelector(w))))
		if err := b.wait(); err != nil {
			return nil, err
		}
		out := &PostureFailures{Failures: make([]PostureFailure, 0, len(b.samples["controls"])), Titles: map[string]string{}}
		for _, sample := range b.samples["titles"] {
			out.Titles[sample.Labels["control"]] = sample.Labels["title"]
		}
		seen := map[string]bool{}
		for _, sample := range b.samples["controls"] {
			l := sample.Labels
			f := PostureFailure{Namespace: l["namespace"], Workload: l["workload"], Kind: l["workload_kind"], Control: l["control"], Severity: l["severity"]}
			if f.Workload == "" || f.Control == "" || seen[f.Kind+"|"+f.Key()] {
				continue
			}
			seen[f.Kind+"|"+f.Key()] = true
			out.Failures = append(out.Failures, f)
		}
		return out, nil
	})
	if err != nil {
		return nil, err
	}
	return value.(*PostureFailures), nil
}

// SecurityCheck is one control across the workspace's workloads.
type SecurityCheck struct {
	Control     string `json:"control"`
	Title       string `json:"title"`
	Severity    string `json:"severity"`
	Remediation string `json:"remediation"`
	Snippet     string `json:"snippet,omitempty"`
	// Workloads and Namespaces fail the control and have no decision on it;
	// Decided have one (accepted risk, false positive, resolved).
	Workloads  int `json:"workloads"`
	Namespaces int `json:"namespaces"`
	Decided    int `json:"decided"`
}

// SecurityHardening is the one change that clears the hygiene checks most
// workloads fail together.
type SecurityHardening struct {
	Controls []string `json:"controls"`
	Snippet  string   `json:"snippet"`
	// Workloads fail at least one of Controls; Findings is how many open
	// findings the snippet clears.
	Workloads int `json:"workloads"`
	Findings  int `json:"findings"`
}

// SecurityChecks is the By check view.
type SecurityChecks struct {
	Checks []SecurityCheck `json:"checks"`
	// Workloads fail any control; Findings are the open (undecided) ones.
	Workloads int                `json:"workloads"`
	Findings  int                `json:"findings"`
	Hardening *SecurityHardening `json:"hardening,omitempty"`
}

// decidedOn says whether a person decided about the finding.
func decidedOn(states map[string]FindingState, key string) bool {
	st, ok := states[key]
	return ok && st.Status != "open"
}

// SecurityChecksFrom groups the failures by control, worst and widest first.
func SecurityChecksFrom(p *PostureFailures, states map[string]FindingState) *SecurityChecks {
	type agg struct {
		check      SecurityCheck
		namespaces map[string]bool
	}
	byControl := map[string]*agg{}
	workloads := map[string]bool{}
	hardening := map[string]bool{}
	for _, id := range hardeningControls {
		hardening[id] = true
	}
	hardened := map[string]bool{}
	out := &SecurityChecks{Checks: []SecurityCheck{}}
	hardeningFindings := 0
	for _, f := range p.Failures {
		a := byControl[f.Control]
		if a == nil {
			a = &agg{check: SecurityCheck{Control: f.Control, Title: p.Titles[f.Control], Severity: f.Severity,
				Remediation: remediations[f.Control], Snippet: controlSnippets[f.Control]}, namespaces: map[string]bool{}}
			byControl[f.Control] = a
		}
		if decidedOn(states, f.Key()) {
			a.check.Decided++
			continue
		}
		a.check.Workloads++
		a.namespaces[f.Namespace] = true
		wl := f.Namespace + "/" + f.Kind + "/" + f.Workload
		workloads[wl] = true
		out.Findings++
		if hardening[f.Control] {
			hardened[wl] = true
			hardeningFindings++
		}
	}
	for _, a := range byControl {
		a.check.Namespaces = len(a.namespaces)
		out.Checks = append(out.Checks, a.check)
	}
	sort.Slice(out.Checks, func(i, j int) bool {
		a, b := out.Checks[i], out.Checks[j]
		if (a.Workloads > 0) != (b.Workloads > 0) {
			return a.Workloads > 0
		}
		if rankOf(a.Severity) != rankOf(b.Severity) {
			return rankOf(a.Severity) < rankOf(b.Severity)
		}
		if a.Workloads != b.Workloads {
			return a.Workloads > b.Workloads
		}
		return a.Control < b.Control
	})
	out.Workloads = len(workloads)
	// Worth showing once the snippet clears findings on more than one workload.
	if len(hardened) > 1 {
		out.Hardening = &SecurityHardening{Controls: hardeningControls, Snippet: hardeningSnippet, Workloads: len(hardened), Findings: hardeningFindings}
	}
	return out
}

// SecurityCheckWorkload is one workload failing a control.
type SecurityCheckWorkload struct {
	Key       string        `json:"key"`
	Namespace string        `json:"namespace"`
	Workload  string        `json:"workload"`
	Kind      string        `json:"kind"`
	State     *FindingState `json:"state,omitempty"`
}

// SecurityCheckDetail is one control and the workloads that fail it.
type SecurityCheckDetail struct {
	Check     SecurityCheck           `json:"check"`
	Workloads []SecurityCheckWorkload `json:"workloads"`
}

// SecurityCheckFrom lists the workloads failing control: open ones first,
// by namespace and name. Nil when no workload fails it.
func SecurityCheckFrom(p *PostureFailures, control string, states map[string]FindingState) *SecurityCheckDetail {
	var check *SecurityCheck
	for _, c := range SecurityChecksFrom(p, states).Checks {
		if c.Control == control {
			c := c
			check = &c
			break
		}
	}
	if check == nil {
		return nil
	}
	out := &SecurityCheckDetail{Check: *check, Workloads: []SecurityCheckWorkload{}}
	for _, f := range p.Failures {
		if f.Control != control {
			continue
		}
		row := SecurityCheckWorkload{Key: f.Key(), Namespace: f.Namespace, Workload: f.Workload, Kind: f.Kind}
		if st, ok := states[row.Key]; ok {
			st := st
			row.State = &st
		}
		out.Workloads = append(out.Workloads, row)
	}
	sort.Slice(out.Workloads, func(i, j int) bool {
		a, b := out.Workloads[i], out.Workloads[j]
		if da, db := a.State != nil && a.State.Status != "open", b.State != nil && b.State.Status != "open"; da != db {
			return !da
		}
		return a.Namespace+"/"+a.Workload+"/"+a.Kind < b.Namespace+"/"+b.Workload+"/"+b.Kind
	})
	return out
}
