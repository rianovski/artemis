//! Configuration posture without Kubescape: a fixed set of NSA/CIS-style
//! controls evaluated by the cluster agent on the objects it can list, and
//! sent under the series Artemis Insight already reads for Kubescape:
//!
//! - `kubescape_controls_total_workload_<severity>{namespace, workload,
//!   workload_kind}`: failed controls per workload (cluster-wide objects,
//!   such as cluster role bindings, have `namespace=""`);
//! - `artemis_posture_control_failed{namespace, workload, workload_kind,
//!   control, severity}`: which control failed, for the page's detail;
//! - `artemis_posture_control_info{control, title, severity}` and
//!   `artemis_posture_scan_timestamp_seconds`, so a page can tell "nothing
//!   failed" from "nothing scanned".
//!
//! Scans run every few minutes (the objects change rarely); the last result
//! is sent on every cycle so the series stay fresh. Only control ids, kinds
//! and names leave the agent: never an environment value, an image digest's
//! registry or an address.

use crate::kube::Kube;
use crate::labels;
use crate::model::Out;
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
}

impl Severity {
    pub fn name(self) -> &'static str {
        match self {
            Severity::Critical => "critical",
            Severity::High => "high",
            Severity::Medium => "medium",
            Severity::Low => "low",
        }
    }
}

pub struct Control {
    pub id: &'static str,
    pub title: &'static str,
    pub severity: Severity,
}

use Severity::*;

/// Every control the agent checks. Ids are stable: Artemis Insight keys
/// exceptions and remediation text on them.
pub const CONTROLS: &[Control] = &[
    Control {
        id: "AE-001",
        title: "Privileged container",
        severity: Critical,
    },
    Control {
        id: "AE-002",
        title: "Container runtime socket mounted",
        severity: Critical,
    },
    Control {
        id: "AE-003",
        title: "Runs as root",
        severity: High,
    },
    Control {
        id: "AE-004",
        title: "Shares the host's process or IPC namespace",
        severity: High,
    },
    Control {
        id: "AE-005",
        title: "Writable host path mounted",
        severity: High,
    },
    Control {
        id: "AE-006",
        title: "Dangerous capability added",
        severity: High,
    },
    Control {
        id: "AE-007",
        title: "Credential set as a literal environment value",
        severity: High,
    },
    Control {
        id: "AE-008",
        title: "Privilege escalation allowed",
        severity: Medium,
    },
    Control {
        id: "AE-009",
        title: "Uses the host network",
        severity: Medium,
    },
    Control {
        id: "AE-010",
        title: "No CPU or memory limit",
        severity: Medium,
    },
    Control {
        id: "AE-011",
        title: "Image without a fixed tag",
        severity: Medium,
    },
    Control {
        id: "AE-012",
        title: "Read-only host path mounted",
        severity: Low,
    },
    Control {
        id: "AE-013",
        title: "Root filesystem is writable",
        severity: Low,
    },
    Control {
        id: "AE-014",
        title: "Capabilities not dropped",
        severity: Low,
    },
    Control {
        id: "AE-015",
        title: "No seccomp profile",
        severity: Low,
    },
    Control {
        id: "AE-016",
        title: "No liveness or readiness probe",
        severity: Low,
    },
    Control {
        id: "AE-017",
        title: "Service account token mounted automatically",
        severity: Low,
    },
    Control {
        id: "AE-018",
        title: "Runs in the default namespace",
        severity: Low,
    },
    Control {
        id: "AE-101",
        title: "Namespace has no network policy",
        severity: Medium,
    },
    Control {
        id: "AE-102",
        title: "Role can read secrets",
        severity: Medium,
    },
    Control {
        id: "AE-103",
        title: "Role grants every verb or resource",
        severity: High,
    },
    Control {
        id: "AE-201",
        title: "Cluster-admin bound to a user or service account",
        severity: High,
    },
    Control {
        id: "AE-202",
        title: "Anonymous or unauthenticated access bound",
        severity: Critical,
    },
    Control {
        id: "AE-203",
        title: "Cluster role grants every verb or resource",
        severity: High,
    },
    Control {
        id: "AE-204",
        title: "Cluster role can read secrets",
        severity: Medium,
    },
];

pub fn control(id: &str) -> Option<&'static Control> {
    CONTROLS.iter().find(|c| c.id == id)
}

const DANGEROUS_CAPS: &[&str] = &[
    "ALL",
    "SYS_ADMIN",
    "NET_ADMIN",
    "SYS_MODULE",
    "SYS_PTRACE",
    "SYS_RAWIO",
    "DAC_READ_SEARCH",
    "BPF",
];
const RUNTIME_SOCKETS: &[&str] = &[
    "/var/run/docker.sock",
    "/run/docker.sock",
    "/var/run/containerd/containerd.sock",
    "/run/containerd/containerd.sock",
    "/var/run/crio/crio.sock",
    "/var/run/cri-dockerd.sock",
];
/// Environment names that hold a credential when set literally.
const CREDENTIAL_NAMES: &[&str] = &[
    "PASSWORD",
    "PASSWD",
    "SECRET",
    "TOKEN",
    "API_KEY",
    "APIKEY",
    "PRIVATE_KEY",
    "ACCESS_KEY",
];

