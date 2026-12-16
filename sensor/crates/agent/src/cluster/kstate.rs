//! Kubernetes object state with kube-state-metrics v2.17's names, labels and
//! values, for the resources today's agent asks it for: pods, nodes,
//! namespaces, deployments, daemonsets, statefulsets, replicasets, jobs,
//! cronjobs, persistent volumes and claims, resource quotas, HPAs and pod
//! disruption budgets. Every series carries `component="kube-state-metrics"`.

use super::{cron, quantity};
use crate::model::{Labels, Out};
use serde_json::Value;

const COMPONENT: (&str, &str) = ("component", "kube-state-metrics");

fn s(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn n(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn ts(v: &Value) -> Option<f64> {
    v.as_str()
        .and_then(crate::logs::parse_time)
        .map(|ns| (ns / 1_000_000_000) as f64)
}

fn b(v: bool) -> f64 {
    if v {
        1.0
    } else {
        0.0
    }
}

/// kube-state-metrics turns characters Prometheus does not allow in a
/// resource name into underscores (`ephemeral-storage` → `ephemeral_storage`).
fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub struct Emit<'a> {
    out: &'a mut Out,
}

impl Emit<'_> {
    fn g(&mut self, name: &str, base: &Labels, extra: &[(&'static str, String)], v: f64) {
        let mut l = Vec::with_capacity(base.len() + extra.len() + 1);
        l.push((COMPONENT.0, COMPONENT.1.to_string()));
        l.extend(base.iter().cloned());
        l.extend(extra.iter().cloned());
        self.out.sample(name, l, v);
    }

    fn opt(&mut self, name: &str, base: &Labels, v: Option<f64>) {
        if let Some(v) = v {
            self.g(name, base, &[], v);
        }
    }

    /// The true/false/unknown triple kube-state-metrics writes per condition.
    fn condition(
        &mut self,
        name: &str,
        base: &Labels,
        extra: &[(&'static str, String)],
        status: &str,
    ) {
        for st in ["true", "false", "unknown"] {
            let mut e = extra.to_vec();
            e.push(("status", st.to_string()));
            self.g(name, base, &e, b(status.eq_ignore_ascii_case(st)));
        }
    }

    fn created(&mut self, name: &str, base: &Labels, meta: &Value) {
        self.opt(name, base, ts(&meta["creationTimestamp"]));
    }

    fn owners(&mut self, name: &str, base: &Labels, meta: &Value) {
        let owners = meta["ownerReferences"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if owners.is_empty() {
            self.g(name, base, &[], 1.0);
        }
        for o in owners {
            let ctl = o["controller"].as_bool().unwrap_or(false);
            self.g(
                name,
                base,
                &[
                    ("owner_kind", s(&o["kind"])),
                    ("owner_name", s(&o["name"])),
                    ("owner_is_controller", ctl.to_string()),
                ],
                1.0,
            );
        }
    }
}

fn lbl(pairs: &[(&'static str, &Value)]) -> Labels {
    pairs.iter().map(|(k, v)| (*k, s(v))).collect()
}

fn controller(meta: &Value) -> (String, String) {
    meta["ownerReferences"]
        .as_array()
        .and_then(|o| o.iter().find(|r| r["controller"].as_bool() == Some(true)))
        .map(|r| (s(&r["kind"]), s(&r["name"])))
        .unwrap_or_default()
}

// --- Pods ---

const POD_PHASES: [&str; 5] = ["Pending", "Succeeded", "Failed", "Running", "Unknown"];
const POD_REASONS: [&str; 5] = [
    "Evicted",
    "NodeAffinity",
    "NodeLost",
    "Shutdown",
    "UnexpectedAdmissionError",
];
const QOS: [&str; 3] = ["BestEffort", "Burstable", "Guaranteed"];

fn condition<'a>(status: &'a Value, kind: &str) -> Option<&'a Value> {
    status["conditions"]
        .as_array()?
        .iter()
        .find(|c| c["type"] == kind)
}

fn resources(e: &mut Emit, base: &Labels, container: &Value, node: &str, init: bool) {
    let prefix = if init {
        "kube_pod_init_container_resource_"
    } else {
        "kube_pod_container_resource_"
    };
    for kind in ["requests", "limits"] {
        let Some(m) = container["resources"][kind].as_object() else {
            continue;
        };
        for (res, q) in m {
            let Some(v) = q.as_str().and_then(quantity::parse) else {
                continue;
            };
            e.g(
                &format!("{prefix}{kind}"),
                base,
                &[
                    ("container", s(&container["name"])),
                    ("node", node.to_string()),
                    ("resource", sanitize(res)),
                    ("unit", quantity::unit(res).to_string()),
                ],
                v,
            );
        }
    }
}

fn container_status(e: &mut Emit, base: &Labels, cs: &Value, spec_image: &str, init: bool) {
    let p = if init {
        "kube_pod_init_container_"
    } else {
        "kube_pod_container_"
    };
    let c = s(&cs["name"]);
    let cl: Labels = base
        .iter()
        .cloned()
        .chain([("container", c.clone())])
        .collect();
    e.g(
        &format!("{p}info"),
        base,
        &[
            ("container", c.clone()),
            ("container_id", s(&cs["containerID"])),
            ("image", s(&cs["image"])),
            ("image_id", s(&cs["imageID"])),
            ("image_spec", spec_image.to_string()),
        ],
        1.0,
    );
    let state = &cs["state"];
    e.g(
        &format!("{p}status_waiting"),
        &cl,
        &[],
        b(state["waiting"].is_object()),
    );
    if let Some(r) = state["waiting"]["reason"]
        .as_str()
        .filter(|r| !r.is_empty())
    {
        e.g(
            &format!("{p}status_waiting_reason"),
            &cl,
            &[("reason", r.to_string())],
            1.0,
        );
    }
    e.g(
        &format!("{p}status_running"),
        &cl,
        &[],
        b(state["running"].is_object()),
    );
    e.g(
        &format!("{p}status_terminated"),
        &cl,
        &[],
        b(state["terminated"].is_object()),
    );
    if let Some(r) = state["terminated"]["reason"]
        .as_str()
        .filter(|r| !r.is_empty())
    {
        e.g(
            &format!("{p}status_terminated_reason"),
            &cl,
            &[("reason", r.to_string())],
            1.0,
        );
    }
    e.g(
        &format!("{p}status_ready"),
        &cl,
        &[],
        b(cs["ready"].as_bool().unwrap_or(false)),
    );
    e.g(
        &format!("{p}status_restarts_total"),
        &cl,
        &[],
        n(&cs["restartCount"]).unwrap_or(0.0),
    );
    if init {
        return;
    }
    let started =
        ts(&state["running"]["startedAt"]).or_else(|| ts(&state["terminated"]["startedAt"]));
    e.opt("kube_pod_container_state_started", &cl, started);
    let last = &cs["lastState"]["terminated"];
    if last.is_object() {
        e.g(
            "kube_pod_container_status_last_terminated_reason",
            &cl,
            &[("reason", s(&last["reason"]))],
            1.0,
        );
        e.opt(
            "kube_pod_container_status_last_terminated_exitcode",
            &cl,
            n(&last["exitCode"]),
        );
        // A missing finishedAt is Go's zero time in kube-state-metrics.
        e.g(
            "kube_pod_container_status_last_terminated_timestamp",
            &cl,
            &[],
            ts(&last["finishedAt"]).unwrap_or(-62_135_596_800.0),
        );
    }
}

pub fn pod(e: &mut Emit, p: &Value) {
    let (meta, spec, status) = (&p["metadata"], &p["spec"], &p["status"]);
    let base = lbl(&[
        ("namespace", &meta["namespace"]),
        ("pod", &meta["name"]),
        ("uid", &meta["uid"]),
    ]);
    let node = s(&spec["nodeName"]);
    let (ck, cn) = controller(meta);
    e.g(
        "kube_pod_info",
        &base,
        &[
            ("created_by_kind", ck),
            ("created_by_name", cn),
            ("host_ip", s(&status["hostIP"])),
            (
                "host_network",
                spec["hostNetwork"].as_bool().unwrap_or(false).to_string(),
            ),
            ("node", node.clone()),
            ("pod_ip", s(&status["podIP"])),
            ("priority_class", s(&spec["priorityClassName"])),
        ],
        1.0,
    );
    for ip in status["podIPs"].as_array().into_iter().flatten() {
        let ip = s(&ip["ip"]);
        let family = if ip.contains(':') { "6" } else { "4" };
        e.g(
            "kube_pod_ips",
            &base,
            &[("ip", ip), ("ip_family", family.into())],
            1.0,
        );
    }
    e.owners("kube_pod_owner", &base, meta);
    e.created("kube_pod_created", &base, meta);
    e.opt(
        "kube_pod_deletion_timestamp",
        &base,
        ts(&meta["deletionTimestamp"]),
    );
    e.opt("kube_pod_start_time", &base, ts(&status["startTime"]));
    e.g(
        "kube_pod_restart_policy",
        &base,
        &[("type", s(&spec["restartPolicy"]))],
        1.0,
    );
    e.g(
        "kube_pod_scheduler",
        &base,
        &[("name", s(&spec["schedulerName"]))],
        1.0,
    );
    e.g(
        "kube_pod_service_account",
        &base,
        &[("service_account", s(&spec["serviceAccountName"]))],
        1.0,
    );
    let phase = s(&status["phase"]);
    if !phase.is_empty() {
        for ph in POD_PHASES {
            e.g(
                "kube_pod_status_phase",
                &base,
                &[("phase", ph.into())],
                b(phase == ph),
            );
        }
    }
    let reason = s(&status["reason"]);
    for r in POD_REASONS {
        e.g(
            "kube_pod_status_reason",
            &base,
            &[("reason", r.into())],
            b(reason == r),
        );
    }
    if let Some(q) = status["qosClass"].as_str() {
        for c in QOS {
            e.g(
                "kube_pod_status_qos_class",
                &base,
                &[("qos_class", c.into())],
                b(q == c),
            );
        }
    }
    for (kind, metric, time_metric) in [
        (
            "Ready",
            Some("kube_pod_status_ready"),
            Some("kube_pod_status_ready_time"),
        ),
        (
            "PodScheduled",
            Some("kube_pod_status_scheduled"),
            Some("kube_pod_status_scheduled_time"),
        ),
        (
            "Initialized",
            None,
            Some("kube_pod_status_initialized_time"),
        ),
        (
            "ContainersReady",
            None,
            Some("kube_pod_status_container_ready_time"),
        ),
    ] {
        let Some(c) = condition(status, kind) else {
            continue;
        };
        let st = s(&c["status"]);
        if let Some(m) = metric {
            for v in ["true", "false", "unknown"] {
                e.g(
                    m,
                    &base,
                    &[("condition", v.into())],
                    b(st.eq_ignore_ascii_case(v)),
                );
            }
        }
        if let (Some(m), "True") = (time_metric, st.as_str()) {
            e.opt(m, &base, ts(&c["lastTransitionTime"]));
        }
        if kind == "PodScheduled" && st == "False" {
            if c["reason"] == "Unschedulable" {
                e.g("kube_pod_status_unschedulable", &base, &[], 1.0);
            }
            e.opt(
                "kube_pod_status_unscheduled_time",
                &base,
                ts(&c["lastTransitionTime"]),
            );
        }
    }
    for t in spec["tolerations"].as_array().into_iter().flatten() {
        e.g(
            "kube_pod_tolerations",
            &base,
            &[
                ("key", s(&t["key"])),
                ("operator", s(&t["operator"])),
                ("effect", s(&t["effect"])),
                ("toleration_seconds", s(&t["tolerationSeconds"])),
                ("value", s(&t["value"])),
            ],
            1.0,
        );
    }
    for v in spec["volumes"].as_array().into_iter().flatten() {
        let claim = &v["persistentVolumeClaim"];
        if claim.is_object() {
            let l = [
                ("persistentvolumeclaim", s(&claim["claimName"])),
                ("volume", s(&v["name"])),
            ];
            e.g(
                "kube_pod_spec_volumes_persistentvolumeclaims_info",
                &base,
                &l,
                1.0,
            );
            e.g(
                "kube_pod_spec_volumes_persistentvolumeclaims_readonly",
                &base,
                &l,
                b(claim["readOnly"].as_bool().unwrap_or(false)),
            );
        }
    }
    let spec_image = |list: &str, name: &Value| -> String {
        spec[list]
            .as_array()
            .and_then(|cs| cs.iter().find(|c| &c["name"] == name))
            .map(|c| s(&c["image"]))
            .unwrap_or_default()
    };
    for c in spec["containers"].as_array().into_iter().flatten() {
        resources(e, &base, c, &node, false);
    }
    for c in spec["initContainers"].as_array().into_iter().flatten() {
        resources(e, &base, c, &node, true);
    }
    let mut all_done = true;
    let mut finished: Option<f64> = None;
    for cs in status["containerStatuses"].as_array().into_iter().flatten() {
        container_status(e, &base, cs, &spec_image("containers", &cs["name"]), false);
        match ts(&cs["state"]["terminated"]["finishedAt"]) {
            Some(t) => finished = Some(finished.map_or(t, |f: f64| f.max(t))),
            None => all_done = false,
        }
    }
    for cs in status["initContainerStatuses"]
        .as_array()
        .into_iter()
        .flatten()
    {
        container_status(
            e,
            &base,
            cs,
            &spec_image("initContainers", &cs["name"]),
            true,
        );
    }
    if all_done {
        e.opt("kube_pod_completion_time", &base, finished);
    }
}

// --- Workloads ---

/// maxSurge/maxUnavailable as absolute numbers: a percentage of the desired
/// replicas, surge rounded up and unavailable down, as the controller does.
fn int_or_percent(v: &Value, replicas: f64, round_up: bool) -> Option<f64> {
    match v {
        Value::Number(_) => n(v),
        Value::String(p) => {
            let pct: f64 = p.strip_suffix('%')?.parse().ok()?;
            let x = pct * replicas / 100.0;
            Some(if round_up { x.ceil() } else { x.floor() })
        }
        _ => None,
    }
}

pub fn deployment(e: &mut Emit, d: &Value) {
    let (meta, spec, st) = (&d["metadata"], &d["spec"], &d["status"]);
    let base = lbl(&[
        ("namespace", &meta["namespace"]),
        ("deployment", &meta["name"]),
    ]);
    e.created("kube_deployment_created", &base, meta);
    e.opt(
        "kube_deployment_metadata_generation",
        &base,
        n(&meta["generation"]),
    );
    e.g(
        "kube_deployment_spec_paused",
        &base,
        &[],
        b(spec["paused"].as_bool().unwrap_or(false)),
    );
    let replicas = n(&spec["replicas"]).unwrap_or(1.0);
    e.g("kube_deployment_spec_replicas", &base, &[], replicas);
    let ru = &spec["strategy"]["rollingUpdate"];
    if ru.is_object() {
        e.opt(
            "kube_deployment_spec_strategy_rollingupdate_max_surge",
            &base,
            int_or_percent(&ru["maxSurge"], replicas, true),
        );
        e.opt(
            "kube_deployment_spec_strategy_rollingupdate_max_unavailable",
            &base,
            int_or_percent(&ru["maxUnavailable"], replicas, false),
        );
    }
    for c in st["conditions"].as_array().into_iter().flatten() {
        e.condition(
            "kube_deployment_status_condition",
            &base,
            &[("condition", s(&c["type"])), ("reason", s(&c["reason"]))],
            &s(&c["status"]),
        );
    }
    e.g(
        "kube_deployment_status_observed_generation",
        &base,
        &[],
        n(&st["observedGeneration"]).unwrap_or(0.0),
    );
    for (field, metric) in [
        ("replicas", "kube_deployment_status_replicas"),
        (
            "availableReplicas",
            "kube_deployment_status_replicas_available",
        ),
        ("readyReplicas", "kube_deployment_status_replicas_ready"),
        (
            "unavailableReplicas",
            "kube_deployment_status_replicas_unavailable",
        ),
        ("updatedReplicas", "kube_deployment_status_replicas_updated"),
    ] {
        e.g(metric, &base, &[], n(&st[field]).unwrap_or(0.0));
    }
}

pub fn replicaset(e: &mut Emit, r: &Value) {
    let (meta, spec, st) = (&r["metadata"], &r["spec"], &r["status"]);
    let base = lbl(&[
        ("namespace", &meta["namespace"]),
        ("replicaset", &meta["name"]),
    ]);
    e.created("kube_replicaset_created", &base, meta);
    e.opt(
        "kube_replicaset_metadata_generation",
        &base,
        n(&meta["generation"]),
    );
    e.owners("kube_replicaset_owner", &base, meta);
    e.opt("kube_replicaset_spec_replicas", &base, n(&spec["replicas"]));
    for (field, metric) in [
        (
            "fullyLabeledReplicas",
            "kube_replicaset_status_fully_labeled_replicas",
        ),
        (
            "observedGeneration",
            "kube_replicaset_status_observed_generation",
        ),
        ("readyReplicas", "kube_replicaset_status_ready_replicas"),
        ("replicas", "kube_replicaset_status_replicas"),
    ] {
        e.g(metric, &base, &[], n(&st[field]).unwrap_or(0.0));
    }
}

pub fn statefulset(e: &mut Emit, x: &Value) {
    let (meta, spec, st) = (&x["metadata"], &x["spec"], &x["status"]);
    let base = lbl(&[
        ("namespace", &meta["namespace"]),
        ("statefulset", &meta["name"]),
    ]);
    e.created("kube_statefulset_created", &base, meta);
    e.opt(
        "kube_statefulset_metadata_generation",
        &base,
        n(&meta["generation"]),
    );
    let pol = &spec["persistentVolumeClaimRetentionPolicy"];
    if pol.is_object() {
        e.g(
            "kube_statefulset_persistentvolumeclaim_retention_policy",
            &base,
            &[
                ("when_deleted", s(&pol["whenDeleted"])),
                ("when_scaled", s(&pol["whenScaled"])),
            ],
            1.0,
        );
    }
    e.opt("kube_statefulset_replicas", &base, n(&spec["replicas"]));
    for (field, metric) in [
        (
            "observedGeneration",
            "kube_statefulset_status_observed_generation",
        ),
        ("replicas", "kube_statefulset_status_replicas"),
        (
            "availableReplicas",
            "kube_statefulset_status_replicas_available",
        ),
        (
            "currentReplicas",
            "kube_statefulset_status_replicas_current",
        ),
        ("readyReplicas", "kube_statefulset_status_replicas_ready"),
        (
            "updatedReplicas",
            "kube_statefulset_status_replicas_updated",
        ),
    ] {
        e.g(metric, &base, &[], n(&st[field]).unwrap_or(0.0));
    }
    if let Some(r) = st["currentRevision"].as_str() {
        e.g(
            "kube_statefulset_status_current_revision",
            &base,
            &[("revision", r.into())],
            1.0,
        );
    }
    if let Some(r) = st["updateRevision"].as_str() {
        e.g(
            "kube_statefulset_status_update_revision",
            &base,
            &[("revision", r.into())],
            1.0,
        );
    }
}

pub fn daemonset(e: &mut Emit, x: &Value) {
    let (meta, st) = (&x["metadata"], &x["status"]);
    let base = lbl(&[
        ("namespace", &meta["namespace"]),
        ("daemonset", &meta["name"]),
    ]);
    e.created("kube_daemonset_created", &base, meta);
    e.opt(
        "kube_daemonset_metadata_generation",
        &base,
        n(&meta["generation"]),
    );
    for (field, metric) in [
        (
            "currentNumberScheduled",
            "kube_daemonset_status_current_number_scheduled",
        ),
        (
            "desiredNumberScheduled",
            "kube_daemonset_status_desired_number_scheduled",
        ),
        ("numberAvailable", "kube_daemonset_status_number_available"),
        (
            "numberMisscheduled",
            "kube_daemonset_status_number_misscheduled",
        ),
        ("numberReady", "kube_daemonset_status_number_ready"),
        (
            "numberUnavailable",
            "kube_daemonset_status_number_unavailable",
        ),
        (
            "observedGeneration",
            "kube_daemonset_status_observed_generation",
        ),
        (
            "updatedNumberScheduled",
            "kube_daemonset_status_updated_number_scheduled",
        ),
    ] {
        e.g(metric, &base, &[], n(&st[field]).unwrap_or(0.0));
    }
}

const JOB_FAILURE_REASONS: [&str; 3] = ["BackoffLimitExceeded", "DeadlineExceeded", "Evicted"];

pub fn job(e: &mut Emit, j: &Value) {
    let (meta, spec, st) = (&j["metadata"], &j["spec"], &j["status"]);
    let base = lbl(&[
        ("namespace", &meta["namespace"]),
        ("job_name", &meta["name"]),
    ]);
    e.created("kube_job_created", &base, meta);
    e.g("kube_job_info", &base, &[], 1.0);
    e.owners("kube_job_owner", &base, meta);
    e.opt(
        "kube_job_spec_active_deadline_seconds",
        &base,
        n(&spec["activeDeadlineSeconds"]),
    );
    e.opt("kube_job_spec_completions", &base, n(&spec["completions"]));
    e.opt("kube_job_spec_parallelism", &base, n(&spec["parallelism"]));
    if let Some(sus) = spec["suspend"].as_bool() {
        e.g("kube_job_status_suspended", &base, &[], b(sus));
    }
    e.g(
        "kube_job_status_active",
        &base,
        &[],
        n(&st["active"]).unwrap_or(0.0),
    );
    e.g(
        "kube_job_status_succeeded",
        &base,
        &[],
        n(&st["succeeded"]).unwrap_or(0.0),
    );
    e.opt("kube_job_status_start_time", &base, ts(&st["startTime"]));
    e.opt(
        "kube_job_status_completion_time",
        &base,
        ts(&st["completionTime"]),
    );
    let failed = n(&st["failed"]).unwrap_or(0.0);
    let failed_reason = st["conditions"]
        .as_array()
        .and_then(|cs| {
            cs.iter()
                .find(|c| c["type"] == "Failed" && c["status"] == "True")
        })
        .map(|c| s(&c["reason"]));
    match failed_reason {
        Some(reason) if failed > 0.0 => {
            for r in JOB_FAILURE_REASONS {
                e.g(
                    "kube_job_status_failed",
                    &base,
                    &[("reason", r.into())],
                    b(reason == r),
                );
            }
        }
        _ => e.g("kube_job_status_failed", &base, &[], failed),
    }
    for c in st["conditions"].as_array().into_iter().flatten() {
        let metric = match c["type"].as_str() {
            Some("Complete") => "kube_job_complete",
            Some("Failed") => "kube_job_failed",
            _ => continue,
        };
        let status = s(&c["status"]);
        for v in ["true", "false", "unknown"] {
            e.g(
                metric,
                &base,
                &[("condition", v.into())],
                b(status.eq_ignore_ascii_case(v)),
            );
        }
    }
}

pub fn cronjob(e: &mut Emit, c: &Value) {
    let (meta, spec, st) = (&c["metadata"], &c["spec"], &c["status"]);
    let base = lbl(&[
        ("namespace", &meta["namespace"]),
        ("cronjob", &meta["name"]),
    ]);
    e.created("kube_cronjob_created", &base, meta);
    let tz = spec["timeZone"].as_str().unwrap_or("local").to_string();
    e.g(
        "kube_cronjob_info",
        &base,
        &[
            ("concurrency_policy", s(&spec["concurrencyPolicy"])),
            ("schedule", s(&spec["schedule"])),
            ("timezone", tz),
        ],
        1.0,
    );
    e.opt(
        "kube_cronjob_metadata_resource_version",
        &base,
        n(&meta["resourceVersion"]),
    );
    e.opt(
        "kube_cronjob_spec_failed_job_history_limit",
        &base,
        n(&spec["failedJobsHistoryLimit"]),
    );
    e.opt(
        "kube_cronjob_spec_successful_job_history_limit",
        &base,
        n(&spec["successfulJobsHistoryLimit"]),
    );
    let suspended = spec["suspend"].as_bool().unwrap_or(false);
    e.g("kube_cronjob_spec_suspend", &base, &[], b(suspended));
    e.g(
        "kube_cronjob_status_active",
        &base,
        &[],
        st["active"].as_array().map_or(0.0, |a| a.len() as f64),
    );
    let last = ts(&st["lastScheduleTime"]);
    e.opt("kube_cronjob_status_last_schedule_time", &base, last);
    e.opt(
        "kube_cronjob_status_last_successful_time",
        &base,
        ts(&st["lastSuccessfulTime"]),
    );
    if !suspended {
        let from = last.or_else(|| ts(&meta["creationTimestamp"]));
        if let (Some(from), Some(sched)) = (from, spec["schedule"].as_str().and_then(cron::parse)) {
            e.opt(
                "kube_cronjob_next_schedule_time",
                &base,
                sched.next(from as i64).map(|t| t as f64),
            );
        }
    }
}

pub fn hpa(e: &mut Emit, h: &Value) {
    let (meta, spec, st) = (&h["metadata"], &h["spec"], &h["status"]);
    let base = lbl(&[
        ("namespace", &meta["namespace"]),
        ("horizontalpodautoscaler", &meta["name"]),
    ]);
    let target = &spec["scaleTargetRef"];
    e.g(
        "kube_horizontalpodautoscaler_info",
        &base,
        &[
            ("scaletargetref_api_version", s(&target["apiVersion"])),
            ("scaletargetref_kind", s(&target["kind"])),
            ("scaletargetref_name", s(&target["name"])),
        ],
        1.0,
    );
    e.opt(
        "kube_horizontalpodautoscaler_metadata_generation",
        &base,
        n(&meta["generation"]),
    );
    e.opt(
        "kube_horizontalpodautoscaler_spec_max_replicas",
        &base,
        n(&spec["maxReplicas"]),
    );
    e.opt(
        "kube_horizontalpodautoscaler_spec_min_replicas",
        &base,
        n(&spec["minReplicas"]),
    );
    e.opt(
        "kube_horizontalpodautoscaler_status_current_replicas",
        &base,
        n(&st["currentReplicas"]),
    );
    e.opt(
        "kube_horizontalpodautoscaler_status_desired_replicas",
        &base,
        n(&st["desiredReplicas"]),
    );
    for c in st["conditions"].as_array().into_iter().flatten() {
        e.condition(
            "kube_horizontalpodautoscaler_status_condition",
            &base,
            &[("condition", s(&c["type"]))],
            &s(&c["status"]),
        );
    }
}

pub fn pdb(e: &mut Emit, p: &Value) {
    let (meta, st) = (&p["metadata"], &p["status"]);
    let base = lbl(&[
        ("namespace", &meta["namespace"]),
        ("poddisruptionbudget", &meta["name"]),
    ]);
    e.created("kube_poddisruptionbudget_created", &base, meta);
    for (field, metric) in [
        (
            "currentHealthy",
            "kube_poddisruptionbudget_status_current_healthy",
        ),
        (
            "desiredHealthy",
            "kube_poddisruptionbudget_status_desired_healthy",
        ),
        (
            "expectedPods",
            "kube_poddisruptionbudget_status_expected_pods",
        ),
        (
            "observedGeneration",
            "kube_poddisruptionbudget_status_observed_generation",
        ),
        (
            "disruptionsAllowed",
            "kube_poddisruptionbudget_status_pod_disruptions_allowed",
        ),
    ] {
        e.g(metric, &base, &[], n(&st[field]).unwrap_or(0.0));
    }
}

// --- Cluster-scoped and storage ---

pub fn node(e: &mut Emit, x: &Value) {
    let (meta, spec, st) = (&x["metadata"], &x["spec"], &x["status"]);
    let base = lbl(&[("node", &meta["name"])]);
    let info = &st["nodeInfo"];
    let internal_ip = st["addresses"]
        .as_array()
        .and_then(|a| a.iter().find(|a| a["type"] == "InternalIP"))
        .map(|a| s(&a["address"]))
        .unwrap_or_default();
    e.created("kube_node_created", &base, meta);
    e.g(
        "kube_node_info",
        &base,
        &[
            (
                "container_runtime_version",
                s(&info["containerRuntimeVersion"]),
            ),
            ("internal_ip", internal_ip),
            ("kernel_version", s(&info["kernelVersion"])),
            ("kubelet_version", s(&info["kubeletVersion"])),
            // kube-state-metrics reports the deprecated field as such.
            ("kubeproxy_version", "deprecated".to_string()),
            ("os_image", s(&info["osImage"])),
            ("pod_cidr", s(&spec["podCIDR"])),
            ("provider_id", s(&spec["providerID"])),
            ("system_uuid", s(&info["systemUUID"])),
        ],
        1.0,
    );
    if let Some(labels) = meta["labels"].as_object() {
        for k in labels.keys() {
            if let Some(role) = k
                .strip_prefix("node-role.kubernetes.io/")
                .filter(|r| !r.is_empty())
            {
                e.g("kube_node_role", &base, &[("role", role.into())], 1.0);
            }
        }
    }
    e.g(
        "kube_node_spec_unschedulable",
        &base,
        &[],
        b(spec["unschedulable"].as_bool().unwrap_or(false)),
    );
    for a in st["addresses"].as_array().into_iter().flatten() {
        e.g(
            "kube_node_status_addresses",
            &base,
            &[("address", s(&a["address"])), ("type", s(&a["type"]))],
            1.0,
        );
    }
    for (field, metric) in [
        ("allocatable", "kube_node_status_allocatable"),
        ("capacity", "kube_node_status_capacity"),
    ] {
        for (res, q) in st[field].as_object().into_iter().flatten() {
            if let Some(v) = q.as_str().and_then(quantity::parse) {
                e.g(
                    metric,
                    &base,
                    &[
                        ("resource", sanitize(res)),
                        ("unit", quantity::unit(res).into()),
                    ],
                    v,
                );
            }
        }
    }
    for c in st["conditions"].as_array().into_iter().flatten() {
        e.condition(
            "kube_node_status_condition",
            &base,
            &[("condition", s(&c["type"]))],
            &s(&c["status"]),
        );
    }
}

pub fn namespace(e: &mut Emit, x: &Value) {
    let (meta, st) = (&x["metadata"], &x["status"]);
    let base = lbl(&[("namespace", &meta["name"])]);
    e.created("kube_namespace_created", &base, meta);
    let phase = s(&st["phase"]);
    for p in ["Active", "Terminating"] {
        e.g(
            "kube_namespace_status_phase",
            &base,
            &[("phase", p.into())],
            b(phase == p),
        );
    }
    for c in st["conditions"].as_array().into_iter().flatten() {
        e.condition(
            "kube_namespace_status_condition",
            &base,
            &[("condition", s(&c["type"]))],
            &s(&c["status"]),
        );
    }
}

pub fn pv(e: &mut Emit, x: &Value) {
    let (meta, spec, st) = (&x["metadata"], &x["spec"], &x["status"]);
    let base = lbl(&[("persistentvolume", &meta["name"])]);
    e.opt(
        "kube_persistentvolume_capacity_bytes",
        &base,
        spec["capacity"]["storage"]
            .as_str()
            .and_then(quantity::parse),
    );
    let claim = &spec["claimRef"];
    if claim.is_object() {
        e.g(
            "kube_persistentvolume_claim_ref",
            &base,
            &[
                ("claim_namespace", s(&claim["namespace"])),
                ("name", s(&claim["name"])),
            ],
            1.0,
        );
    }
    e.created("kube_persistentvolume_created", &base, meta);
    e.g(
        "kube_persistentvolume_info",
        &base,
        &[
            ("csi_driver", s(&spec["csi"]["driver"])),
            ("csi_volume_handle", s(&spec["csi"]["volumeHandle"])),
            ("host_path", s(&spec["hostPath"]["path"])),
            ("local_path", s(&spec["local"]["path"])),
            ("reclaim_policy", s(&spec["persistentVolumeReclaimPolicy"])),
            ("storageclass", s(&spec["storageClassName"])),
        ],
        1.0,
    );
    let phase = s(&st["phase"]);
    for p in ["Pending", "Available", "Bound", "Released", "Failed"] {
        e.g(
            "kube_persistentvolume_status_phase",
            &base,
            &[("phase", p.into())],
            b(phase == p),
        );
    }
    e.g(
        "kube_persistentvolume_volume_mode",
        &base,
        &[("volumemode", s(&spec["volumeMode"]))],
        1.0,
    );
}

pub fn pvc(e: &mut Emit, x: &Value) {
    let (meta, spec, st) = (&x["metadata"], &x["spec"], &x["status"]);
    let base = lbl(&[
        ("namespace", &meta["namespace"]),
        ("persistentvolumeclaim", &meta["name"]),
    ]);
    for m in spec["accessModes"].as_array().into_iter().flatten() {
        e.g(
            "kube_persistentvolumeclaim_access_mode",
            &base,
            &[("access_mode", s(m))],
            1.0,
        );
    }
    e.created("kube_persistentvolumeclaim_created", &base, meta);
    e.g(
        "kube_persistentvolumeclaim_info",
        &base,
        &[
            ("storageclass", s(&spec["storageClassName"])),
            ("volumemode", s(&spec["volumeMode"])),
            ("volumename", s(&spec["volumeName"])),
        ],
        1.0,
    );
    e.opt(
        "kube_persistentvolumeclaim_resource_requests_storage_bytes",
        &base,
        spec["resources"]["requests"]["storage"]
            .as_str()
            .and_then(quantity::parse),
    );
    let phase = s(&st["phase"]);
    for p in ["Lost", "Bound", "Pending"] {
        e.g(
            "kube_persistentvolumeclaim_status_phase",
            &base,
            &[("phase", p.into())],
            b(phase == p),
        );
    }
}

pub fn resourcequota(e: &mut Emit, x: &Value) {
    let (meta, st) = (&x["metadata"], &x["status"]);
    let base = lbl(&[
        ("namespace", &meta["namespace"]),
        ("resourcequota", &meta["name"]),
    ]);
    e.created("kube_resourcequota_created", &base, meta);
    for (field, kind) in [("hard", "hard"), ("used", "used")] {
        for (res, q) in st[field].as_object().into_iter().flatten() {
            if let Some(v) = q.as_str().and_then(quantity::parse) {
                e.g(
                    "kube_resourcequota",
                    &base,
                    &[("resource", res.clone()), ("type", kind.into())],
                    v,
                );
            }
        }
    }
}

/// The API paths listed, and the function for each item.
pub type Handler = fn(&mut Emit, &Value);

pub const RESOURCES: &[(&str, Handler)] = &[
    ("/api/v1/pods", pod),
    ("/api/v1/nodes", node),
    ("/api/v1/namespaces", namespace),
    ("/api/v1/persistentvolumes", pv),
    ("/api/v1/persistentvolumeclaims", pvc),
    ("/api/v1/resourcequotas", resourcequota),
    ("/apis/apps/v1/deployments", deployment),
    ("/apis/apps/v1/daemonsets", daemonset),
    ("/apis/apps/v1/statefulsets", statefulset),
    ("/apis/apps/v1/replicasets", replicaset),
    ("/apis/batch/v1/jobs", job),
    ("/apis/batch/v1/cronjobs", cronjob),
    ("/apis/autoscaling/v2/horizontalpodautoscalers", hpa),
    ("/apis/policy/v1/poddisruptionbudgets", pdb),
];

pub fn emit_all(out: &mut Out, handler: Handler, items: &[Value]) {
    let mut e = Emit { out };
    for item in items {
        handler(&mut e, item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn get<'a>(out: &'a Out, name: &str) -> &'a [(Labels, f64)] {
        out.families
            .get(name)
            .map(|f| f.points.as_slice())
            .unwrap_or(&[])
    }

    fn has(l: &Labels, k: &str, v: &str) -> bool {
        l.iter().any(|(a, b)| *a == k && b == v)
    }

    #[test]
    fn a_pod_gives_kube_state_metrics_series() {
        let p = json!({
            "metadata": {"namespace": "app", "name": "api-1", "uid": "u1", "creationTimestamp": "2026-10-26T00:00:00Z",
                "ownerReferences": [{"kind": "ReplicaSet", "name": "api-7d", "controller": true}]},
            "spec": {"nodeName": "n1", "restartPolicy": "Always", "schedulerName": "default-scheduler", "serviceAccountName": "default",
                "containers": [{"name": "app", "image": "app:1", "resources": {"requests": {"cpu": "250m", "memory": "64Mi", "ephemeral-storage": "1Gi"}}}],
                "tolerations": [{"key": "k", "operator": "Exists", "effect": "NoExecute", "tolerationSeconds": 300}]},
            "status": {"phase": "Running", "qosClass": "Burstable", "podIP": "10.0.0.2", "hostIP": "10.1.0.1", "podIPs": [{"ip": "10.0.0.2"}],
                "conditions": [{"type": "Ready", "status": "True", "lastTransitionTime": "2026-10-26T00:01:00Z"}],
                "containerStatuses": [{"name": "app", "ready": true, "restartCount": 2, "image": "app:1", "imageID": "sha", "containerID": "containerd://c1",
                    "state": {"running": {"startedAt": "2026-10-26T00:00:30Z"}},
                    "lastState": {"terminated": {"reason": "OOMKilled", "exitCode": 137, "finishedAt": "2026-10-26T00:00:20Z"}}}]}
        });
        let mut out = Out::default();
        emit_all(&mut out, pod, &[p]);
        let info = &get(&out, "kube_pod_info")[0].0;
        assert!(
            has(info, "created_by_kind", "ReplicaSet")
                && has(info, "component", "kube-state-metrics")
        );
        assert_eq!(
            get(&out, "kube_pod_status_phase")
                .iter()
                .filter(|(_, v)| *v == 1.0)
                .count(),
            1
        );
        assert_eq!(get(&out, "kube_pod_status_reason").len(), 5);
        let req = get(&out, "kube_pod_container_resource_requests");
        assert!(req
            .iter()
            .any(|(l, v)| has(l, "resource", "cpu") && has(l, "unit", "core") && *v == 0.25));
        assert!(req
            .iter()
            .any(|(l, _)| has(l, "resource", "ephemeral_storage")));
        assert_eq!(
            get(&out, "kube_pod_container_status_restarts_total")[0].1,
            2.0
        );
        assert!(has(
            &get(&out, "kube_pod_container_status_last_terminated_reason")[0].0,
            "reason",
            "OOMKilled"
        ));
        assert_eq!(get(&out, "kube_pod_status_ready").len(), 3);
        assert_eq!(
            get(&out, "kube_pod_status_ready_time")[0].1,
            1_792_972_860.0
        ); // 2026-10-26T00:01:00Z
        assert!(get(&out, "kube_pod_completion_time").is_empty());
    }

    #[test]
    fn job_failures_carry_a_reason_only_when_failed() {
        let ok = json!({"metadata": {"namespace": "n", "name": "j"}, "spec": {}, "status": {"failed": 0}});
        let failed = json!({"metadata": {"namespace": "n", "name": "k"}, "spec": {}, "status": {"failed": 3,
            "conditions": [{"type": "Failed", "status": "True", "reason": "BackoffLimitExceeded"}]}});
        let mut out = Out::default();
        emit_all(&mut out, job, &[ok, failed]);
        let f = get(&out, "kube_job_status_failed");
        assert_eq!(f.len(), 4);
        assert!(f
            .iter()
            .any(|(l, v)| has(l, "reason", "BackoffLimitExceeded") && *v == 1.0));
        assert_eq!(get(&out, "kube_job_failed").len(), 3);
    }

    #[test]
    fn deployment_surge_percentages_are_absolute() {
        let d = json!({"metadata": {"namespace": "n", "name": "d"}, "spec": {"replicas": 3,
            "strategy": {"rollingUpdate": {"maxSurge": "25%", "maxUnavailable": "25%"}}}, "status": {}});
        let mut out = Out::default();
        emit_all(&mut out, deployment, &[d]);
        assert_eq!(
            get(
                &out,
                "kube_deployment_spec_strategy_rollingupdate_max_surge"
            )[0]
            .1,
            1.0
        );
        assert_eq!(
            get(
                &out,
                "kube_deployment_spec_strategy_rollingupdate_max_unavailable"
            )[0]
            .1,
            0.0
        );
    }

    #[test]
    fn cronjob_next_schedule_is_skipped_when_suspended() {
        let c = |suspend: bool| {
            json!({"metadata": {"namespace": "n", "name": "c", "resourceVersion": "42"},
            "spec": {"schedule": "0 2 * * *", "suspend": suspend, "concurrencyPolicy": "Forbid"},
            "status": {"lastScheduleTime": "2026-10-25T19:00:00Z"}})
        };
        let mut out = Out::default();
        emit_all(&mut out, cronjob, &[c(false)]);
        assert_eq!(
            get(&out, "kube_cronjob_next_schedule_time")[0].1,
            1_792_980_000.0
        );
        assert!(has(
            &get(&out, "kube_cronjob_info")[0].0,
            "timezone",
            "local"
        ));
        let mut out = Out::default();
        emit_all(&mut out, cronjob, &[c(true)]);
        assert!(get(&out, "kube_cronjob_next_schedule_time").is_empty());
    }
}
