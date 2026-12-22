//! `artemis-sensor apm`: APM per namespace (phase 17.0a/17.0b, `docs/apm.md`).
//!
//! A container beside the controller, like gateway tracing, so a crash here
//! never stops the controller's updates. It serves the admission webhook that
//! the chart registers for pod creation, and keeps the cluster in the state
//! Artemis Insight asked for:
//!
//! - The controller writes the APM part of its answer to ConfigMap
//!   `artemis-apm` (`policy.json`); this container reads it every 15 seconds.
//! - For a new pod of a namespace that is on, the webhook leaves a pod with
//!   its own OpenTelemetry SDK alone, points a Datadog tracer at the node's
//!   agent (`DD_AGENT_HOST`), or adds OpenTelemetry's zero-code
//!   instrumentation for its workload's language (an init container copies it
//!   into an emptyDir; environment variables load it). Nothing else changes.
//! - The webhook's `namespaceSelector` is kept to the namespaces that are on,
//!   so no other pod creation waits on it. It fails open (`Ignore`).
//! - Once a minute it writes what it sees per workload to `report.json`,
//!   which the controller sends with its next check-in, and restarts a
//!   workload when Artemis Insight asks (once per request).

use crate::kube::Kube;
use crate::log;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const CONFIGMAP: &str = "artemis-apm";
pub const POLICY_KEY: &str = "policy.json";
pub const REPORT_KEY: &str = "report.json";
const ANNOTATION: &str = "artemis.example.com/apm";
const SDK_LABEL: &str = "artemis.example.com/instrumentation";
const RESTARTED: &str = "artemis.example.com/restartedAt";
const DATADOG_ANNOTATION: &str = "artemis.example.com/datadog";
const VOLUME: &str = "artemis-apm";
const NODE_IP: &str = "ARTEMIS_NODE_IP";
const MERGE: &str = "application/merge-patch+json";
const JSON_PATCH: &str = "application/json-patch+json";
/// The namespaceSelector value while no namespace is on: matches none.
const NONE: &str = "artemis-apm-none";
const MAX_BODY: usize = 4 << 20;
/// The request line and headers; the API server sends well under a kilobyte.
const MAX_HEAD: u64 = 64 << 10;
/// Requests answered at a time. Past it a connection is closed: the webhook
/// fails open, and the API server never has this many in flight.
const MAX_REQUESTS: usize = 128;

/// Registries whose images are someone else's software (nginx, Redis, Solr):
/// a detected language is not applied to a workload that runs only these.
const PUBLIC: [&str; 9] = [
    "docker.io",
    "index.docker.io",
    "registry-1.docker.io",
    "ghcr.io",
    "quay.io",
    "registry.k8s.io",
    "mcr.microsoft.com",
    "gcr.io",
    "public.ecr.aws",
];

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct Workload {
    pub namespace: String,
    pub kind: String,
    pub name: String,
    pub language: String,
    #[serde(default)]
    pub source: String,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct Restart {
    pub id: i64,
    pub namespace: String,
    pub kind: String,
    pub name: String,
}

/// Artemis Insight' answer's `apm`, as the controller stores it.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct Policy {
    #[serde(default)]
    pub revision: i64,
    #[serde(default)]
    pub namespaces: Vec<String>,
    #[serde(default)]
    pub workloads: Vec<Workload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<Restart>,
    /// Turn Datadog's tracer off in the pods of the namespaces that are on
    /// (and trace them with OpenTelemetry instead). Set per cluster with
    /// chart value `apm.datadog: off`; a hub answer may set it too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub datadog_off: bool,
}

impl Policy {
    fn on(&self, namespace: &str) -> bool {
        self.namespaces.iter().any(|n| n == namespace)
    }

    fn workload(&self, namespace: &str, kind: &str, name: &str) -> Option<&Workload> {
        self.workloads
            .iter()
            .find(|w| w.namespace == namespace && w.kind == kind && w.name == name)
    }

    /// Merges an answer's `apm` into what is stored: a missing `workloads`
    /// keeps the list (Artemis Insight could not read languages this time).
    pub fn merge(previous: Option<&Policy>, answer: &Value) -> Option<Policy> {
        if !answer.is_object() {
            return None;
        }
        let mut p: Policy = serde_json::from_value(answer.clone()).ok()?;
        if answer.get("workloads").is_none_or(|w| w.is_null()) {
            p.workloads = previous.map(|x| x.workloads.clone()).unwrap_or_default();
        }
        Some(p)
    }
}

/// What the controller sends for APM, as this container writes it.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct Report {
    pub revision: i64,
    pub webhook: String,
    pub workloads: Vec<Row>,
    #[serde(default)]
    pub restart_done: i64,
    /// The last restart that could not be done; it still counts as done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_failed: Option<RestartFailure>,
}

/// A restart request the cluster refused, and why.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct RestartFailure {
    pub id: i64,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct Row {
    pub namespace: String,
    pub kind: String,
    pub name: String,
    pub pods: i64,
    pub tracer: String,
    pub action: String,
    pub current: i64,
}

/// Zero-code instrumentation images, per language.
#[derive(Clone, Debug, Default)]
pub struct Images {
    pub java: String,
    pub nodejs: String,
    pub python: String,
    pub dotnet: String,
}

impl Images {
    fn of(&self, language: &str) -> Option<&str> {
        let image = match language {
            "java" => &self.java,
            "nodejs" => &self.nodejs,
            "python" => &self.python,
            "dotnet" => &self.dotnet,
            _ => return None,
        };
        (!image.is_empty()).then_some(image.as_str())
    }
}

// --- What a pod is and gets -----------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tracer {
    Otel,
    Datadog,
    None,
}

impl Tracer {
    pub fn name(self) -> &'static str {
        match self {
            Tracer::Otel => "otel",
            Tracer::Datadog => "datadog",
            Tracer::None => "none",
        }
    }
}

fn containers(spec: &Value) -> impl Iterator<Item = &Value> {
    spec["containers"].as_array().into_iter().flatten()
}

fn env_of(container: &Value) -> impl Iterator<Item = (&str, &Value)> {
    container["env"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| Some((e["name"].as_str()?, e)))
}

const OTEL_ENV: [&str; 4] = [
    "OTEL_EXPORTER_OTLP_ENDPOINT",
    "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
    "OTEL_TRACES_EXPORTER",
    "OTEL_SERVICE_NAME",
];
const DD_ENV: [&str; 6] = [
    "DD_AGENT_HOST",
    "DD_TRACE_AGENT_URL",
    "DD_TRACE_ENABLED",
    "DD_SERVICE",
    "DD_DOTNET_TRACER_HOME",
    "DD_TRACE_AGENT_PORT",
];

/// The tracer a pod (or pod template) already has. A pod this webhook
/// instrumented carries its annotation and counts as having none, so a pod
/// template re-read for the report gets the same answer as at creation.
pub fn tracer_of(metadata: &Value, spec: &Value) -> Tracer {
    let ours = metadata["annotations"][ANNOTATION]
        .as_str()
        .is_some_and(|a| a.starts_with("inject-"));
    if !ours && metadata["labels"][SDK_LABEL].as_str() == Some("sdk") {
        return Tracer::Otel;
    }
    let mut datadog = false;
    for c in containers(spec) {
        for (name, e) in env_of(c) {
            if !ours && OTEL_ENV.contains(&name) {
                // OTEL_TRACES_EXPORTER=none is a tracer turned off, not one.
                if !(name == "OTEL_TRACES_EXPORTER" && e["value"].as_str() == Some("none")) {
                    return Tracer::Otel;
                }
            }
            if DD_ENV.contains(&name) {
                datadog = true;
            }
            if matches!(name, "JAVA_OPTS" | "JAVA_TOOL_OPTIONS" | "_JAVA_OPTIONS")
                && e["value"]
                    .as_str()
                    .is_some_and(|v| v.contains("dd-java-agent"))
            {
                datadog = true;
            }
        }
        let args = c["args"]
            .as_array()
            .into_iter()
            .chain(c["command"].as_array())
            .flatten();
        for a in args {
            if a.as_str().is_some_and(|v| v.contains("dd-java-agent")) {
                datadog = true;
            }
            if !ours
                && a.as_str()
                    .is_some_and(|v| v.contains("opentelemetry-javaagent"))
            {
                return Tracer::Otel;
            }
        }
    }
    if datadog {
        Tracer::Datadog
    } else {
        Tracer::None
    }
}

/// The registry of an image reference ("" for Docker Hub's short names).
pub fn registry(image: &str) -> &str {
    match image.split_once('/') {
        Some((first, _)) if first.contains('.') || first.contains(':') || first == "localhost" => {
            first
        }
        _ => "",
    }
}

/// Whether every container runs an image from a public registry.
pub fn all_public(spec: &Value) -> bool {
    let mut any = false;
    for c in containers(spec) {
        any = true;
        let r = registry(c["image"].as_str().unwrap_or_default());
        if !(r.is_empty() || PUBLIC.contains(&r)) {
            return false;
        }
    }
    any
}