/// One object the controls ran on, and what failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub namespace: String,
    pub workload: String,
    pub kind: String,
    pub failed: Vec<&'static str>,
}

fn str_of<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    let mut v = v;
    for p in path {
        v = &v[*p];
    }
    v.as_str().unwrap_or("")
}

fn flag(v: &Value) -> Option<bool> {
    v.as_bool()
}

fn arr(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}

/// A container's effective security context field: the container's own,
/// else the pod's.
fn ctx<'a>(pod: &'a Value, c: &'a Value, key: &str) -> &'a Value {
    let own = &c["securityContext"][key];
    if own.is_null() {
        &pod["securityContext"][key]
    } else {
        own
    }
}

/// An image reference with no tag, or `:latest`, and no digest.
fn floating_image(image: &str) -> bool {
    if image.contains('@') {
        return false;
    }
    let last = image.rsplit('/').next().unwrap_or(image);
    match last.split_once(':') {
        None => true,
        Some((_, tag)) => tag == "latest",
    }
}

fn credential_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    CREDENTIAL_NAMES.iter().any(|n| upper.contains(n))
}

/// The controls one pod spec fails.
pub fn check_pod_spec(namespace: &str, spec: &Value) -> Vec<&'static str> {
    let mut failed: Vec<&'static str> = Vec::new();
    let mut fail = |id: &'static str| {
        if !failed.contains(&id) {
            failed.push(id);
        }
    };
    if flag(&spec["hostPID"]) == Some(true) || flag(&spec["hostIPC"]) == Some(true) {
        fail("AE-004");
    }
    if flag(&spec["hostNetwork"]) == Some(true) {
        fail("AE-009");
    }
    if namespace == "default" {
        fail("AE-018");
    }
    if flag(&spec["automountServiceAccountToken"]) != Some(false) {
        fail("AE-017");
    }
    // Host paths, and whether any container mounts each read-write.
    let mut host_paths: BTreeMap<&str, &str> = BTreeMap::new();
    for v in arr(&spec["volumes"]) {
        if let Some(p) = v["hostPath"]["path"].as_str() {
            host_paths.insert(v["name"].as_str().unwrap_or(""), p);
        }
    }
    let pod_seccomp = !spec["securityContext"]["seccompProfile"]["type"].is_null();
    let containers: Vec<&Value> = arr(&spec["containers"])
        .iter()
        .chain(arr(&spec["initContainers"]))
        .collect();
    for (i, c) in containers.iter().enumerate() {
        let init = i >= arr(&spec["containers"]).len();
        if flag(ctx(spec, c, "privileged")) == Some(true)
            || flag(&c["securityContext"]["privileged"]) == Some(true)
        {
            fail("AE-001");
        }
        let non_root = flag(ctx(spec, c, "runAsNonRoot")) == Some(true);
        let uid = ctx(spec, c, "runAsUser").as_i64();
        if uid == Some(0) || (!non_root && uid.is_none()) {
            fail("AE-003");
        }
        if flag(&c["securityContext"]["allowPrivilegeEscalation"]) != Some(false) {
            fail("AE-008");
        }
        let caps = &c["securityContext"]["capabilities"];
        if arr(&caps["add"]).iter().any(|a| {
            let a = a.as_str().unwrap_or("").trim_start_matches("CAP_");
            DANGEROUS_CAPS.contains(&a)
        }) {
            fail("AE-006");
        }
        if !arr(&caps["drop"]).iter().any(|d| d.as_str() == Some("ALL")) {
            fail("AE-014");
        }
        if flag(&c["securityContext"]["readOnlyRootFilesystem"]) != Some(true) {
            fail("AE-013");
        }
        if !pod_seccomp && c["securityContext"]["seccompProfile"]["type"].is_null() {
            fail("AE-015");
        }
        if !init {
            let limits = &c["resources"]["limits"];
            if limits["cpu"].is_null() && limits["memory"].is_null() {
                fail("AE-010");
            }
            if c["livenessProbe"].is_null() && c["readinessProbe"].is_null() {
                fail("AE-016");
            }
        }
        if floating_image(c["image"].as_str().unwrap_or("")) {
            fail("AE-011");
        }
        if arr(&c["env"]).iter().any(|e| {
            credential_name(e["name"].as_str().unwrap_or(""))
                && e["value"].as_str().is_some_and(|v| !v.is_empty())
        }) {
            fail("AE-007");
        }
        for m in arr(&c["volumeMounts"]) {
            let Some(path) = host_paths.get(m["name"].as_str().unwrap_or("")) else {
                continue;
            };
            if RUNTIME_SOCKETS
                .iter()
                .any(|s| path.trim_end_matches('/') == *s)
            {
                fail("AE-002");
            } else if flag(&m["readOnly"]) == Some(true) {
                fail("AE-012");
            } else {
                fail("AE-005");
            }
        }
    }
    failed.sort_unstable();
    failed
}

/// Where a workload kind keeps its pod spec.
fn pod_spec<'a>(kind: &str, item: &'a Value) -> &'a Value {
    match kind {
        "Pod" => &item["spec"],
        "CronJob" => &item["spec"]["jobTemplate"]["spec"]["template"]["spec"],
        _ => &item["spec"]["template"]["spec"],
    }
}

fn owned(item: &Value) -> bool {
    !arr(&item["metadata"]["ownerReferences"]).is_empty()
}

/// The workloads of one list and what each fails. Pods and jobs with an
/// owner are covered by their owner.
pub fn check_workloads(kind: &str, items: &[Value], skip: &[String]) -> Vec<Finding> {
    let mut out = Vec::new();
    for item in items {
        if matches!(kind, "Pod" | "Job") && owned(item) {
            continue;
        }
        let namespace = str_of(item, &["metadata", "namespace"]);
        if skip.iter().any(|s| s == namespace) {
            continue;
        }
        let failed = check_pod_spec(namespace, pod_spec(kind, item));
        out.push(Finding {
            namespace: namespace.to_string(),
            workload: str_of(item, &["metadata", "name"]).to_string(),
            kind: kind.to_string(),
            failed,
        });
    }
    out
}

/// Built-in roles and subjects the cluster itself owns.
fn system_name(name: &str) -> bool {
    name.starts_with("system:")
        || name.starts_with("kubeadm:")
        || name.starts_with("aks-")
        || name.starts_with("eks:")
}

/// A role Kubernetes binds for everyone, signed in or not, and all its rules
/// have granted in any version.
struct PublicRole {
    name: &'static str,
    verbs: &'static [&'static str],
    urls: &'static [&'static str],
    /// (API group, resource).
    resources: &'static [(&'static str, &'static str)],
}

/// The default bindings that name `system:unauthenticated`:
/// `system:public-info-viewer` on every cluster, and `system:discovery` and
/// `system:basic-user` on clusters created before Kubernetes 1.14 (an
/// upgrade keeps old subjects and old rules). Bound to their own role with
/// rules inside these, they are the cluster's defaults, not AE-202; a role
/// that grants more is still reported.
const PUBLIC_ROLES: &[PublicRole] = &[
    PublicRole {
        name: "system:public-info-viewer",
        verbs: &["get"],
        urls: &["/healthz", "/livez", "/readyz", "/version", "/version/"],
        resources: &[],
    },
    PublicRole {
        name: "system:discovery",
        verbs: &["get"],
        urls: &[
            "/api",
            "/api/*",
            "/apis",
            "/apis/*",
            "/healthz",
            "/livez",
            "/openapi",
            "/openapi/*",
            "/readyz",
            "/version",
            "/version/",
            // Before 1.14.
            "/swaggerapi",
            "/swaggerapi/*",
            "/swagger.json",
            "/swagger-2.0.0.pb-v1",
        ],
        resources: &[],
    },
    PublicRole {
        name: "system:basic-user",
        verbs: &["create"],
        urls: &[],
        resources: &[
            ("authorization.k8s.io", "selfsubjectaccessreviews"),
            ("authorization.k8s.io", "selfsubjectrulesreviews"),
            ("authentication.k8s.io", "selfsubjectreviews"),
        ],
    },
];

/// Whether a cluster role binding is one of `PUBLIC_ROLES`' bindings as
/// Kubernetes made it: same name as its role, and the role's rules (read
/// from the cluster, not assumed from the name) grant nothing more.
fn default_public_binding(b: &Value, cluster_roles: &BTreeMap<&str, &Value>) -> bool {
    let name = str_of(b, &["metadata", "name"]);
    let Some(public) = PUBLIC_ROLES.iter().find(|p| p.name == name) else {
        return false;
    };
    if str_of(b, &["roleRef", "kind"]) != "ClusterRole" || str_of(b, &["roleRef", "name"]) != name {
        return false;
    }
    let Some(role) = cluster_roles.get(name) else {
        return false;
    };
    arr(&role["rules"]).iter().all(|rule| {
        let words = |key: &str| -> Option<Vec<&str>> {
            arr(&rule[key]).iter().map(Value::as_str).collect()
        };
        let (Some(verbs), Some(urls), Some(groups), Some(resources)) = (
            words("verbs"),
            words("nonResourceURLs"),
            words("apiGroups"),
            words("resources"),
        ) else {
            return false;
        };
        verbs.iter().all(|v| public.verbs.contains(v))
            && urls.iter().all(|u| public.urls.contains(u))
            && resources
                .iter()
                .all(|r| groups.iter().all(|g| public.resources.contains(&(*g, *r))))
    })
}