/// The workload a pod belongs to, from its owner. A ReplicaSet named after
/// the pod's `pod-template-hash` is a Deployment's.
pub fn workload_of(metadata: &Value) -> Option<(String, String)> {
    let owner = metadata["ownerReferences"]
        .as_array()?
        .iter()
        .find(|o| o["controller"].as_bool() == Some(true))
        .or_else(|| metadata["ownerReferences"].as_array()?.first())?;
    let kind = owner["kind"].as_str()?;
    let name = owner["name"].as_str()?;
    match kind {
        "ReplicaSet" => {
            let hash = metadata["labels"]["pod-template-hash"].as_str()?;
            let base = name.strip_suffix(&format!("-{hash}"))?;
            Some(("Deployment".into(), base.into()))
        }
        "StatefulSet" | "DaemonSet" => Some((kind.into(), name.into())),
        _ => None,
    }
}

/// What the webhook does for a pod: the annotation value it leaves, and the
/// language when it instruments.
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub action: String,
    pub tracer: Tracer,
    pub language: Option<String>,
}

pub fn decide(
    namespace: &str,
    kind: &str,
    name: &str,
    metadata: &Value,
    spec: &Value,
    policy: &Policy,
) -> Option<Decision> {
    if !policy.on(namespace) {
        return None;
    }
    let tracer = tracer_of(metadata, spec);
    let d = |action: &str, language: Option<String>| Decision {
        action: action.to_string(),
        tracer,
        language,
    };
    Some(match tracer {
        Tracer::Otel => d("skip-otel", None),
        Tracer::Datadog if !policy.datadog_off => d("datadog", None),
        // Datadog turned off: traced like a pod without a tracer.
        Tracer::Datadog | Tracer::None => match policy.workload(namespace, kind, name) {
            Some(w) if w.source != "override" && all_public(spec) => d("skip-public", None),
            Some(w) => d(&format!("inject-{}", w.language), Some(w.language.clone())),
            None => d("skip", None),
        },
    })
}

// --- The patch ------------------------------------------------------------

fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn node_ip_env() -> Value {
    json!({"name": NODE_IP, "valueFrom": {"fieldRef": {"fieldPath": "status.hostIP"}}})
}

/// The container the instrumentation goes into: the one named by
/// `kubectl.kubernetes.io/default-container`, else the first.
fn target(metadata: &Value, spec: &Value) -> usize {
    let wanted = metadata["annotations"]["kubectl.kubernetes.io/default-container"].as_str();
    containers(spec)
        .position(|c| wanted.is_some() && c["name"].as_str() == wanted)
        .unwrap_or(0)
}

/// Environment changes for one container: (name, value) set or appended.
fn language_env(language: &str, intake: u16, service: &str) -> Vec<(String, Value, bool)> {
    language_env_at(
        language,
        &format!("http://$({NODE_IP}):{intake}"),
        &format!("/otel-auto-instrumentation-{language}"),
        service,
    )
}

/// [`language_env`] for a given intake endpoint and tracer directory (a VM's
/// systemd service, phase 18.6, uses `http://127.0.0.1:4318` and
/// `/opt/artemis/apm/<language>`).
pub fn language_env_at(
    language: &str,
    endpoint: &str,
    dir: &str,
    service: &str,
) -> Vec<(String, Value, bool)> {
    let v = |s: &str| json!(s);
    let mut out: Vec<(String, Value, bool)> = vec![
        ("OTEL_EXPORTER_OTLP_ENDPOINT".into(), json!(endpoint), false),
        (
            "OTEL_EXPORTER_OTLP_PROTOCOL".into(),
            v("http/protobuf"),
            false,
        ),
        ("OTEL_TRACES_EXPORTER".into(), v("otlp"), false),
        ("OTEL_METRICS_EXPORTER".into(), v("none"), false),
        ("OTEL_LOGS_EXPORTER".into(), v("none"), false),
        ("OTEL_SERVICE_NAME".into(), v(service), false),
    ];
    match language {
        "java" => out.push((
            "JAVA_TOOL_OPTIONS".into(),
            json!(format!("-javaagent:{dir}/javaagent.jar")),
            true,
        )),
        "nodejs" => {
            out.push((
                "NODE_OPTIONS".into(),
                json!(format!("--require {dir}/autoinstrumentation.js")),
                true,
            ));
            out.push((
                "OTEL_NODE_DISABLED_INSTRUMENTATIONS".into(),
                v("fs,dns,net"),
                false,
            ));
        }
        "python" => {
            out.push((
                "PYTHONPATH".into(),
                json!(format!(
                    "{dir}/opentelemetry/instrumentation/auto_instrumentation:{dir}"
                )),
                true,
            ));
            out.push(("OTEL_PYTHON_LOG_CORRELATION".into(), v("true"), false));
        }
        "dotnet" => {
            for (k, val) in [
                ("CORECLR_ENABLE_PROFILING", "1".to_string()),
                (
                    "CORECLR_PROFILER",
                    "{918728DD-259F-4A6A-AC2B-B85E1B658318}".to_string(),
                ),
                (
                    "CORECLR_PROFILER_PATH",
                    format!("{dir}/linux-x64/OpenTelemetry.AutoInstrumentation.Native.so"),
                ),
                ("DOTNET_ADDITIONAL_DEPS", format!("{dir}/AdditionalDeps")),
                ("DOTNET_SHARED_STORE", format!("{dir}/store")),
                (
                    "DOTNET_STARTUP_HOOKS",
                    format!("{dir}/net/OpenTelemetry.AutoInstrumentation.StartupHook.dll"),
                ),
                ("OTEL_DOTNET_AUTO_HOME", dir.to_string()),
            ] {
                out.push((k.into(), json!(val), false));
            }
        }
        _ => {}
    }
    out
}

fn copy_command(language: &str) -> Vec<String> {
    let dir = format!("/otel-auto-instrumentation-{language}");
    match language {
        "java" => vec![
            "cp".into(),
            "/javaagent.jar".into(),
            format!("{dir}/javaagent.jar"),
        ],
        _ => vec![
            "cp".into(),
            "-r".into(),
            "/autoinstrumentation/.".into(),
            dir,
        ],
    }
}

/// Appends env changes to one container, as JSON Patch operations. A
/// variable the team set is kept: an appended one (JAVA_TOOL_OPTIONS) gets
/// ours after theirs, any other is left as theirs. Returns None when an
/// appended variable comes from a reference this cannot extend.
fn env_ops(
    prefix: &str,
    container: &Value,
    changes: &[(String, Value, bool)],
) -> Option<Vec<Value>> {
    let mut ops = Vec::new();
    let existing: Vec<&Value> = container["env"].as_array().into_iter().flatten().collect();
    if existing.is_empty() {
        ops.push(json!({"op": "add", "path": format!("{prefix}/env"), "value": [node_ip_env()]}));
    } else if !existing.iter().any(|e| e["name"].as_str() == Some(NODE_IP)) {
        // First, so later values can refer to it as $(ARTEMIS_NODE_IP).
        ops.push(json!({"op": "add", "path": format!("{prefix}/env/0"), "value": node_ip_env()}));
    }
    let shift = usize::from(
        !existing.is_empty() && !existing.iter().any(|e| e["name"].as_str() == Some(NODE_IP)),
    );
    for (name, value, append) in changes {
        match existing.iter().position(|e| e["name"].as_str() == Some(name)) {
            None => ops.push(json!({"op": "add", "path": format!("{prefix}/env/-"), "value": {"name": name, "value": value}})),
            Some(i) if *append => {
                let theirs = existing[i]["value"].as_str()?;
                let joined = if name == "PYTHONPATH" {
                    format!("{}:{theirs}", value.as_str().unwrap_or_default())
                } else if name == "OTEL_RESOURCE_ATTRIBUTES" {
                    format!("{theirs},{}", value.as_str().unwrap_or_default())
                } else {
                    format!("{theirs} {}", value.as_str().unwrap_or_default())
                };
                ops.push(json!({"op": "replace", "path": format!("{prefix}/env/{}/value", i + shift), "value": joined}));
            }
            Some(_) => {}
        }
    }
    Some(ops)
}

/// The commit and repository a pod runs, from the pod annotations the
/// deploy pipeline sets (`artemis.example.com/commit`, `artemis.example.com/repository`), for
/// line of code (phase 17.0). A commit must be a hex SHA: a branch name would
/// link code that did not run.
pub fn vcs_of(metadata: &Value) -> Option<(String, String)> {
    let a = &metadata["annotations"];
    vcs_from(
        a["artemis.example.com/commit"].as_str(),
        a["artemis.example.com/repository"].as_str(),
    )
}

/// The same check on the two annotation values, for a pod already listed.
pub fn vcs_from(commit: Option<&str>, repo: Option<&str>) -> Option<(String, String)> {
    let commit = commit?.trim().to_ascii_lowercase();
    let repo = repo?.trim();
    let hex = (7..=40).contains(&commit.len()) && commit.bytes().all(|b| b.is_ascii_hexdigit());
    if !hex || repo.is_empty() || !repo.starts_with("https://") {
        return None;
    }
    Some((commit, repo.trim_end_matches(".git").to_string()))
}

/// `vcs.*` for OTEL_RESOURCE_ATTRIBUTES; `,` and `=` are separators there.
fn vcs_attributes(commit: &str, repo: &str) -> String {
    let repo = repo
        .replace('%', "%25")
        .replace(',', "%2C")
        .replace('=', "%3D");
    format!("vcs.ref.head.revision={commit},vcs.repository.url.full={repo}")
}

/// Where the Datadog tracer of a container is pointed: at the agent's
/// Datadog intake on the same node.
fn datadog_ops(prefix: &str, container: &Value, port: u16) -> Vec<Value> {
    let has_dd = env_of(container).any(|(n, _)| n.starts_with("DD_"));
    if !has_dd {
        return Vec::new();
    }
    let changes = vec![
        (
            "DD_AGENT_HOST".to_string(),
            json!(format!("$({NODE_IP})")),
            false,
        ),
        (
            "DD_TRACE_AGENT_PORT".to_string(),
            json!(port.to_string()),
            false,
        ),
    ];
    let mut ops = env_ops(prefix, container, &[]).unwrap_or_default();
    let existing: Vec<&Value> = container["env"].as_array().into_iter().flatten().collect();
    let shift = usize::from(
        !existing.is_empty() && !existing.iter().any(|e| e["name"].as_str() == Some(NODE_IP)),
    );
    for (name, value, _) in changes {
        match existing.iter().position(|e| e["name"].as_str() == Some(&name)) {
            Some(i) => ops.push(json!({"op": "replace", "path": format!("{prefix}/env/{}", i + shift), "value": {"name": name, "value": value}})),
            None => ops.push(json!({"op": "add", "path": format!("{prefix}/env/-"), "value": {"name": name, "value": value}})),
        }
    }
    if let Some(i) = existing
        .iter()
        .position(|e| e["name"].as_str() == Some("DD_TRACE_AGENT_URL"))
    {
        ops.push(json!({"op": "replace", "path": format!("{prefix}/env/{}", i + shift),
            "value": {"name": "DD_TRACE_AGENT_URL", "value": format!("http://$({NODE_IP}):{port}")}}));
    }
    ops
}

pub struct Ports {
    pub intake: u16,
    pub datadog: u16,
}

// Turning Datadog's tracer off (`apm.datadog: off`). An app that ships
// dd-trace beside OpenTelemetry (DemoShop's Next.js apps call
// `ddtrace.init().use('next')` while their image loads OpenTelemetry's
// auto-instrumentation) has two tracers patching `http`: dd-trace's posts to
// its own agent become traces of their own and the two fight over the
// request's context. These switch every part of dd-trace off, whatever the
// team set; dd-trace-js reads DD_TRACING_ENABLED, the others DD_TRACE_ENABLED.
const DATADOG_OFF: [(&str, &str); 8] = [
    ("DD_TRACE_ENABLED", "false"),
    ("DD_TRACING_ENABLED", "false"),
    ("DD_PROFILING_ENABLED", "false"),
    ("DD_RUNTIME_METRICS_ENABLED", "false"),
    ("DD_INSTRUMENTATION_TELEMETRY_ENABLED", "false"),
    ("DD_REMOTE_CONFIGURATION_ENABLED", "false"),
    ("DD_DATA_STREAMS_ENABLED", "false"),
    ("DD_APPSEC_ENABLED", "false"),
];

/// Sets DATADOG_OFF on every container, after the rest of the patch: an env
/// list the patch already added to (`ARTEMIS_NODE_IP` first) shifts the
/// indices of the team's own entries by one.
fn datadog_off_ops(spec: &Value, before: &[Value]) -> Vec<Value> {
    let mut ops = Vec::new();
    for (i, c) in containers(spec).enumerate() {
        let prefix = format!("/spec/containers/{i}");
        let existing: Vec<&Value> = c["env"].as_array().into_iter().flatten().collect();
        let created = before
            .iter()
            .any(|o| o["path"] == json!(format!("{prefix}/env")));
        let shift = usize::from(
            before
                .iter()
                .any(|o| o["path"] == json!(format!("{prefix}/env/0")) && o["op"] == "add"),
        );
        if existing.is_empty() && !created {
            let all: Vec<Value> = DATADOG_OFF
                .iter()
                .map(|(n, v)| json!({"name": n, "value": v}))
                .collect();
            ops.push(json!({"op": "add", "path": format!("{prefix}/env"), "value": all}));
            continue;
        }
        for (name, value) in DATADOG_OFF {
            match existing.iter().position(|e| e["name"].as_str() == Some(name)) {
                // Replaced whole: a valueFrom of the team's becomes a plain value.
                Some(k) => ops.push(json!({"op": "replace", "path": format!("{prefix}/env/{}", k + shift), "value": {"name": name, "value": value}})),
                None => ops.push(json!({"op": "add", "path": format!("{prefix}/env/-"), "value": {"name": name, "value": value}})),
            }
        }
    }
    ops
}

/// The JSON Patch for a pod, or an empty list when nothing changes.
pub fn patch(
    metadata: &Value,
    spec: &Value,
    service: &str,
    decision: &Decision,
    images: &Images,
    ports: &Ports,
    datadog_off: bool,
) -> Vec<Value> {
    let mut ops = tracer_patch(metadata, spec, service, decision, images, ports);
    if datadog_off {
        let off = datadog_off_ops(spec, &ops);
        if metadata["annotations"].is_null() && ops.is_empty() {
            ops.push(json!({"op": "add", "path": "/metadata/annotations", "value": {}}));
        }
        ops.push(json!({"op": "add", "path": format!("/metadata/annotations/{}", escape(DATADOG_ANNOTATION)), "value": "off"}));
        ops.extend(off);
    }
    ops
}

fn tracer_patch(
    metadata: &Value,
    spec: &Value,
    service: &str,
    decision: &Decision,
    images: &Images,
    ports: &Ports,
) -> Vec<Value> {
    let mut ops = Vec::new();
    if metadata["annotations"].is_null() {
        ops.push(json!({"op": "add", "path": "/metadata/annotations", "value": {}}));
    }
    ops.push(json!({"op": "add", "path": format!("/metadata/annotations/{}", escape(ANNOTATION)), "value": decision.action}));
    let label = || {
        let mut l = Vec::new();
        if metadata["labels"].is_null() {
            l.push(json!({"op": "add", "path": "/metadata/labels", "value": {}}));
        }
        l.push(json!({"op": "add", "path": format!("/metadata/labels/{}", escape(SDK_LABEL)), "value": "sdk"}));
        l
    };
    let vcs = vcs_of(metadata);
    if decision.action == "datadog" {
        let mut changed = false;
        for (i, c) in containers(spec).enumerate() {
            let mut c_ops = datadog_ops(&format!("/spec/containers/{i}"), c, ports.datadog);
            if let (false, Some((commit, repo))) = (c_ops.is_empty(), &vcs) {
                // The team's own DD_GIT_* win; the env list exists (DD_* is in it).
                for (name, value) in [
                    ("DD_GIT_COMMIT_SHA", commit),
                    ("DD_GIT_REPOSITORY_URL", repo),
                ] {
                    if !env_of(c).any(|(n, _)| n == name) {
                        c_ops.push(json!({"op": "add", "path": format!("/spec/containers/{i}/env/-"), "value": {"name": name, "value": value}}));
                    }
                }
            }
            changed |= !c_ops.is_empty();
            ops.extend(c_ops);
        }
        if changed {
            ops.extend(label());
        }
        return ops;
    }
    let Some(language) = decision.language.as_deref() else {
        return ops;
    };
    let Some(image) = images.of(language) else {
        if let Some(last) = ops.last_mut() {
            last["value"] = json!("skip-no-image");
        }
        return ops;
    };
    let i = target(metadata, spec);
    let Some(container) = containers(spec).nth(i) else {
        return ops;
    };
    let prefix = format!("/spec/containers/{i}");
    let mut changes = language_env(language, ports.intake, service);
    if let Some((commit, repo)) = &vcs {
        changes.push((
            "OTEL_RESOURCE_ATTRIBUTES".into(),
            json!(vcs_attributes(commit, repo)),
            true,
        ));
    }
    let Some(env) = env_ops(&prefix, container, &changes) else {
        if let Some(last) = ops.last_mut() {
            last["value"] = json!("skip-env-ref");
        }
        return ops;
    };
    let dir = format!("/otel-auto-instrumentation-{language}");
    let mount = json!({"name": VOLUME, "mountPath": dir});
    ops.extend(env);
    if container["volumeMounts"].is_null() {
        ops.push(json!({"op": "add", "path": format!("{prefix}/volumeMounts"), "value": [mount]}));
    } else {
        ops.push(json!({"op": "add", "path": format!("{prefix}/volumeMounts/-"), "value": mount}));
    }
    let volume = json!({"name": VOLUME, "emptyDir": {"sizeLimit": "200Mi"}});
    if spec["volumes"].is_null() {
        ops.push(json!({"op": "add", "path": "/spec/volumes", "value": [volume]}));
    } else {
        ops.push(json!({"op": "add", "path": "/spec/volumes/-", "value": volume}));
    }
    let init = json!({
        "name": format!("artemis-apm-{language}"),
        "image": image,
        "command": copy_command(language),
        "volumeMounts": [{"name": VOLUME, "mountPath": dir}],
        "resources": {"requests": {"cpu": "50m", "memory": "64Mi"}, "limits": {"cpu": "500m", "memory": "128Mi"}},
        "securityContext": {"allowPrivilegeEscalation": false, "capabilities": {"drop": ["ALL"]}},
    });
    if spec["initContainers"].is_null() {
        ops.push(json!({"op": "add", "path": "/spec/initContainers", "value": [init]}));
    } else {
        ops.push(json!({"op": "add", "path": "/spec/initContainers/-", "value": init}));
    }
    ops.extend(label());
    ops
}