fn rules_grant(rules: &[Value], wildcard: &mut bool, secrets: &mut bool) {
    for r in rules {
        let verbs: Vec<&str> = arr(&r["verbs"]).iter().filter_map(Value::as_str).collect();
        let resources: Vec<&str> = arr(&r["resources"])
            .iter()
            .filter_map(Value::as_str)
            .collect();
        if verbs.contains(&"*") || resources.contains(&"*") {
            *wildcard = true;
        }
        let reads = verbs
            .iter()
            .any(|v| matches!(*v, "*" | "get" | "list" | "watch"));
        if reads && resources.iter().any(|r| matches!(*r, "*" | "secrets")) {
            *secrets = true;
        }
    }
}

/// Roles (namespaced) and cluster roles: what each one grants. Only roles a
/// non-system subject is bound to count, so the cluster's own defaults stay
/// quiet.
pub fn check_rbac(
    roles: &[Value],
    bindings: &[Value],
    cluster_roles: &[Value],
    cluster_bindings: &[Value],
    skip: &[String],
) -> Vec<Finding> {
    let human = |b: &Value| {
        arr(&b["subjects"]).iter().any(|s| {
            let name = s["name"].as_str().unwrap_or("");
            let ns = s["namespace"].as_str().unwrap_or("");
            !system_name(name) && !skip.iter().any(|k| k == ns) && ns != "kube-system"
        })
    };
    let anonymous = |b: &Value| {
        arr(&b["subjects"]).iter().any(|s| {
            matches!(
                s["name"].as_str(),
                Some("system:anonymous" | "system:unauthenticated")
            )
        })
    };
    let mut out = Vec::new();
    let cluster_roles_by_name: BTreeMap<&str, &Value> = cluster_roles
        .iter()
        .map(|r| (str_of(r, &["metadata", "name"]), r))
        .collect();
    // Cluster role bindings.
    let mut bound_cluster_roles: BTreeMap<&str, ()> = BTreeMap::new();
    for b in cluster_bindings {
        let role = str_of(b, &["roleRef", "name"]);
        let name = str_of(b, &["metadata", "name"]);
        let mut failed = Vec::new();
        if anonymous(b) && !default_public_binding(b, &cluster_roles_by_name) {
            failed.push("AE-202");
        }
        if human(b) {
            bound_cluster_roles.insert(role, ());
            if role == "cluster-admin" && !system_name(name) {
                failed.push("AE-201");
            }
        }
        if !failed.is_empty() {
            out.push(Finding {
                namespace: String::new(),
                workload: name.to_string(),
                kind: "ClusterRoleBinding".into(),
                failed,
            });
        }
    }
    // Namespaced bindings can also point at a cluster role.
    let mut bound_roles: BTreeMap<(String, String), ()> = BTreeMap::new();
    for b in bindings {
        let ns = str_of(b, &["metadata", "namespace"]).to_string();
        if skip.contains(&ns) || !human(b) {
            continue;
        }
        let role = str_of(b, &["roleRef", "name"]).to_string();
        if str_of(b, &["roleRef", "kind"]) == "Role" {
            bound_roles.insert((ns, role), ());
        }
    }
    for r in cluster_roles {
        let name = str_of(r, &["metadata", "name"]);
        if system_name(name) || name == "cluster-admin" || !bound_cluster_roles.contains_key(name) {
            continue;
        }
        let (mut wildcard, mut secrets) = (false, false);
        rules_grant(arr(&r["rules"]), &mut wildcard, &mut secrets);
        let mut failed = Vec::new();
        if wildcard {
            failed.push("AE-203");
        }
        if secrets {
            failed.push("AE-204");
        }
        if !failed.is_empty() {
            out.push(Finding {
                namespace: String::new(),
                workload: name.to_string(),
                kind: "ClusterRole".into(),
                failed,
            });
        }
    }
    for r in roles {
        let ns = str_of(r, &["metadata", "namespace"]).to_string();
        let name = str_of(r, &["metadata", "name"]).to_string();
        if !bound_roles.contains_key(&(ns.clone(), name.clone())) {
            continue;
        }
        let (mut wildcard, mut secrets) = (false, false);
        rules_grant(arr(&r["rules"]), &mut wildcard, &mut secrets);
        let mut failed = Vec::new();
        if secrets {
            failed.push("AE-102");
        }
        if wildcard {
            failed.push("AE-103");
        }
        if !failed.is_empty() {
            out.push(Finding {
                namespace: ns,
                workload: name,
                kind: "Role".into(),
                failed,
            });
        }
    }
    out
}