/// The answer to one AdmissionReview. Anything unexpected admits the pod
/// unchanged: APM never blocks a pod.
pub fn review(body: &Value, policy: &Policy, images: &Images, ports: &Ports) -> Value {
    let request = &body["request"];
    let uid = request["uid"].clone();
    let allow = |patch: Option<Vec<Value>>| {
        let mut response = json!({"uid": uid, "allowed": true});
        if let Some(ops) = patch.filter(|o| !o.is_empty()) {
            let encoded =
                crate::enroll::base64(serde_json::to_string(&ops).unwrap_or_default().as_bytes());
            response["patchType"] = json!("JSONPatch");
            response["patch"] = json!(encoded);
        }
        json!({"apiVersion": "admission.k8s.io/v1", "kind": "AdmissionReview", "response": response})
    };
    if request["kind"]["kind"].as_str() != Some("Pod")
        || request["operation"].as_str() != Some("CREATE")
    {
        return allow(None);
    }
    let pod = &request["object"];
    let namespace = request["namespace"].as_str().unwrap_or_default();
    let Some((kind, name)) = workload_of(&pod["metadata"]) else {
        return allow(None);
    };
    let Some(decision) = decide(
        namespace,
        &kind,
        &name,
        &pod["metadata"],
        &pod["spec"],
        policy,
    ) else {
        return allow(None);
    };
    allow(Some(patch(
        &pod["metadata"],
        &pod["spec"],
        &name,
        &decision,
        images,
        ports,
        policy.datadog_off,
    )))
}

// --- The report -----------------------------------------------------------

/// What the report needs of a pod: a pod's full object is large, and a
/// cluster can run thousands, so only this is held.
#[derive(Clone, Debug, PartialEq)]
pub struct PodSeen {
    pub namespace: String,
    pub workload: Option<(String, String)>,
    /// Neither Succeeded nor Failed.
    pub live: bool,
    pub apm: Option<String>,
    pub datadog: Option<String>,
}

impl PodSeen {
    #[cfg(test)]
    pub fn of(pod: &Value) -> PodSeen {
        let metadata = &pod["metadata"];
        let phase = pod["status"]["phase"].as_str();
        PodSeen {
            namespace: metadata["namespace"].as_str().unwrap_or_default().into(),
            workload: workload_of(metadata),
            live: phase != Some("Succeeded") && phase != Some("Failed"),
            apm: metadata["annotations"][ANNOTATION].as_str().map(Into::into),
            datadog: metadata["annotations"][DATADOG_ANNOTATION]
                .as_str()
                .map(Into::into),
        }
    }
}

/// A pod as listed, decoded with only the fields the report reads; the rest
/// of the object is skipped while decoding, never held.
#[derive(serde::Deserialize)]
struct PodFields {
    #[serde(default)]
    metadata: PodMeta,
    #[serde(default)]
    status: PodStatus,
}

#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PodMeta {
    #[serde(default)]
    namespace: String,
    #[serde(default)]
    labels: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    annotations: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    owner_references: Vec<Value>,
}

#[derive(Default, serde::Deserialize)]
struct PodStatus {
    #[serde(default)]
    phase: String,
}

impl PodFields {
    fn seen(self) -> PodSeen {
        let hash = self.metadata.labels.get("pod-template-hash");
        let metadata = json!({
            "ownerReferences": self.metadata.owner_references,
            "labels": hash.map(|h| json!({"pod-template-hash": h})).unwrap_or_else(|| json!({})),
        });
        let phase = self.status.phase.as_str();
        PodSeen {
            namespace: self.metadata.namespace,
            workload: workload_of(&metadata),
            live: phase != "Succeeded" && phase != "Failed",
            apm: self.metadata.annotations.get(ANNOTATION).cloned(),
            datadog: self.metadata.annotations.get(DATADOG_ANNOTATION).cloned(),
        }
    }
}

/// One row per workload of the namespaces that are on.
#[cfg(test)]
pub fn rows(policy: &Policy, workloads: &[(String, Value)], pods: &[Value]) -> Vec<Row> {
    let seen: Vec<PodSeen> = pods.iter().map(PodSeen::of).collect();
    rows_of(policy, workloads, &seen)
}

fn rows_of(policy: &Policy, workloads: &[(String, Value)], pods: &[PodSeen]) -> Vec<Row> {
    let mut out = Vec::new();
    for (kind, object) in workloads {
        let namespace = object["metadata"]["namespace"].as_str().unwrap_or_default();
        let name = object["metadata"]["name"].as_str().unwrap_or_default();
        if !policy.on(namespace) {
            continue;
        }
        let template = &object["spec"]["template"];
        let Some(decision) = decide(
            namespace,
            kind,
            name,
            &template["metadata"],
            &template["spec"],
            policy,
        ) else {
            continue;
        };
        let mine: Vec<&PodSeen> = pods
            .iter()
            .filter(|p| {
                p.namespace == namespace
                    && p.workload
                        .as_ref()
                        .is_some_and(|(k, n)| k == kind && n == name)
                    && p.live
            })
            .collect();
        let current = mine
            .iter()
            .filter(|p| {
                let datadog = !policy.datadog_off || p.datadog.as_deref() == Some("off");
                datadog
                    && match decision.action.as_str() {
                        // A pod that has its own SDK or no language needs nothing.
                        "skip-otel" | "skip" | "skip-public" => true,
                        action => p.apm.as_deref() == Some(action),
                    }
            })
            .count();
        out.push(Row {
            namespace: namespace.into(),
            kind: kind.clone(),
            name: name.into(),
            pods: mine.len() as i64,
            tracer: decision.tracer.name().into(),
            action: decision.action,
            current: current as i64,
        });
    }
    out.sort_by(|a, b| (&a.namespace, &a.name, &a.kind).cmp(&(&b.namespace, &b.name, &b.kind)));
    out
}

const KINDS: [(&str, &str); 3] = [
    ("Deployment", "deployments"),
    ("StatefulSet", "statefulsets"),
    ("DaemonSet", "daemonsets"),
];

/// The report, a namespace at a time: its workloads are held only while its
/// rows are made, and its pods only as `PodSeen` (a page of 500 at a time).
/// Holding every pod of every namespace that is on as JSON ran the container
/// out of memory on a cluster of a few thousand pods (demo-shop-dev, 0.18.16).
fn report(kube: &Kube, policy: &Policy) -> Result<Vec<Row>, String> {
    let mut out = Vec::new();
    for ns in &policy.namespaces {
        let mut workloads = Vec::new();
        for (kind, plural) in KINDS {
            for item in kube.list(&format!("/apis/apps/v1/namespaces/{ns}/{plural}"))? {
                if let Ok(v) = serde_json::from_str::<Value>(item.get()) {
                    workloads.push((kind.to_string(), v));
                }
            }
        }
        if workloads.is_empty() {
            continue;
        }
        let mut pods = Vec::new();
        kube.list_pages::<PodFields>(&format!("/api/v1/namespaces/{ns}/pods"), |page| {
            pods.extend(page.into_iter().map(PodFields::seen));
        })?;
        out.extend(rows_of(policy, &workloads, &pods));
    }
    out.sort_by(|a, b| (&a.namespace, &a.name, &a.kind).cmp(&(&b.namespace, &b.name, &b.kind)));
    Ok(out)
}

/// UTC time as RFC 3339, as `kubectl rollout restart` writes it.
pub fn rfc3339(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn now_rfc3339() -> String {
    rfc3339(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default(),
    )
}

fn restart(kube: &Kube, r: &Restart) -> Result<(), String> {
    let plural = KINDS
        .iter()
        .find(|(k, _)| *k == r.kind)
        .map(|(_, p)| *p)
        .ok_or("only Deployments, StatefulSets and DaemonSets restart")?;
    let path = format!(
        "/apis/apps/v1/namespaces/{}/{plural}/{}",
        r.namespace, r.name
    );
    kube.patch(
        &path,
        MERGE,
        &json!({"spec": {"template": {"metadata": {"annotations": {RESTARTED: now_rfc3339()}}}}}),
    )
}

/// The webhook's namespaceSelector for the namespaces that are on.
pub fn selector(namespaces: &[String]) -> Value {
    let values: Vec<&str> = if namespaces.is_empty() {
        vec![NONE]
    } else {
        namespaces.iter().map(String::as_str).collect()
    };
    json!({"matchExpressions": [{"key": NAMESPACE_KEY, "operator": "In", "values": values}]})
}

const NAMESPACE_KEY: &str = "kubernetes.io/metadata.name";

/// `current` with its namespace-name expression set to the namespaces that
/// are on. Expressions others add are kept: AKS's admissions enforcer adds
/// `control-plane` and `kubernetes.azure.com/managedby` to every webhook and
/// puts them back if they are removed.
pub fn keep_others(current: &Value, namespaces: &[String]) -> Value {
    let ours = selector(namespaces)["matchExpressions"][0].clone();
    let mut expressions = vec![ours];
    if let Some(list) = current["matchExpressions"].as_array() {
        expressions.extend(list.iter().filter(|e| e["key"] != NAMESPACE_KEY).cloned());
    }
    let mut out = if current.is_object() {
        current.clone()
    } else {
        json!({})
    };
    out["matchExpressions"] = Value::Array(expressions);
    out
}

// --- Running --------------------------------------------------------------

struct Config {
    namespace: String,
    webhook: String,
    port: u16,
    cert: String,
    key: String,
    images: Images,
    ports: Ports,
    datadog_off: bool,
}

fn env(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("{name} is not set"))
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

impl Config {
    fn from_env() -> Result<Config, String> {
        let dir = env_or("ARTEMIS_APM_TLS_DIR", "/tls");
        Ok(Config {
            namespace: env("POD_NAMESPACE")?,
            webhook: env("ARTEMIS_APM_WEBHOOK")?,
            port: env_or("ARTEMIS_APM_PORT", "8443")
                .parse()
                .map_err(|_| "ARTEMIS_APM_PORT")?,
            cert: format!("{dir}/tls.crt"),
            key: format!("{dir}/tls.key"),
            images: Images {
                java: env_or("ARTEMIS_APM_IMAGE_JAVA", ""),
                nodejs: env_or("ARTEMIS_APM_IMAGE_NODEJS", ""),
                python: env_or("ARTEMIS_APM_IMAGE_PYTHON", ""),
                dotnet: env_or("ARTEMIS_APM_IMAGE_DOTNET", ""),
            },
            ports: Ports {
                intake: env_or("ARTEMIS_APM_INTAKE_PORT", "34318")
                    .parse()
                    .unwrap_or(34318),
                datadog: env_or("ARTEMIS_APM_DATADOG_PORT", "8126")
                    .parse()
                    .unwrap_or(8126),
            },
            datadog_off: env_or("ARTEMIS_APM_DATADOG", "keep") == "off",
        })
    }
}

fn tls_config(cfg: &Config) -> Result<Arc<rustls::ServerConfig>, String> {
    let certs = rustls_pemfile::certs(&mut BufReader::new(
        std::fs::File::open(&cfg.cert).map_err(|e| format!("{}: {e}", cfg.cert))?,
    ))
    .collect::<Result<Vec<_>, _>>()
    .map_err(|e| e.to_string())?;
    let key = rustls_pemfile::private_key(&mut BufReader::new(
        std::fs::File::open(&cfg.key).map_err(|e| format!("{}: {e}", cfg.key))?,
    ))
    .map_err(|e| e.to_string())?
    .ok_or("no private key")?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut c = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| e.to_string())?;
    c.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(c))
}

fn respond(stream: &mut impl Write, status: &str, body: &[u8]) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn serve_one(
    tcp: TcpStream,
    tls: Arc<rustls::ServerConfig>,
    policy: &RwLock<Policy>,
    cfg: &Config,
) -> Result<(), String> {
    tcp.set_read_timeout(Some(Duration::from_secs(10))).ok();
    tcp.set_write_timeout(Some(Duration::from_secs(10))).ok();
    let conn = rustls::ServerConnection::new(tls).map_err(|e| e.to_string())?;
    let mut stream = rustls::StreamOwned::new(conn, tcp);
    let mut reader = BufReader::new(&mut stream);
    let mut head = (&mut reader).take(MAX_HEAD);
    let mut line = String::new();
    head.read_line(&mut line).map_err(|e| e.to_string())?;
    let path = line
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_string();
    let mut length = 0usize;
    loop {
        let mut header = String::new();
        if head.read_line(&mut header).map_err(|e| e.to_string())? == 0 {
            return Err("the request's headers were cut off or too long".into());
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((k, v)) = header.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                length = v.trim().parse().unwrap_or(0);
            }
        }
    }
    if length > MAX_BODY {
        drop(reader);
        respond(&mut stream, "413 Payload Too Large", b"{}");
        return Ok(());
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).map_err(|e| e.to_string())?;
    drop(reader);
    if path.starts_with("/healthz") {
        respond(&mut stream, "200 OK", b"{\"ok\":true}");
        return Ok(());
    }
    let review_in: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let answer = {
        let p = policy.read().map_err(|_| "policy lock")?;
        review(&review_in, &p, &cfg.images, &cfg.ports)
    };
    respond(&mut stream, "200 OK", answer.to_string().as_bytes());
    Ok(())
}

fn read_policy(kube: &Kube, cfg: &Config) -> Option<Policy> {
    let cm = kube
        .get(&format!(
            "/api/v1/namespaces/{}/configmaps/{CONFIGMAP}",
            cfg.namespace
        ))
        .ok()??;
    let mut p: Policy = serde_json::from_str(cm["data"][POLICY_KEY].as_str()?).ok()?;
    p.datadog_off |= cfg.datadog_off;
    Some(p)
}

fn read_report(kube: &Kube, cfg: &Config) -> Option<Report> {
    let cm = kube
        .get(&format!(
            "/api/v1/namespaces/{}/configmaps/{CONFIGMAP}",
            cfg.namespace
        ))
        .ok()??;
    serde_json::from_str(cm["data"][REPORT_KEY].as_str()?).ok()
}

fn write_report(kube: &Kube, cfg: &Config, report: &Report) -> Result<(), String> {
    let text = serde_json::to_string(report).map_err(|e| e.to_string())?;
    kube.patch(
        &format!(
            "/api/v1/namespaces/{}/configmaps/{CONFIGMAP}",
            cfg.namespace
        ),
        MERGE,
        &json!({"data": {REPORT_KEY: text}}),
    )
}

fn keep_selector(kube: &Kube, cfg: &Config, namespaces: &[String]) -> Result<(), String> {
    let path = format!(
        "/apis/admissionregistration.k8s.io/v1/mutatingwebhookconfigurations/{}",
        cfg.webhook
    );
    let current = kube
        .get(&path)?
        .ok_or("the webhook configuration does not exist")?;
    let have = &current["webhooks"][0]["namespaceSelector"];
    let want = keep_others(have, namespaces);
    if *have == want {
        return Ok(());
    }
    kube.patch(
        &path,
        JSON_PATCH,
        &json!([{"op": "replace", "path": "/webhooks/0/namespaceSelector", "value": want}]),
    )?;
    log::info(
        "APM namespaces changed",
        &[("namespaces", &namespaces.join(","))],
    );
    Ok(())
}