/// Namespaces that run pods but have no network policy at all.
pub fn check_network_policies(
    namespaces: &[Value],
    policies: &[Value],
    pods: &[Value],
    skip: &[String],
) -> Vec<Finding> {
    let with_policy: Vec<&str> = policies
        .iter()
        .map(|p| str_of(p, &["metadata", "namespace"]))
        .collect();
    let with_pods: Vec<&str> = pods
        .iter()
        .map(|p| str_of(p, &["metadata", "namespace"]))
        .collect();
    namespaces
        .iter()
        .map(|n| str_of(n, &["metadata", "name"]))
        .filter(|n| {
            !skip.iter().any(|s| s == n) && with_pods.contains(n) && !with_policy.contains(n)
        })
        .map(|n| Finding {
            namespace: n.to_string(),
            workload: n.to_string(),
            kind: "Namespace".into(),
            failed: vec!["AE-101"],
        })
        .collect()
}

/// The part of a listed object the checks read. Status, annotations and
/// managed fields are skipped while decoding, so a scan of a large cluster
/// holds a fraction of what the API server sends.
#[derive(serde::Deserialize)]
struct Slim {
    #[serde(default)]
    metadata: SlimMeta,
    #[serde(default)]
    spec: Value,
    #[serde(default)]
    rules: Value,
    #[serde(default)]
    subjects: Value,
    #[serde(default, rename = "roleRef")]
    role_ref: Value,
}

#[derive(serde::Deserialize, Default)]
struct SlimMeta {
    #[serde(default)]
    name: String,
    #[serde(default)]
    namespace: String,
    #[serde(default, rename = "ownerReferences")]
    owners: Vec<serde::de::IgnoredAny>,
}

impl Slim {
    fn into_value(self) -> Value {
        let mut v = serde_json::json!({"metadata": {"name": self.metadata.name, "namespace": self.metadata.namespace}});
        if !self.metadata.owners.is_empty() {
            v["metadata"]["ownerReferences"] = serde_json::json!([{}]);
        }
        for (key, field) in [
            ("spec", self.spec),
            ("rules", self.rules),
            ("subjects", self.subjects),
            ("roleRef", self.role_ref),
        ] {
            if !field.is_null() {
                v[key] = field;
            }
        }
        v
    }
}

/// The last scan, re-sent on every cycle until the next one.
pub struct Posture {
    every: Duration,
    skip: Vec<String>,
    last: Option<(Instant, f64, Vec<Finding>, bool)>,
}

const WORKLOADS: &[(&str, &str)] = &[
    ("/apis/apps/v1/deployments", "Deployment"),
    ("/apis/apps/v1/statefulsets", "StatefulSet"),
    ("/apis/apps/v1/daemonsets", "DaemonSet"),
    ("/apis/batch/v1/cronjobs", "CronJob"),
    ("/apis/batch/v1/jobs", "Job"),
    ("/api/v1/pods", "Pod"),
];

impl Posture {
    /// `skip` names namespaces left out (the cluster's own, the agent's).
    pub fn new(every: Duration, skip: Vec<String>) -> Posture {
        Posture {
            every,
            skip,
            last: None,
        }
    }

    fn scan(&self, kube: &Kube) -> (Vec<Finding>, bool) {
        let list = |path: &str| -> Option<Vec<Value>> {
            match kube.list_as::<Slim>(path) {
                Ok(items) => Some(items.into_iter().map(Slim::into_value).collect()),
                Err(e) => {
                    crate::log::warn("posture listing failed", &[("path", path), ("err", &e)]);
                    None
                }
            }
        };
        let mut findings = Vec::new();
        let mut complete = true;
        let mut with_pods = std::collections::BTreeSet::new();
        for (path, kind) in WORKLOADS {
            // A page at a time: a large cluster's pods and jobs never sit in
            // memory together.
            let listed = kube.list_pages::<Slim>(path, |page| {
                let items: Vec<Value> = page.into_iter().map(Slim::into_value).collect();
                findings.extend(check_workloads(kind, &items, &self.skip));
                if *kind == "Pod" {
                    // The network policy check needs only where pods run.
                    for p in &items {
                        with_pods.insert(str_of(p, &["metadata", "namespace"]).to_string());
                    }
                }
            });
            if let Err(e) = listed {
                crate::log::warn("posture listing failed", &[("path", path), ("err", &e)]);
                complete = false;
            }
        }
        let pods: Vec<Value> = with_pods
            .iter()
            .map(|ns| serde_json::json!({"metadata": {"namespace": ns}}))
            .collect();
        match (
            list("/api/v1/namespaces"),
            list("/apis/networking.k8s.io/v1/networkpolicies"),
        ) {
            (Some(ns), Some(np)) => {
                findings.extend(check_network_policies(&ns, &np, &pods, &self.skip))
            }
            _ => complete = false,
        }
        let rbac = (
            list("/apis/rbac.authorization.k8s.io/v1/roles"),
            list("/apis/rbac.authorization.k8s.io/v1/rolebindings"),
            list("/apis/rbac.authorization.k8s.io/v1/clusterroles"),
            list("/apis/rbac.authorization.k8s.io/v1/clusterrolebindings"),
        );
        match rbac {
            (Some(r), Some(rb), Some(cr), Some(crb)) => {
                findings.extend(check_rbac(&r, &rb, &cr, &crb, &self.skip))
            }
            _ => complete = false,
        }
        (findings, complete)
    }