pub fn run() -> Result<(), String> {
    let cfg = Arc::new(Config::from_env()?);
    let kube = Kube::in_cluster()?;
    let policy = Arc::new(RwLock::new(read_policy(&kube, &cfg).unwrap_or(Policy {
        datadog_off: cfg.datadog_off,
        ..Default::default()
    })));
    let tls = tls_config(&cfg)?;
    let listener = TcpListener::bind(("0.0.0.0", cfg.port)).map_err(|e| e.to_string())?;
    log::info("APM webhook serving", &[("port", &cfg.port.to_string())]);
    {
        let (policy, cfg) = (Arc::clone(&policy), Arc::clone(&cfg));
        std::thread::spawn(move || {
            let serving = Arc::new(());
            for conn in listener.incoming().flatten() {
                // This loop holds one; the rest are the requests in flight.
                if Arc::strong_count(&serving) > MAX_REQUESTS {
                    continue;
                }
                let serving = Arc::clone(&serving);
                let (policy, cfg, tls) = (Arc::clone(&policy), Arc::clone(&cfg), Arc::clone(&tls));
                std::thread::spawn(move || {
                    let _serving = serving;
                    if let Err(e) = serve_one(conn, tls, &policy, &cfg) {
                        log::warn("APM webhook request failed", &[("err", &e)]);
                    }
                });
            }
        });
    }
    // Carried over from the last report: a container that starts again must
    // not do the last restart a second time, nor forget why one failed.
    let previous = read_report(&kube, &cfg).unwrap_or_default();
    let mut done = previous.restart_done;
    let mut failed = previous.restart_failed;
    let mut last_report: Option<std::time::Instant> = None;
    let mut webhook_note = String::new();
    loop {
        if let Some(next) = read_policy(&kube, &cfg) {
            if let Ok(mut p) = policy.write() {
                *p = next;
            }
        }
        let current = policy.read().map(|p| p.clone()).unwrap_or_default();
        match keep_selector(&kube, &cfg, &current.namespaces) {
            Ok(()) => webhook_note.clear(),
            Err(e) => {
                log::warn(
                    "keeping the APM webhook's namespaces failed",
                    &[("err", &e)],
                );
                webhook_note = e.chars().take(300).collect();
            }
        }
        if let Some(r) = current.restart.as_ref().filter(|r| r.id > done) {
            match restart(&kube, r) {
                Ok(()) => {
                    log::info(
                        "restarted for APM",
                        &[("namespace", &r.namespace), ("name", &r.name)],
                    );
                    done = r.id;
                }
                Err(e) => {
                    log::warn("APM restart failed", &[("err", &e)]);
                    // Not retried: Artemis Insight shows it failed and why.
                    failed = Some(RestartFailure {
                        id: r.id,
                        message: e.chars().take(300).collect(),
                    });
                    done = r.id;
                }
            }
            last_report = None;
        }
        if last_report.is_none_or(|t| t.elapsed() >= Duration::from_secs(60)) {
            let workloads = report(&kube, &current).unwrap_or_else(|e| {
                log::warn("reading APM workloads failed", &[("err", &e)]);
                Vec::new()
            });
            let r = Report {
                revision: current.revision,
                webhook: webhook_note.clone(),
                workloads,
                restart_done: done,
                restart_failed: failed.clone(),
            };
            if let Err(e) = write_report(&kube, &cfg, &r) {
                log::warn("writing the APM report failed", &[("err", &e)]);
            }
            last_report = Some(std::time::Instant::now());
        }
        std::thread::sleep(Duration::from_secs(15));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Applies JSON Patch add/replace the way the API server does.
    fn apply(doc: &mut Value, ops: &[Value]) {
        for op in ops {
            let path = op["path"].as_str().unwrap();
            let parts: Vec<String> = path[1..]
                .split('/')
                .map(|p| p.replace("~1", "/").replace("~0", "~"))
                .collect();
            let (last, parents) = parts.split_last().unwrap();
            let mut at = &mut *doc;
            for p in parents {
                at = if at.is_array() {
                    &mut at[p.parse::<usize>().unwrap()]
                } else {
                    at.get_mut(p).unwrap_or_else(|| panic!("no {p} in {path}"))
                };
            }
            let value = op["value"].clone();
            match (op["op"].as_str().unwrap(), at) {
                ("add", Value::Array(a)) if last == "-" => a.push(value),
                ("add", Value::Array(a)) => a.insert(last.parse().unwrap(), value),
                ("replace", Value::Array(a)) => a[last.parse::<usize>().unwrap()] = value,
                ("add" | "replace", Value::Object(m)) => {
                    assert!(
                        op["op"] == "add" || m.contains_key(last),
                        "replace of a missing {path}"
                    );
                    m.insert(last.clone(), value);
                }
                (o, _) => panic!("cannot {o} {path}"),
            }
        }
    }

    fn pod(env: Value, image: &str) -> Value {
        json!({
            "metadata": {
                "generateName": "orders-7d4b9c8f6-",
                "labels": {"app": "orders", "pod-template-hash": "7d4b9c8f6"},
                "ownerReferences": [{"kind": "ReplicaSet", "name": "orders-7d4b9c8f6", "controller": true}],
            },
            "spec": {"containers": [{"name": "app", "image": image, "env": env}]},
        })
    }

    fn policy() -> Policy {
        Policy {
            revision: 3,
            namespaces: vec!["shop".into()],
            workloads: vec![Workload {
                namespace: "shop".into(),
                kind: "Deployment".into(),
                name: "orders".into(),
                language: "java".into(),
                source: "detected".into(),
            }],
            restart: None,
            datadog_off: false,
        }
    }

    fn images() -> Images {
        Images {
            java: "mirror/autoinstrumentation-java:2.10.0".into(),
            nodejs: "mirror/node:0.55".into(),
            python: "mirror/python:0.49b0".into(),
            dotnet: "mirror/dotnet:1.9.0".into(),
        }
    }

    const PORTS: Ports = Ports {
        intake: 34318,
        datadog: 8126,
    };
    const PRIVATE: &str = "exampleacr.azurecr.io/orders:1";

    fn env_map(c: &Value) -> BTreeMap<String, Value> {
        c["env"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e["name"].as_str().unwrap().to_string(),
                    e.get("value")
                        .cloned()
                        .unwrap_or_else(|| e["valueFrom"].clone()),
                )
            })
            .collect()
    }
    use std::collections::BTreeMap;

    #[test]
    fn tracers() {
        let p = pod(
            json!([{"name": "OTEL_EXPORTER_OTLP_ENDPOINT", "value": "http://x:4318"}]),
            PRIVATE,
        );
        assert_eq!(tracer_of(&p["metadata"], &p["spec"]), Tracer::Otel);
        let p = pod(
            json!([{"name": "OTEL_TRACES_EXPORTER", "value": "none"}]),
            PRIVATE,
        );
        assert_eq!(tracer_of(&p["metadata"], &p["spec"]), Tracer::None);
        let p = pod(
            json!([{"name": "JAVA_OPTS", "value": "-javaagent:/app/dd-java-agent.jar"}]),
            PRIVATE,
        );
        assert_eq!(tracer_of(&p["metadata"], &p["spec"]), Tracer::Datadog);
        let p = pod(
            json!([{"name": "DD_DOTNET_TRACER_HOME", "value": "/opt/dd"}]),
            PRIVATE,
        );
        assert_eq!(tracer_of(&p["metadata"], &p["spec"]), Tracer::Datadog);
        let mut p = pod(json!([]), PRIVATE);
        p["metadata"]["labels"][SDK_LABEL] = json!("sdk");
        assert_eq!(tracer_of(&p["metadata"], &p["spec"]), Tracer::Otel);
        // What this webhook added is not a tracer of the team's.
        p["metadata"]["annotations"] = json!({ANNOTATION: "inject-java"});
        assert_eq!(tracer_of(&p["metadata"], &p["spec"]), Tracer::None);
    }

    #[test]
    fn owners_and_registries() {
        let p = pod(json!([]), PRIVATE);
        assert_eq!(
            workload_of(&p["metadata"]),
            Some(("Deployment".into(), "orders".into()))
        );
        let sts = json!({"ownerReferences": [{"kind": "StatefulSet", "name": "solr", "controller": true}]});
        assert_eq!(
            workload_of(&sts),
            Some(("StatefulSet".into(), "solr".into()))
        );
        let job = json!({"ownerReferences": [{"kind": "Job", "name": "nightly-29913460", "controller": true}]});
        assert_eq!(workload_of(&job), None);
        assert_eq!(workload_of(&json!({})), None);
        assert_eq!(registry("nginx:1.27-alpine"), "");
        assert_eq!(registry("bitnami/redis:7"), "");
        assert_eq!(registry("ghcr.io/x/y:1"), "ghcr.io");
        assert_eq!(registry(PRIVATE), "exampleacr.azurecr.io");
        assert_eq!(registry("localhost:5000/x"), "localhost:5000");
        assert!(all_public(
            &json!({"containers": [{"image": "nginx:1"}, {"image": "quay.io/a/b"}]})
        ));
        assert!(!all_public(
            &json!({"containers": [{"image": "nginx:1"}, {"image": PRIVATE}]})
        ));
    }

    #[test]
    fn decisions() {
        let pol = policy();
        let d = |env: Value, image: &str, ns: &str, name: &str| {
            let p = pod(env, image);
            decide(ns, "Deployment", name, &p["metadata"], &p["spec"], &pol).map(|d| d.action)
        };
        assert_eq!(d(json!([]), PRIVATE, "other", "orders"), None);
        assert_eq!(
            d(json!([]), PRIVATE, "shop", "orders").as_deref(),
            Some("inject-java")
        );
        assert_eq!(
            d(json!([]), "eclipse-temurin:21", "shop", "orders").as_deref(),
            Some("skip-public")
        );
        assert_eq!(
            d(json!([]), PRIVATE, "shop", "web").as_deref(),
            Some("skip")
        );
        assert_eq!(
            d(
                json!([{"name": "OTEL_SERVICE_NAME", "value": "x"}]),
                PRIVATE,
                "shop",
                "orders"
            )
            .as_deref(),
            Some("skip-otel")
        );
        assert_eq!(
            d(
                json!([{"name": "DD_SERVICE", "value": "x"}]),
                PRIVATE,
                "shop",
                "orders"
            )
            .as_deref(),
            Some("datadog")
        );
        let mut over = policy();
        over.workloads[0].source = "override".into();
        let p = pod(json!([]), "eclipse-temurin:21");
        assert_eq!(
            decide(
                "shop",
                "Deployment",
                "orders",
                &p["metadata"],
                &p["spec"],
                &over
            )
            .unwrap()
            .action,
            "inject-java"
        );
    }

    #[test]
    fn java_is_injected_and_keeps_the_teams_options() {
        let mut p = pod(
            json!([{"name": "JAVA_TOOL_OPTIONS", "value": "-Xmx512m"}, {"name": "SPRING_PROFILES_ACTIVE", "value": "sit"}]),
            PRIVATE,
        );
        let body = json!({"request": {"uid": "u1", "kind": {"kind": "Pod"}, "operation": "CREATE", "namespace": "shop", "object": p.clone()}});
        let answer = review(&body, &policy(), &images(), &PORTS);
        assert_eq!(answer["response"]["uid"], "u1");
        assert_eq!(answer["response"]["allowed"], true);
        let ops: Value = serde_json::from_slice(
            &crate::enroll::unbase64(answer["response"]["patch"].as_str().unwrap()).unwrap(),
        )
        .unwrap();
        apply(&mut p, ops.as_array().unwrap());
        let c = &p["spec"]["containers"][0];
        let env = env_map(c);
        assert_eq!(
            c["env"][0]["name"], NODE_IP,
            "the node IP comes first so others can refer to it"
        );
        assert_eq!(
            env["JAVA_TOOL_OPTIONS"],
            "-Xmx512m -javaagent:/otel-auto-instrumentation-java/javaagent.jar"
        );
        assert_eq!(env["SPRING_PROFILES_ACTIVE"], "sit");
        assert_eq!(
            env["OTEL_EXPORTER_OTLP_ENDPOINT"],
            "http://$(ARTEMIS_NODE_IP):34318"
        );
        assert_eq!(env["OTEL_SERVICE_NAME"], "orders");
        assert_eq!(
            p["spec"]["initContainers"][0]["image"],
            "mirror/autoinstrumentation-java:2.10.0"
        );
        assert_eq!(
            p["spec"]["initContainers"][0]["command"],
            json!([
                "cp",
                "/javaagent.jar",
                "/otel-auto-instrumentation-java/javaagent.jar"
            ])
        );
        assert_eq!(p["spec"]["volumes"][0]["name"], VOLUME);
        assert_eq!(
            c["volumeMounts"][0]["mountPath"],
            "/otel-auto-instrumentation-java"
        );
        assert_eq!(p["metadata"]["annotations"][ANNOTATION], "inject-java");
        assert_eq!(p["metadata"]["labels"][SDK_LABEL], "sdk");
        assert_eq!(p["metadata"]["labels"]["app"], "orders");
    }

    #[test]
    fn other_languages_and_a_pod_without_env() {
        for (language, var, want) in [
            ("nodejs", "NODE_OPTIONS", "--require /otel-auto-instrumentation-nodejs/autoinstrumentation.js"),
            ("python", "PYTHONPATH", "/otel-auto-instrumentation-python/opentelemetry/instrumentation/auto_instrumentation:/otel-auto-instrumentation-python"),
            ("dotnet", "DOTNET_STARTUP_HOOKS", "/otel-auto-instrumentation-dotnet/net/OpenTelemetry.AutoInstrumentation.StartupHook.dll"),
        ] {
            let mut pol = policy();
            pol.workloads[0].language = language.into();
            let mut p = pod(Value::Null, PRIVATE);
            p["spec"]["containers"][0].as_object_mut().unwrap().remove("env");
            let d = decide("shop", "Deployment", "orders", &p["metadata"], &p["spec"], &pol).unwrap();
            let ops = patch(&p["metadata"], &p["spec"], "orders", &d, &images(), &PORTS, false);
            apply(&mut p, &ops);
            assert_eq!(env_map(&p["spec"]["containers"][0])[var], want, "{language}");
            assert_eq!(p["metadata"]["annotations"][ANNOTATION], format!("inject-{language}"));
        }
    }

    fn off() -> Policy {
        Policy {
            datadog_off: true,
            ..policy()
        }
    }

    fn assert_datadog_off(env: &BTreeMap<String, Value>) {
        for (name, value) in DATADOG_OFF {
            assert_eq!(env[name], value, "{name}");
        }
    }

    #[test]
    fn datadog_off_quiets_dd_trace_beside_the_apps_own_sdk() {
        // DemoShop's Next.js apps: OpenTelemetry from the image, dd-trace from
        // the code, DD_PROFILING_ENABLED from the team.
        let mut p = pod(
            json!([
                {"name": "OTEL_EXPORTER_OTLP_ENDPOINT", "value": "http://$(HOST_IP):34318"},
                {"name": "DD_PROFILING_ENABLED", "value": "true"},
                {"name": "DD_SERVICE", "valueFrom": {"fieldRef": {"fieldPath": "metadata.name"}}},
            ]),
            PRIVATE,
        );
        let d = decide(
            "shop",
            "Deployment",
            "orders",
            &p["metadata"],
            &p["spec"],
            &off(),
        )
        .unwrap();
        assert_eq!(d.action, "skip-otel");
        let ops = patch(
            &p["metadata"],
            &p["spec"],
            "orders",
            &d,
            &images(),
            &PORTS,
            true,
        );
        apply(&mut p, &ops);
        let env = env_map(&p["spec"]["containers"][0]);
        assert_datadog_off(&env);
        assert_eq!(
            env["OTEL_EXPORTER_OTLP_ENDPOINT"],
            "http://$(HOST_IP):34318"
        );
        assert!(
            env.contains_key("DD_SERVICE"),
            "the team's other DD_ settings stay"
        );
        assert!(
            p["spec"]["initContainers"].is_null(),
            "their own SDK stays theirs"
        );
        assert_eq!(p["metadata"]["annotations"][DATADOG_ANNOTATION], "off");
        assert_eq!(p["metadata"]["annotations"][ANNOTATION], "skip-otel");
        let names: Vec<&str> = p["spec"]["containers"][0]["env"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        let mut unique = names.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(names.len(), unique.len(), "no name twice: {names:?}");
    }

    #[test]
    fn datadog_off_traces_a_datadog_pod_with_opentelemetry() {
        let mut p = pod(
            json!([
                {"name": "DD_AGENT_HOST", "value": "datadog-agent.datadog.svc.cluster.local"},
                {"name": "DD_TRACE_ENABLED", "value": "true"},
                {"name": "JAVA_OPTS", "value": "-javaagent:/app/dd-java-agent.jar"},
            ]),
            PRIVATE,
        );
        let d = decide(
            "shop",
            "Deployment",
            "orders",
            &p["metadata"],
            &p["spec"],
            &off(),
        )
        .unwrap();
        assert_eq!(
            (d.action.as_str(), d.tracer),
            ("inject-java", Tracer::Datadog)
        );
        let ops = patch(
            &p["metadata"],
            &p["spec"],
            "orders",
            &d,
            &images(),
            &PORTS,
            true,
        );
        apply(&mut p, &ops);
        let c = &p["spec"]["containers"][0];
        let env = env_map(c);
        assert_datadog_off(&env);
        // ARTEMIS_NODE_IP went first, so the replace had to look one further.
        assert_eq!(c["env"][0]["name"], NODE_IP);
        assert_eq!(
            env["DD_AGENT_HOST"],
            "datadog-agent.datadog.svc.cluster.local"
        );
        assert!(env["JAVA_TOOL_OPTIONS"]
            .as_str()
            .unwrap()
            .contains("javaagent"));
        assert_eq!(p["spec"]["initContainers"][0]["name"], "artemis-apm-java");
    }

    #[test]
    fn datadog_off_reaches_a_pod_without_env_or_language() {
        let mut p = pod(Value::Null, PRIVATE);
        p["spec"]["containers"][0]
            .as_object_mut()
            .unwrap()
            .remove("env");
        p["spec"]["containers"].as_array_mut().unwrap().push(
            json!({"name": "sidecar", "image": PRIVATE, "env": [{"name": "A", "value": "1"}]}),
        );
        let mut other = off();
        other.workloads.clear();
        let d = decide(
            "shop",
            "Deployment",
            "orders",
            &p["metadata"],
            &p["spec"],
            &other,
        )
        .unwrap();
        assert_eq!(d.action, "skip");
        let ops = patch(
            &p["metadata"],
            &p["spec"],
            "orders",
            &d,
            &images(),
            &PORTS,
            true,
        );
        apply(&mut p, &ops);
        assert_datadog_off(&env_map(&p["spec"]["containers"][0]));
        assert_datadog_off(&env_map(&p["spec"]["containers"][1]));
        // Kept off: nothing changes for a cluster that keeps Datadog.
        let keep = patch(
            &p["metadata"],
            &p["spec"],
            "orders",
            &d,
            &images(),
            &PORTS,
            false,
        );
        assert!(!keep
            .iter()
            .any(|o| o.to_string().contains("DD_TRACE_ENABLED")));
    }

    #[test]
    fn datadog_off_counts_a_pod_current_only_once_it_is_off() {
        let template = pod(
            json!([{"name": "OTEL_SERVICE_NAME", "value": "orders"}]),
            PRIVATE,
        );
        let deployment = json!({"metadata": {"namespace": "shop", "name": "orders"}, "spec": {"template": template}});
        let mut old = template.clone();
        old["metadata"]["namespace"] = json!("shop");
        old["status"] = json!({"phase": "Running"});
        let mut new = old.clone();
        new["metadata"]["annotations"] = json!({DATADOG_ANNOTATION: "off"});
        let r = rows(
            &off(),
            &[("Deployment".into(), deployment.clone())],
            &[old.clone(), new],
        );
        assert_eq!(
            (r[0].pods, r[0].current, r[0].action.as_str()),
            (2, 1, "skip-otel")
        );
        let r = rows(&policy(), &[("Deployment".into(), deployment)], &[old]);
        assert_eq!(r[0].current, 1);
    }

    #[test]
    fn datadog_is_pointed_at_the_agent() {
        let mut p = pod(
            json!([
                {"name": "DD_AGENT_HOST", "value": "datadog-agent.datadog.svc.cluster.local"},
                {"name": "DD_TRACE_AGENT_PORT", "value": "8126"},
                {"name": "JAVA_OPTS", "value": "-javaagent:/app/dd-java-agent.jar"},
                {"name": "DD_SERVICE", "value": "demo-shop-be-cms"},
            ]),
            PRIVATE,
        );
        let d = decide(
            "shop",
            "Deployment",
            "orders",
            &p["metadata"],
            &p["spec"],
            &policy(),
        )
        .unwrap();
        assert_eq!(d.action, "datadog");
        let ops = patch(
            &p["metadata"],
            &p["spec"],
            "orders",
            &d,
            &images(),
            &PORTS,
            false,
        );
        apply(&mut p, &ops);
        let env = env_map(&p["spec"]["containers"][0]);
        assert_eq!(env["DD_AGENT_HOST"], "$(ARTEMIS_NODE_IP)");
        assert_eq!(env["DD_SERVICE"], "demo-shop-be-cms");
        assert_eq!(env["JAVA_OPTS"], "-javaagent:/app/dd-java-agent.jar");
        assert_eq!(p["spec"]["containers"][0]["env"][0]["name"], NODE_IP);
        assert!(p["spec"]["initContainers"].is_null(), "no second tracer");
        assert_eq!(p["metadata"]["labels"][SDK_LABEL], "sdk");
    }

    #[test]
    fn a_reference_it_cannot_extend_is_left_alone() {
        let mut p = pod(
            json!([{"name": "JAVA_TOOL_OPTIONS", "valueFrom": {"configMapKeyRef": {"name": "x", "key": "y"}}}]),
            PRIVATE,
        );
        let d = decide(
            "shop",
            "Deployment",
            "orders",
            &p["metadata"],
            &p["spec"],
            &policy(),
        )
        .unwrap();
        let ops = patch(
            &p["metadata"],
            &p["spec"],
            "orders",
            &d,
            &images(),
            &PORTS,
            false,
        );
        apply(&mut p, &ops);
        assert_eq!(p["metadata"]["annotations"][ANNOTATION], "skip-env-ref");
        assert!(p["spec"]["initContainers"].is_null());
    }

    #[test]
    fn anything_else_is_admitted_unchanged() {
        let p = pod(json!([]), PRIVATE);
        for body in [
            json!({"request": {"uid": "a", "kind": {"kind": "Pod"}, "operation": "UPDATE", "namespace": "shop", "object": p}}),
            json!({"request": {"uid": "b", "kind": {"kind": "Pod"}, "operation": "CREATE", "namespace": "other", "object": p}}),
            json!({"request": {"uid": "c", "kind": {"kind": "Secret"}, "operation": "CREATE", "namespace": "shop"}}),
            json!({}),
        ] {
            let a = review(&body, &policy(), &images(), &PORTS);
            assert_eq!(a["response"]["allowed"], true);
            assert!(a["response"]["patch"].is_null());
        }
    }

    #[test]
    fn rows_count_pods_waiting_for_a_restart() {
        let template = pod(json!([]), PRIVATE);
        let deployment = json!({"metadata": {"namespace": "shop", "name": "orders"}, "spec": {"template": template}});
        let mut old = template.clone();
        old["metadata"]["namespace"] = json!("shop");
        old["status"] = json!({"phase": "Running"});
        let mut new = old.clone();
        new["metadata"]["annotations"] = json!({ANNOTATION: "inject-java"});
        let r = rows(&policy(), &[("Deployment".into(), deployment)], &[old, new]);
        assert_eq!(r.len(), 1);
        assert_eq!(
            (
                r[0].pods,
                r[0].current,
                r[0].action.as_str(),
                r[0].tracer.as_str()
            ),
            (2, 1, "inject-java", "none")
        );
    }

    #[test]
    fn merge_keeps_workloads_when_missing() {
        let before = policy();
        let next = Policy::merge(
            Some(&before),
            &json!({"revision": 4, "namespaces": ["shop", "api"]}),
        )
        .unwrap();
        assert_eq!(next.revision, 4);
        assert_eq!(next.workloads, before.workloads);
        let cleared = Policy::merge(
            Some(&before),
            &json!({"revision": 5, "namespaces": [], "workloads": []}),
        )
        .unwrap();
        assert!(cleared.workloads.is_empty());
    }

    #[test]
    fn the_pipelines_commit_reaches_the_tracer() {
        let meta = json!({"annotations": {"artemis.example.com/commit": "ABCDEF1234", "artemis.example.com/repository": "https://git.example.com/X/_git/orders.git"}});
        assert_eq!(
            vcs_of(&meta),
            Some((
                "abcdef1234".into(),
                "https://git.example.com/X/_git/orders".into()
            ))
        );
        assert_eq!(
            vcs_of(
                &json!({"annotations": {"artemis.example.com/commit": "main", "artemis.example.com/repository": "https://x/_git/y"}})
            ),
            None
        );
        assert_eq!(
            vcs_attributes("abc1234", "https://h/a,b=c"),
            "vcs.ref.head.revision=abc1234,vcs.repository.url.full=https://h/a%2Cb%3Dc"
        );

        let spec = json!({"containers": [{"name": "app", "env": [{"name": "OTEL_RESOURCE_ATTRIBUTES", "value": "team=orders"}]}]});
        let d = Decision {
            action: "inject-java".into(),
            tracer: Tracer::None,
            language: Some("java".into()),
        };
        let ops = patch(&meta, &spec, "orders", &d, &images(), &PORTS, false);
        let res = ops
            .iter()
            .find(|o| o["path"] == "/spec/containers/0/env/1/value")
            .expect("appended");
        assert_eq!(res["value"], "team=orders,vcs.ref.head.revision=abcdef1234,vcs.repository.url.full=https://git.example.com/X/_git/orders");

        let dd = json!({"containers": [{"name": "app", "env": [{"name": "DD_SERVICE", "value": "orders"}, {"name": "DD_GIT_COMMIT_SHA", "value": "theirs"}]}]});
        let d = Decision {
            action: "datadog".into(),
            tracer: Tracer::Datadog,
            language: None,
        };
        let ops = patch(&meta, &dd, "orders", &d, &images(), &PORTS, false);
        let added: Vec<&str> = ops
            .iter()
            .filter_map(|o| o["value"]["name"].as_str())
            .collect();
        assert!(added.contains(&"DD_GIT_REPOSITORY_URL"), "{added:?}");
        assert!(
            !added.contains(&"DD_GIT_COMMIT_SHA"),
            "the team's own value is kept"
        );
    }

    #[test]
    fn selector_and_time() {
        assert_eq!(
            selector(&[])["matchExpressions"][0]["values"],
            json!([NONE])
        );
        assert_eq!(
            selector(&["a".into()])["matchExpressions"][0]["values"],
            json!(["a"])
        );
        let aks = json!({"matchExpressions": [
            {"key": NAMESPACE_KEY, "operator": "In", "values": [NONE]},
            {"key": "control-plane", "operator": "NotIn", "values": ["true"]},
            {"key": "kubernetes.azure.com/managedby", "operator": "NotIn", "values": ["aks"]}
        ]});
        let on = keep_others(&aks, &["a".into()]);
        assert_eq!(on["matchExpressions"][0]["values"], json!(["a"]));
        assert_eq!(on["matchExpressions"].as_array().unwrap().len(), 3);
        assert_eq!(
            keep_others(&on, &["a".into()]),
            on,
            "settled: no patch every pass"
        );
        assert_eq!(keep_others(&Value::Null, &[]), selector(&[]));
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_794_830_400), "2026-11-16T12:00:00Z");
    }

    #[test]
    fn a_report_carries_a_failed_restart_and_reads_an_older_one() {
        // Written by 0.18.1: no restart_failed; read back on start, done carries over.
        let old: Report =
            serde_json::from_str(r#"{"revision":3,"webhook":"","workloads":[],"restart_done":7}"#)
                .unwrap();
        assert_eq!((old.restart_done, old.restart_failed.clone()), (7, None));
        assert!(!serde_json::to_string(&old)
            .unwrap()
            .contains("restart_failed"));
        let failed = Report {
            restart_failed: Some(RestartFailure {
                id: 8,
                message: "forbidden".into(),
            }),
            restart_done: 8,
            ..old
        };
        let text = serde_json::to_string(&failed).unwrap();
        assert!(
            text.contains(r#""restart_failed":{"id":8,"message":"forbidden"}"#),
            "{text}"
        );
        assert_eq!(serde_json::from_str::<Report>(&text).unwrap(), failed);
    }

    #[test]
    fn a_listed_pod_reads_as_its_full_object_does() {
        let pod = json!({
            "metadata": {
                "namespace": "ospapi-dev", "name": "api-7d9f-x",
                "labels": {"pod-template-hash": "7d9f", "app": "api"},
                "annotations": {ANNOTATION: "inject-nodejs", "other": "x"},
                "ownerReferences": [{"kind": "ReplicaSet", "name": "api-7d9f", "controller": true}]
            },
            "spec": {"containers": [{"name": "api", "image": "x"}]},
            "status": {"phase": "Running"}
        });
        let fields: PodFields = serde_json::from_value(pod.clone()).unwrap();
        let seen = fields.seen();
        assert_eq!(seen, PodSeen::of(&pod));
        assert_eq!(seen.workload, Some(("Deployment".into(), "api".into())));
        let done: PodFields = serde_json::from_value(
            json!({"metadata": {"namespace": "a"}, "status": {"phase": "Succeeded"}}),
        )
        .unwrap();
        assert!(!done.seen().live);
    }
}