    pub fn collect(&mut self, kube: &Kube, out: &mut Out) {
        let due = self
            .last
            .as_ref()
            .is_none_or(|(at, ..)| at.elapsed() >= self.every);
        if due {
            let (findings, complete) = self.scan(kube);
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            self.last = Some((Instant::now(), now, findings, complete));
        }
        let Some((_, at, findings, complete)) = &self.last else {
            return;
        };
        emit(findings, *at, *complete, out);
    }
}

pub fn emit(findings: &[Finding], at: f64, complete: bool, out: &mut Out) {
    out.gauge("artemis_posture_scan_timestamp_seconds", labels!(), at);
    out.gauge(
        "artemis_posture_scan_complete",
        labels!(),
        if complete { 1.0 } else { 0.0 },
    );
    out.gauge(
        "artemis_posture_objects_scanned",
        labels!(),
        findings.len() as f64,
    );
    for c in CONTROLS {
        out.gauge(
            "artemis_posture_control_info",
            labels!("control" => c.id, "title" => c.title, "severity" => c.severity.name()),
            1.0,
        );
    }
    for f in findings {
        let base = || {
            vec![
                ("namespace", f.namespace.clone()),
                ("workload", f.workload.clone()),
                ("workload_kind", f.kind.clone()),
            ]
        };
        let mut per: BTreeMap<Severity, usize> = BTreeMap::new();
        for id in &f.failed {
            let Some(c) = control(id) else { continue };
            *per.entry(c.severity).or_default() += 1;
            let mut l = base();
            l.push(("control", c.id.to_string()));
            l.push(("severity", c.severity.name().to_string()));
            out.gauge("artemis_posture_control_failed", l, 1.0);
        }
        for (sev, n) in per {
            out.gauge(
                format!("kubescape_controls_total_workload_{}", sev.name()),
                base(),
                n as f64,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_hardened_pod_passes_everything() {
        let spec = json!({
            "automountServiceAccountToken": false,
            "securityContext": {"runAsNonRoot": true, "seccompProfile": {"type": "RuntimeDefault"}},
            "containers": [{
                "name": "app", "image": "registry/app:1.2.3",
                "securityContext": {"allowPrivilegeEscalation": false, "readOnlyRootFilesystem": true, "capabilities": {"drop": ["ALL"]}},
                "resources": {"limits": {"memory": "128Mi"}},
                "readinessProbe": {"httpGet": {"path": "/", "port": 80}}
            }]
        });
        assert!(check_pod_spec("shop", &spec).is_empty());
    }

    #[test]
    fn a_default_pod_fails_the_usual_controls() {
        let spec = json!({"containers": [{"name": "app", "image": "nginx"}]});
        let failed = check_pod_spec("default", &spec);
        for id in [
            "AE-003", "AE-008", "AE-010", "AE-011", "AE-013", "AE-014", "AE-015", "AE-016",
            "AE-017", "AE-018",
        ] {
            assert!(failed.contains(&id), "{id} missing from {failed:?}");
        }
        assert!(!failed.contains(&"AE-001"));
    }

    #[test]
    fn host_access_is_told_apart() {
        let spec = json!({
            "hostPID": true,
            "volumes": [
                {"name": "sock", "hostPath": {"path": "/var/run/docker.sock"}},
                {"name": "logs", "hostPath": {"path": "/var/log"}},
                {"name": "etc", "hostPath": {"path": "/etc"}}
            ],
            "containers": [{
                "name": "a", "image": "x@sha256:abc",
                "securityContext": {"privileged": true, "capabilities": {"add": ["CAP_SYS_ADMIN"]}},
                "env": [{"name": "DB_PASSWORD", "value": "hunter2"}, {"name": "API_TOKEN", "valueFrom": {"secretKeyRef": {"name": "s", "key": "k"}}}],
                "volumeMounts": [{"name": "sock", "mountPath": "/s"}, {"name": "logs", "mountPath": "/l", "readOnly": true}, {"name": "etc", "mountPath": "/e"}]
            }]
        });
        let failed = check_pod_spec("ops", &spec);
        for id in [
            "AE-001", "AE-002", "AE-004", "AE-005", "AE-006", "AE-007", "AE-012",
        ] {
            assert!(failed.contains(&id), "{id} missing from {failed:?}");
        }
        assert!(!failed.contains(&"AE-011"), "a digest is a fixed image");
    }

    #[test]
    fn owned_pods_are_left_to_their_owner_and_skipped_namespaces_to_nobody() {
        let items = vec![
            json!({"metadata": {"name": "web-1", "namespace": "shop", "ownerReferences": [{"kind": "ReplicaSet"}]}, "spec": {"containers": []}}),
            json!({"metadata": {"name": "debug", "namespace": "shop"}, "spec": {"containers": []}}),
            json!({"metadata": {"name": "coredns", "namespace": "kube-system"}, "spec": {"containers": []}}),
        ];
        let found = check_workloads("Pod", &items, &["kube-system".into()]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].workload, "debug");
    }

    #[test]
    fn rbac_flags_only_what_a_person_or_app_is_bound_to() {
        let cluster_roles = vec![
            json!({"metadata": {"name": "ops-all"}, "rules": [{"verbs": ["*"], "resources": ["*"]}]}),
            json!({"metadata": {"name": "unused-all"}, "rules": [{"verbs": ["*"], "resources": ["*"]}]}),
            json!({"metadata": {"name": "system:controller:x"}, "rules": [{"verbs": ["*"], "resources": ["*"]}]}),
        ];
        let cluster_bindings = vec![
            json!({"metadata": {"name": "ops"}, "roleRef": {"kind": "ClusterRole", "name": "ops-all"}, "subjects": [{"kind": "User", "name": "alice"}]}),
            json!({"metadata": {"name": "admins"}, "roleRef": {"kind": "ClusterRole", "name": "cluster-admin"}, "subjects": [{"kind": "ServiceAccount", "name": "ci", "namespace": "build"}]}),
            json!({"metadata": {"name": "anon"}, "roleRef": {"kind": "ClusterRole", "name": "view"}, "subjects": [{"kind": "Group", "name": "system:unauthenticated"}]}),
        ];
        let roles = vec![
            json!({"metadata": {"name": "reader", "namespace": "shop"}, "rules": [{"verbs": ["get"], "resources": ["secrets"]}]}),
        ];
        let bindings = vec![
            json!({"metadata": {"name": "r", "namespace": "shop"}, "roleRef": {"kind": "Role", "name": "reader"}, "subjects": [{"kind": "ServiceAccount", "name": "app", "namespace": "shop"}]}),
        ];
        let found = check_rbac(&roles, &bindings, &cluster_roles, &cluster_bindings, &[]);
        let ids = |name: &str| {
            found
                .iter()
                .find(|f| f.workload == name)
                .map(|f| f.failed.clone())
                .unwrap_or_default()
        };
        assert_eq!(ids("ops-all"), vec!["AE-203", "AE-204"]);
        assert!(ids("unused-all").is_empty());
        assert_eq!(ids("admins"), vec!["AE-201"]);
        assert_eq!(ids("anon"), vec!["AE-202"]);
        assert_eq!(ids("reader"), vec!["AE-102"]);
        assert_eq!(
            found
                .iter()
                .find(|f| f.workload == "reader")
                .unwrap()
                .namespace,
            "shop"
        );
    }

    /// The default roles and bindings as an AKS 1.33 cluster made before
    /// Kubernetes 1.14 has them (unauthenticated on all three bindings).
    fn public_defaults() -> (Vec<Value>, Vec<Value>) {
        let roles = vec![
            json!({"metadata": {"name": "system:public-info-viewer"}, "rules": [
                {"nonResourceURLs": ["/healthz", "/livez", "/readyz", "/version", "/version/"], "verbs": ["get"]}]}),
            json!({"metadata": {"name": "system:discovery"}, "rules": [
                {"nonResourceURLs": ["/api", "/api/*", "/apis", "/apis/*", "/healthz", "/livez", "/openapi", "/openapi/*", "/readyz", "/version", "/version/"], "verbs": ["get"]}]}),
            json!({"metadata": {"name": "system:basic-user"}, "rules": [
                {"apiGroups": ["authorization.k8s.io"], "resources": ["selfsubjectaccessreviews", "selfsubjectrulesreviews"], "verbs": ["create"]},
                {"apiGroups": ["authentication.k8s.io"], "resources": ["selfsubjectreviews"], "verbs": ["create"]}]}),
        ];
        let everyone = json!([
            {"apiGroup": "rbac.authorization.k8s.io", "kind": "Group", "name": "system:authenticated"},
            {"apiGroup": "rbac.authorization.k8s.io", "kind": "Group", "name": "system:unauthenticated"}
        ]);
        let bindings = ["system:public-info-viewer", "system:discovery", "system:basic-user"]
            .iter()
            .map(|n| json!({"metadata": {"name": n}, "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": n}, "subjects": everyone}))
            .collect();
        (roles, bindings)
    }

    fn anonymous_bindings(roles: &[Value], bindings: &[Value]) -> Vec<String> {
        check_rbac(&[], &[], roles, bindings, &[])
            .into_iter()
            .filter(|f| f.failed.contains(&"AE-202"))
            .map(|f| f.workload)
            .collect()
    }

    #[test]
    fn kubernetes_default_public_bindings_are_quiet_while_unchanged() {
        let (roles, bindings) = public_defaults();
        assert!(anonymous_bindings(&roles, &bindings).is_empty());
        // A cluster from before 1.14 keeps the swagger URLs on discovery.
        let mut old = roles.clone();
        old[1] = json!({"metadata": {"name": "system:discovery"}, "rules": [
            {"nonResourceURLs": ["/healthz", "/version", "/version/", "/swaggerapi", "/swaggerapi/*", "/swagger.json", "/swagger-2.0.0.pb-v1", "/openapi", "/openapi/*", "/api", "/api/*", "/apis", "/apis/*"], "verbs": ["get"]}]});
        assert!(anonymous_bindings(&old, &bindings).is_empty());
    }

    #[test]
    fn a_widened_default_public_binding_is_still_reported() {
        let (roles, bindings) = public_defaults();
        let widened = |i: usize, rule: Value| {
            let mut r = roles.clone();
            r[i]["rules"].as_array_mut().unwrap().push(rule);
            anonymous_bindings(&r, &bindings)
        };
        assert_eq!(
            widened(
                0,
                json!({"apiGroups": [""], "resources": ["secrets"], "verbs": ["get"]})
            ),
            vec!["system:public-info-viewer"]
        );
        assert_eq!(
            widened(1, json!({"nonResourceURLs": ["*"], "verbs": ["get"]})),
            vec!["system:discovery"]
        );
        assert_eq!(
            widened(
                1,
                json!({"nonResourceURLs": ["/metrics"], "verbs": ["get"]})
            ),
            vec!["system:discovery"]
        );
        assert_eq!(
            widened(
                2,
                json!({"apiGroups": ["authorization.k8s.io"], "resources": ["selfsubjectaccessreviews"], "verbs": ["*"]})
            ),
            vec!["system:basic-user"]
        );
        assert_eq!(
            widened(
                2,
                json!({"apiGroups": ["*"], "resources": ["selfsubjectreviews"], "verbs": ["create"]})
            ),
            vec!["system:basic-user"]
        );
        // The name alone is not enough: bound elsewhere, or its role gone.
        let mut rebound = bindings.clone();
        rebound[1]["roleRef"]["name"] = json!("view");
        assert_eq!(
            anonymous_bindings(&roles, &rebound),
            vec!["system:discovery"]
        );
        assert_eq!(
            anonymous_bindings(&roles[..2], &bindings),
            vec!["system:basic-user"]
        );
        // Any other binding of the unauthenticated group stays reported.
        let other = vec![
            json!({"metadata": {"name": "public-view"}, "roleRef": {"kind": "ClusterRole", "name": "system:public-info-viewer"}, "subjects": [{"kind": "Group", "name": "system:unauthenticated"}]}),
        ];
        assert_eq!(anonymous_bindings(&roles, &other), vec!["public-view"]);
    }

    #[test]
    fn namespaces_without_policy_count_only_when_they_run_pods() {
        let ns = vec![
            json!({"metadata": {"name": "a"}}),
            json!({"metadata": {"name": "b"}}),
            json!({"metadata": {"name": "empty"}}),
        ];
        let np = vec![json!({"metadata": {"namespace": "b"}})];
        let pods = vec![
            json!({"metadata": {"namespace": "a"}}),
            json!({"metadata": {"namespace": "b"}}),
        ];
        let found = check_network_policies(&ns, &np, &pods, &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].namespace, "a");
    }

    #[test]
    fn emitted_series_match_what_the_page_reads() {
        let f = vec![Finding {
            namespace: "shop".into(),
            workload: "web".into(),
            kind: "Deployment".into(),
            failed: vec!["AE-001", "AE-003", "AE-010"],
        }];
        let mut out = Out::default();
        emit(&f, 1.0, true, &mut out);
        let crit = &out.families["kubescape_controls_total_workload_critical"].points;
        assert_eq!(crit.len(), 1);
        assert_eq!(
            out.families["kubescape_controls_total_workload_high"].points[0].1,
            1.0
        );
        assert_eq!(
            out.families["kubescape_controls_total_workload_medium"].points[0].1,
            1.0
        );
        assert_eq!(
            out.families["artemis_posture_control_failed"].points.len(),
            3
        );
        assert!(!out
            .families
            .contains_key("kubescape_controls_total_workload_low"));
    }

    #[test]
    fn slim_keeps_what_the_checks_read() {
        let raw = r#"{"metadata":{"name":"a","namespace":"n","ownerReferences":[{"kind":"ReplicaSet"}],
            "annotations":{"big":"x"},"managedFields":[{}]},"spec":{"containers":[]},"status":{"phase":"Running"},
            "roleRef":{"kind":"Role","name":"r"},"subjects":[{"name":"s"}]}"#;
        let v = serde_json::from_str::<Slim>(raw).unwrap().into_value();
        assert!(owned(&v));
        assert_eq!(str_of(&v, &["metadata", "namespace"]), "n");
        assert_eq!(str_of(&v, &["roleRef", "name"]), "r");
        assert!(v.get("status").is_none() && v["metadata"].get("annotations").is_none());
        assert!(v["spec"]["containers"].is_array() && v["subjects"].is_array());
    }

    #[test]
    fn control_ids_are_unique() {
        let mut ids: Vec<&str> = CONTROLS.iter().map(|c| c.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), CONTROLS.len());
    }
}
