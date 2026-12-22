//! `artemis-sensor control`: the cluster's remote control. A small Deployment
//! asks Artemis Insight every minute, signed with the cluster's own certificate
//! key, what its agents should do, and does it:
//!
//! - run: nothing, or roll out a newer agent image from the same repository;
//! - paused: the DaemonSets are kept off every node and the Deployments and
//!   StatefulSets at zero, so nothing is collected or sent (the controller
//!   itself and the certificate renewal keep running);
//! - removed: the release uninstalls itself.
//!
//! It only ever touches objects of its own Helm release, read from the release
//! record Helm keeps in the namespace, and checks each one's Helm annotations
//! before deleting it.

use crate::enroll::{der, env, field, public_agent, unbase64};
use crate::kube::Kube;
use crate::log;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use serde_json::{json, Value};
use std::io::Read;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PAUSED_LABEL: &str = "artemis.example.com/paused";
const PAUSED_REPLICAS: &str = "artemis.example.com/paused-replicas";
const MERGE: &str = "application/merge-patch+json";
const JSON_PATCH: &str = "application/json-patch+json";
/// Polls this often while a rollout is under way.
const ROLLING_POLL: u64 = 15;
const DEFAULT_POLL: u64 = 60;

struct Config {
    namespace: String,
    release: String,
    cluster: String,
    secret: String,
    url: String,
    /// The controller's own Deployment, image and cluster RBAC.
    own: String,
    own_image: String,
    own_rbac: String,
    /// The cluster agent's ClusterRole, which the controller keeps current.
    agent_rbac: String,
    /// The chart runs the APM container (`ARTEMIS_APM=on`, chart 0.17).
    apm: bool,
}

impl Config {
    fn from_env() -> Result<Config, String> {
        Ok(Config {
            namespace: env("POD_NAMESPACE")?,
            release: env("ARTEMIS_RELEASE")?,
            cluster: env("ARTEMIS_CLUSTER")?,
            secret: env("ARTEMIS_TLS_SECRET")?,
            url: format!("{}/agent/control", env("ARTEMIS_ENROLL_URL")?),
            own: env("ARTEMIS_CONTROL_NAME")?,
            own_image: env("ARTEMIS_CONTROL_IMAGE")?,
            own_rbac: env("ARTEMIS_CONTROL_RBAC")?,
            // Charts before 0.15 do not set it; the name is the same.
            agent_rbac: std::env::var("ARTEMIS_SENSOR_RBAC").unwrap_or_else(|_| {
                format!(
                    "artemis-sensor-cluster-{}",
                    env("POD_NAMESPACE").unwrap_or_default()
                )
            }),
            apm: std::env::var("ARTEMIS_APM").is_ok_and(|v| v == "on"),
        })
    }
}

/// One object of the Helm release.
#[derive(Clone, Debug, PartialEq)]
pub struct Object {
    pub kind: String,
    pub name: String,
    pub namespace: Option<String>,
}

const CLUSTER_KINDS: [&str; 6] = [
    "ClusterRole",
    "ClusterRoleBinding",
    "PriorityClass",
    "Namespace",
    "ValidatingWebhookConfiguration",
    "MutatingWebhookConfiguration",
];
const WORKLOADS: [&str; 4] = ["DaemonSet", "Deployment", "StatefulSet", "CronJob"];

fn plural(kind: &str) -> String {
    let lower = kind.to_ascii_lowercase();
    if let Some(stem) = lower.strip_suffix('y') {
        format!("{stem}ies")
    } else if lower.ends_with('s') {
        format!("{lower}es")
    } else {
        format!("{lower}s")
    }
}

/// The API path of an object, for the kinds the chart creates.
pub fn object_path(kind: &str, namespace: &str, name: &str) -> Option<String> {
    let group = match kind {
        "DaemonSet" | "Deployment" | "StatefulSet" => "apis/apps/v1",
        "CronJob" | "Job" => "apis/batch/v1",
        "ConfigMap" | "Secret" | "Service" | "ServiceAccount" | "Namespace" => "api/v1",
        "Role" | "RoleBinding" | "ClusterRole" | "ClusterRoleBinding" => {
            "apis/rbac.authorization.k8s.io/v1"
        }
        "NetworkPolicy" => "apis/networking.k8s.io/v1",
        "PriorityClass" => "apis/scheduling.k8s.io/v1",
        "ValidatingWebhookConfiguration" | "MutatingWebhookConfiguration" => {
            "apis/admissionregistration.k8s.io/v1"
        }
        _ => return None,
    };
    if CLUSTER_KINDS.contains(&kind) {
        Some(format!("/{group}/{}/{name}", plural(kind)))
    } else {
        Some(format!(
            "/{group}/namespaces/{namespace}/{}/{name}",
            plural(kind)
        ))
    }
}

/// The objects in a rendered manifest: each document's kind, metadata.name and
/// metadata.namespace, in block or flow style.
pub fn manifest_objects(manifest: &str) -> Vec<Object> {
    let mut objects = Vec::new();
    for doc in manifest.split("\n---") {
        let mut kind = None;
        let mut name = None;
        let mut namespace = None;
        let mut in_metadata = false;
        for line in doc.lines() {
            if let Some(k) = line.strip_prefix("kind:") {
                kind = Some(k.trim().trim_matches('"').to_string());
                in_metadata = false;
            } else if let Some(rest) = line.strip_prefix("metadata:") {
                let rest = rest.trim();
                in_metadata = rest.is_empty();
                if let Some(flow) = rest.strip_prefix('{') {
                    for part in flow.trim_end_matches('}').split(',') {
                        if let Some((key, value)) = part.split_once(':') {
                            let value = value.trim().trim_matches('"').to_string();
                            match key.trim() {
                                "name" => name = Some(value),
                                "namespace" => namespace = Some(value),
                                _ => {}
                            }
                        }
                    }
                }
            } else if in_metadata {
                if !line.starts_with(' ') && !line.is_empty() {
                    in_metadata = false;
                } else if let Some(v) = line.strip_prefix("  name:") {
                    name.get_or_insert(v.trim().trim_matches('"').to_string());
                } else if let Some(v) = line.strip_prefix("  namespace:") {
                    namespace.get_or_insert(v.trim().trim_matches('"').to_string());
                }
            }
        }
        if let (Some(kind), Some(name)) = (kind, name) {
            objects.push(Object {
                kind,
                name,
                namespace,
            });
        }
    }
    objects
}

/// The deployed release's manifest and hook manifests, from Helm's record.
fn release_objects(kube: &Kube, cfg: &Config) -> Result<(Vec<Object>, Vec<String>), String> {
    let secrets: Vec<Value> = kube.list_as(&format!(
        "/api/v1/namespaces/{}/secrets?labelSelector=owner%3Dhelm%2Cname%3D{}%2Cstatus%3Ddeployed",
        cfg.namespace, cfg.release
    ))?;
    let secret = secrets
        .iter()
        .max_by_key(|s| {
            s["metadata"]["labels"]["version"]
                .as_str()
                .and_then(|v| v.parse::<u32>().ok())
        })
        .ok_or("no deployed Helm release record")?;
    let names: Vec<String> = secrets
        .iter()
        .filter_map(|s| s["metadata"]["name"].as_str().map(String::from))
        .collect();
    let record = field(secret, "release").ok_or("the Helm record holds no release")?;
    let gz = unbase64(record.trim())?;
    let mut text = String::new();
    flate2::read::GzDecoder::new(gz.as_slice())
        .read_to_string(&mut text)
        .map_err(|e| format!("the Helm record: {e}"))?;
    let release: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let mut objects = manifest_objects(release["manifest"].as_str().unwrap_or_default());
    for hook in release["hooks"].as_array().into_iter().flatten() {
        objects.extend(manifest_objects(
            hook["manifest"].as_str().unwrap_or_default(),
        ));
    }
    for object in &mut objects {
        if !CLUSTER_KINDS.contains(&object.kind.as_str()) && object.namespace.is_none() {
            object.namespace = Some(cfg.namespace.clone());
        }
    }
    Ok((objects, names))
}

/// The repository of an image reference, without tag and digest.
pub fn repository(image: &str) -> &str {
    let image = image.split('@').next().unwrap_or(image);
    let slash = image.rfind('/').unwrap_or(0);
    match image.rfind(':') {
        Some(colon) if colon > slash => &image[..colon],
        _ => image,
    }
}

/// The pod template of a workload.
fn template(kind: &str, object: &Value) -> Value {
    if kind == "CronJob" {
        object["spec"]["jobTemplate"]["spec"]["template"].clone()
    } else {
        object["spec"]["template"].clone()
    }
}

fn template_path(kind: &str) -> &'static str {
    if kind == "CronJob" {
        "/spec/jobTemplate/spec/template/spec"
    } else {
        "/spec/template/spec"
    }
}

/// JSON patch operations that move every container of `repo` to `image`.
pub fn image_patch(kind: &str, object: &Value, repo: &str, image: &str) -> Vec<Value> {
    let spec = &template(kind, object)["spec"];
    let mut ops = Vec::new();
    for list in ["initContainers", "containers"] {
        for (i, c) in spec[list].as_array().into_iter().flatten().enumerate() {
            let current = c["image"].as_str().unwrap_or_default();
            if repository(current) == repo && current != image {
                ops.push(json!({"op": "replace", "path": format!("{}/{list}/{i}/image", template_path(kind)), "value": image}));
            }
        }
    }
    ops
}

fn agent_image(kind: &str, object: &Value, repo: &str) -> Option<String> {
    let spec = &template(kind, object)["spec"];
    spec["containers"]
        .as_array()?
        .iter()
        .filter_map(|c| c["image"].as_str())
        .find(|i| repository(i) == repo)
        .map(String::from)
}

fn count(value: &Value) -> i64 {
    value.as_i64().unwrap_or(0)
}

/// desired, ready and updated replicas (or nodes).
fn progress(kind: &str, object: &Value) -> (i64, i64, i64) {
    let status = &object["status"];
    match kind {
        "DaemonSet" => (
            count(&status["desiredNumberScheduled"]),
            count(&status["numberReady"]),
            count(&status["updatedNumberScheduled"]),
        ),
        "Deployment" | "StatefulSet" => (
            object["spec"]["replicas"].as_i64().unwrap_or(1),
            count(&status["readyReplicas"]),
            count(&status["updatedReplicas"]),
        ),
        _ => (0, 0, 0),
    }
}

fn annotation<'a>(object: &'a Value, key: &str) -> Option<&'a str> {
    object["metadata"]["annotations"][key].as_str()
}

/// Whether an object belongs to this Helm release.
fn owned(object: &Value, cfg: &Config) -> bool {
    annotation(object, "meta.helm.sh/release-name") == Some(cfg.release.as_str())
        && annotation(object, "meta.helm.sh/release-namespace") == Some(cfg.namespace.as_str())
}

struct Workload {
    object: Object,
    path: String,
    value: Value,
}

fn workloads(kube: &Kube, objects: &[Object]) -> Vec<Workload> {
    objects
        .iter()
        .filter(|o| WORKLOADS.contains(&o.kind.as_str()))
        .filter_map(|o| {
            let path = object_path(&o.kind, o.namespace.as_deref()?, &o.name)?;
            match kube.get(&path) {
                Ok(Some(value)) => Some(Workload {
                    object: o.clone(),
                    path,
                    value,
                }),
                Ok(None) => None,
                Err(e) => {
                    log::warn("reading a workload failed", &[("err", &e)]);
                    None
                }
            }
        })
        .collect()
}

fn is_paused(w: &Workload) -> bool {
    match w.object.kind.as_str() {
        "DaemonSet" => {
            template("DaemonSet", &w.value)["spec"]["nodeSelector"][PAUSED_LABEL].as_str()
                == Some("true")
        }
        _ => {
            annotation(&w.value, PAUSED_REPLICAS).is_some()
                || annotation(&w.value, PAUSED_LABEL).is_some()
        }
    }
}

/// Keeps every workload but the controller and the renewal stopped.
fn pause(kube: &Kube, cfg: &Config, list: &[Workload]) -> Result<(), String> {
    for w in list {
        if w.object.name == cfg.own || is_paused(w) {
            continue;
        }
        match w.object.kind.as_str() {
            "DaemonSet" => kube.patch(
                &w.path,
                MERGE,
                &json!({"spec": {"template": {"spec": {"nodeSelector": {PAUSED_LABEL: "true"}}}}}),
            )?,
            "Deployment" | "StatefulSet" => {
                let replicas = w.value["spec"]["replicas"].as_i64().unwrap_or(1);
                kube.patch(
                    &w.path,
                    MERGE,
                    &json!({"metadata": {"annotations": {PAUSED_REPLICAS: replicas.to_string()}}, "spec": {"replicas": 0}}),
                )?
            }
            "CronJob" if w.object.name != "artemis-renew" => kube.patch(
                &w.path,
                MERGE,
                &json!({"metadata": {"annotations": {PAUSED_LABEL: "true"}}, "spec": {"suspend": true}}),
            )?,
            _ => {}
        }
    }
    Ok(())
}

/// Undoes pause: only what pause did.
fn resume(kube: &Kube, list: &[Workload]) -> Result<(), String> {
    for w in list.iter().filter(|w| is_paused(w)) {
        match w.object.kind.as_str() {
            "DaemonSet" => kube.patch(
                &w.path,
                MERGE,
                &json!({"spec": {"template": {"spec": {"nodeSelector": {PAUSED_LABEL: null}}}}}),
            )?,
            "Deployment" | "StatefulSet" => {
                let replicas = annotation(&w.value, PAUSED_REPLICAS)
                    .and_then(|r| r.parse::<i64>().ok())
                    .unwrap_or(1);
                kube.patch(
                    &w.path,
                    MERGE,
                    &json!({"metadata": {"annotations": {PAUSED_REPLICAS: null}}, "spec": {"replicas": replicas}}),
                )?
            }
            "CronJob" => kube.patch(
                &w.path,
                MERGE,
                &json!({"metadata": {"annotations": {PAUSED_LABEL: null}}, "spec": {"suspend": false}}),
            )?,
            _ => {}
        }
    }
    Ok(())
}

/// One step of moving every workload to `image`. The DaemonSets update on
/// delete, so their pods are replaced one node at a time, only while every
/// other node is ready. The controller moves itself last. Returns whether the
/// rollout is finished, and what it is doing.
fn update(
    kube: &Kube,
    cfg: &Config,
    list: &[Workload],
    image: &str,
) -> Result<(bool, String), String> {
    let repo = repository(&cfg.own_image);
    let mut done = true;
    let mut note = String::new();
    for w in list.iter().filter(|w| w.object.name != cfg.own) {
        let ops = image_patch(&w.object.kind, &w.value, repo, image);
        if !ops.is_empty() {
            kube.patch(&w.path, JSON_PATCH, &Value::Array(ops))?;
            done = false;
            continue;
        }
        let (desired, ready, updated) = progress(&w.object.kind, &w.value);
        if updated < desired || ready < desired {
            done = false;
            if note.is_empty() {
                note = format!(
                    "rolling {}: {updated} of {desired} on {}",
                    w.object.name,
                    version(image)
                );
            }
        }
        let on_delete = w.value["spec"]["updateStrategy"]["type"].as_str() == Some("OnDelete");
        if w.object.kind == "DaemonSet" && on_delete && updated < desired && ready >= desired {
            replace_one_pod(kube, w, repo, image)?;
        }
    }
    if done {
        if let Some(own) = list.iter().find(|w| w.object.name == cfg.own) {
            let ops = image_patch("Deployment", &own.value, repo, image);
            if !ops.is_empty() {
                log::info("updating the controller itself", &[("image", image)]);
                kube.patch(&own.path, JSON_PATCH, &Value::Array(ops))?;
            }
        }
    }
    Ok((done, note))
}

fn version(image: &str) -> &str {
    let image = image.split('@').next().unwrap_or(image);
    let slash = image.rfind('/').unwrap_or(0);
    match image.rfind(':') {
        Some(colon) if colon > slash => &image[colon + 1..],
        _ => "",
    }
}

fn replace_one_pod(kube: &Kube, w: &Workload, repo: &str, image: &str) -> Result<(), String> {
    let namespace = w.object.namespace.as_deref().unwrap_or_default();
    let labels = w.value["spec"]["selector"]["matchLabels"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    if labels.is_empty() {
        return Ok(());
    }
    let pods: Vec<Value> = kube.list_as(&format!(
        "/api/v1/namespaces/{namespace}/pods?labelSelector={}",
        labels.replace('=', "%3D").replace(',', "%2C")
    ))?;
    let stale = pods.iter().find(|p| {
        p["spec"]["containers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["image"].as_str())
            .any(|i| repository(i) == repo && i != image)
    });
    if let Some(pod) = stale {
        let name = pod["metadata"]["name"].as_str().unwrap_or_default();
        log::info("replacing a pod with the new image", &[("pod", name)]);
        kube.delete(&format!("/api/v1/namespaces/{namespace}/pods/{name}"))?;
    }
    Ok(())
}

/// Uninstalls the release: its cluster-wide objects, then the namespace (or,
/// when other workloads share it, the release's own objects), the controller's
/// own access last.
fn remove(kube: &Kube, cfg: &Config, objects: &[Object], records: &[String]) -> Result<(), String> {
    let own_rbac = |o: &Object| {
        (o.kind == "ClusterRole" || o.kind == "ClusterRoleBinding") && o.name == cfg.own_rbac
    };
    for o in objects.iter().filter(|o| {
        CLUSTER_KINDS.contains(&o.kind.as_str()) && o.kind != "Namespace" && !own_rbac(o)
    }) {
        delete_owned(kube, cfg, o)?;
    }
    for o in objects.iter().filter(|o| o.kind == "Namespace") {
        delete_owned(kube, cfg, o)?;
    }
    // The controller's own cluster access goes now, while it still has it:
    // the binding is handed to the role, so deleting the role takes both. What
    // is left is namespaced and allowed by its Role, the namespace included.
    drop_own_cluster_access(kube, cfg)?;
    if namespace_is_ours(kube, cfg)? {
        log::info("deleting the namespace", &[("namespace", &cfg.namespace)]);
        kube.delete(&format!("/api/v1/namespaces/{}", cfg.namespace))?;
    } else {
        log::info(
            "the namespace is shared; deleting the release's own objects",
            &[],
        );
        // Objects in other namespaces went with those namespaces above.
        let objects: Vec<&Object> = objects
            .iter()
            .filter(|o| o.namespace.as_deref() == Some(cfg.namespace.as_str()))
            .collect();
        let last = |o: &&Object| o.name == cfg.own || o.name.starts_with(&cfg.own);
        for o in objects
            .iter()
            .filter(|o| !CLUSTER_KINDS.contains(&o.kind.as_str()) && !last(o))
        {
            delete_owned(kube, cfg, o)?;
        }
        for name in records {
            kube.delete(&format!(
                "/api/v1/namespaces/{}/secrets/{name}",
                cfg.namespace
            ))?;
        }
        for o in objects
            .iter()
            .filter(|o| !CLUSTER_KINDS.contains(&o.kind.as_str()) && last(o))
        {
            delete_owned(kube, cfg, o)?;
        }
    }
    Ok(())
}

/// A read-only rule the cluster agent's ClusterRole must hold, and the agent
/// setting that needs it. A release names what it needs here; the controller
/// adds what the installed chart lacks, so an update never waits for a
/// `helm upgrade` to read what it was built to read.
struct Need {
    group: &'static str,
    resources: &'static [&'static str],
    verbs: &'static [&'static str],
    /// The cluster agent's env var that turns the feature off with "off".
    feature: &'static str,
}

const AGENT_NEEDS: &[Need] = &[
    Need {
        group: "rbac.authorization.k8s.io",
        resources: &[
            "roles",
            "rolebindings",
            "clusterroles",
            "clusterrolebindings",
        ],
        verbs: &["list"],
        feature: "ARTEMIS_POSTURE",
    },
    Need {
        group: "networking.k8s.io",
        resources: &["networkpolicies"],
        verbs: &["list"],
        feature: "ARTEMIS_POSTURE",
    },
];

const STALE_RBAC: &str = "the agent's permissions are older than its version: upgrade the chart";

/// Whether a rule is one the controller may grant: reads only, never
/// Secrets, never a wildcard or a subresource.
fn grantable(n: &Need) -> bool {
    !n.group.contains('*')
        && !n.verbs.is_empty()
        && n.verbs
            .iter()
            .all(|v| matches!(*v, "get" | "list" | "watch"))
        && !n.resources.is_empty()
        && n.resources
            .iter()
            .all(|r| !r.is_empty() && *r != "secrets" && !r.contains('*') && !r.contains('/'))
}

fn grants(rules: &Value, group: &str, resource: &str, verb: &str) -> bool {
    let has = |v: &Value, want: &str| {
        v.as_array().is_some_and(|a| {
            a.iter()
                .any(|x| x.as_str() == Some(want) || x.as_str() == Some("*"))
        })
    };
    rules.as_array().is_some_and(|rules| {
        rules.iter().any(|r| {
            r["resourceNames"].as_array().is_none_or(|n| n.is_empty())
                && has(&r["apiGroups"], group)
                && has(&r["resources"], resource)
                && has(&r["verbs"], verb)
        })
    })
}

/// The rules of `needs` the role does not already grant, as JSON Patch adds.
fn missing_rules(role: &Value, needs: &[&Need]) -> Vec<Value> {
    let rules = &role["rules"];
    let mut ops = Vec::new();
    if !rules.is_array() {
        ops.push(json!({"op": "add", "path": "/rules", "value": []}));
    }
    let before = ops.len();
    for n in needs.iter().filter(|n| grantable(n)) {
        let held = n
            .resources
            .iter()
            .all(|r| n.verbs.iter().all(|v| grants(rules, n.group, r, v)));
        if !held {
            ops.push(json!({"op": "add", "path": "/rules/-", "value": {
                "apiGroups": [n.group], "resources": n.resources, "verbs": n.verbs,
            }}));
        }
    }
    if ops.len() == before {
        return Vec::new();
    }
    ops
}

fn feature_on(list: &[Workload], name: &str, var: &str) -> bool {
    let Some(w) = list.iter().find(|w| w.object.name == name) else {
        return false;
    };
    let containers = &template(&w.object.kind, &w.value)["spec"]["containers"];
    !containers.as_array().into_iter().flatten().any(|c| {
        c["env"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|e| e["name"].as_str() == Some(var) && e["value"].as_str() == Some("off"))
    })
}

/// Gives the cluster agent's ClusterRole what this release reads. Returns a
/// note for Artemis Insight when the chart's own RBAC keeps the controller
/// from doing so.
fn ensure_agent_rbac(kube: &Kube, cfg: &Config, list: &[Workload]) -> String {
    let path = format!(
        "/apis/rbac.authorization.k8s.io/v1/clusterroles/{}",
        cfg.agent_rbac
    );
    let role = match kube.get(&path) {
        Ok(Some(role)) if owned(&role, cfg) => role,
        Ok(_) => return String::new(),
        Err(e) => {
            log::warn("reading the agent's permissions failed", &[("err", &e)]);
            return String::new();
        }
    };
    let needs: Vec<&Need> = AGENT_NEEDS
        .iter()
        .filter(|n| feature_on(list, "artemis-sensor-cluster", n.feature))
        .collect();
    let ops = missing_rules(&role, &needs);
    if ops.is_empty() {
        return String::new();
    }
    match kube.patch(&path, JSON_PATCH, &Value::Array(ops)) {
        Ok(()) => {
            log::info(
                "granted the agent the reads this version needs",
                &[("role", &cfg.agent_rbac)],
            );
            String::new()
        }
        Err(e) if e.contains("403") => STALE_RBAC.to_string(),
        Err(e) => {
            log::warn("updating the agent's permissions failed", &[("err", &e)]);
            String::new()
        }
    }
}

fn drop_own_cluster_access(kube: &Kube, cfg: &Config) -> Result<(), String> {
    let role_path = format!(
        "/apis/rbac.authorization.k8s.io/v1/clusterroles/{}",
        cfg.own_rbac
    );
    let Some(role) = kube.get(&role_path)? else {
        return Ok(());
    };
    if !owned(&role, cfg) {
        return Ok(());
    }
    let binding_path = format!(
        "/apis/rbac.authorization.k8s.io/v1/clusterrolebindings/{}",
        cfg.own_rbac
    );
    if kube.get(&binding_path)?.is_some() {
        kube.patch(
            &binding_path,
            MERGE,
            &json!({"metadata": {"ownerReferences": [{
                "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "ClusterRole",
                "name": cfg.own_rbac, "uid": role["metadata"]["uid"],
            }]}}),
        )?;
    }
    log::info(
        "deleting the controller's cluster access",
        &[("name", &cfg.own_rbac)],
    );
    kube.delete(&role_path)
}

/// Deletes an object of this release; one carrying another release's (or no)
/// Helm annotations is left alone, except the release's own hooks.
fn delete_owned(kube: &Kube, cfg: &Config, o: &Object) -> Result<(), String> {
    let Some(path) = object_path(
        &o.kind,
        o.namespace.as_deref().unwrap_or(&cfg.namespace),
        &o.name,
    ) else {
        return Ok(());
    };
    let Some(value) = kube.get(&path)? else {
        return Ok(());
    };
    let hook = annotation(&value, "helm.sh/hook").is_some()
        && o.namespace.as_deref() == Some(cfg.namespace.as_str());
    if owned(&value, cfg) || hook {
        log::info("deleting", &[("kind", &o.kind), ("name", &o.name)]);
        kube.delete(&path)?;
    }
    Ok(())
}

/// The namespace is the release's alone when every workload in it belongs to
/// the release.
fn namespace_is_ours(kube: &Kube, cfg: &Config) -> Result<bool, String> {
    for kind in ["deployments", "daemonsets", "statefulsets"] {
        let items: Vec<Value> = kube.list_as(&format!(
            "/apis/apps/v1/namespaces/{}/{kind}",
            cfg.namespace
        ))?;
        if items.iter().any(|item| !owned(item, cfg)) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// PKCS#8 for ring, from either PKCS#8 or a SEC1 ("EC PRIVATE KEY") P-256 key.
pub(crate) fn signing_key(pem: &str) -> Result<EcdsaKeyPair, String> {
    let pkcs8 = match rustls_pemfile::private_key(&mut pem.as_bytes()).map_err(|e| e.to_string())? {
        Some(rustls_pki_types::PrivateKeyDer::Pkcs8(k)) => k.secret_pkcs8_der().to_vec(),
        Some(rustls_pki_types::PrivateKeyDer::Sec1(k)) => {
            const ALGORITHM: [u8; 21] = [
                0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
                0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07,
            ];
            der(
                0x30,
                &[
                    &[0x02, 0x01, 0x00][..],
                    &ALGORITHM,
                    &der(0x04, k.secret_sec1_der()),
                ]
                .concat(),
            )
        }
        _ => return Err("the key is neither PKCS#8 nor SEC1".into()),
    };
    EcdsaKeyPair::from_pkcs8(
        &ECDSA_P256_SHA256_ASN1_SIGNING,
        &pkcs8,
        &SystemRandom::new(),
    )
    .map_err(|e| format!("the key is not P-256: {e}"))
}

struct Answer {
    state: String,
    image: String,
    /// The image's signature (`artemis_release`); empty when it has none.
    image_signature: String,
    poll: u64,
    /// The cluster's namespace choice; None from an Artemis Insight that does
    /// not send one (nothing is changed then).
    namespaces: Option<crate::system::Policy>,
    /// The APM part, as sent (phase 17.0a); None from an older Artemis Insight.
    apm: Option<Value>,
    /// Each namespace's project (`crate::projects`); None when Artemis Insight sends
    /// none (an older one, or it could not read the namespaces' labels), and
    /// then the one published stays.
    projects: Option<crate::projects::Map>,
}

fn ask(
    cfg: &Config,
    certificate: &str,
    key: &EcdsaKeyPair,
    report: &Value,
) -> Result<Answer, String> {
    let payload = report.to_string();
    let signature = key
        .sign(&SystemRandom::new(), payload.as_bytes())
        .map_err(|e| e.to_string())?;
    let body = json!({"certificate": certificate, "payload": payload, "signature": crate::enroll::base64(signature.as_ref())});
    match public_agent().post(&cfg.url).send_json(body) {
        Ok(response) => {
            let answer: Value = response.into_json().map_err(|e| e.to_string())?;
            Ok(Answer {
                state: answer["state"].as_str().unwrap_or("run").to_string(),
                image: answer["image"].as_str().unwrap_or_default().to_string(),
                image_signature: answer["image_signature"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                poll: answer["poll_seconds"]
                    .as_u64()
                    .unwrap_or(DEFAULT_POLL)
                    .clamp(15, 600),
                namespaces: answer
                    .get("namespaces")
                    .and_then(|v| crate::system::Policy::parse(&v.to_string())),
                apm: answer.get("apm").filter(|v| v.is_object()).cloned(),
                projects: answer
                    .get("projects")
                    .filter(|v| v.is_object())
                    .and_then(|v| crate::projects::Map::parse(&v.to_string())),
            })
        }
        Err(ureq::Error::Status(code, _)) => Err(format!("{} answered {code}", cfg.url)),
        Err(e) => Err(format!("cannot reach {}: {e}", cfg.url)),
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// One check-in and what follows from it. Returns the seconds to the next.
fn tick(
    kube: &Kube,
    cfg: &Config,
    message: &mut String,
    removing: &mut bool,
) -> Result<u64, String> {
    let secret = kube
        .secret(&cfg.namespace, &cfg.secret)?
        .ok_or_else(|| format!("{}/{} does not exist", cfg.namespace, cfg.secret))?;
    let certificate = field(&secret, "collector.crt").ok_or("the Secret holds no collector.crt")?;
    let key =
        signing_key(&field(&secret, "collector.key").ok_or("the Secret holds no collector.key")?)?;
    let (objects, records) = release_objects(kube, cfg)?;
    let list = workloads(kube, &objects);
    let repo = repository(&cfg.own_image);
    let paused = list.iter().any(is_paused);
    let rolling = list.iter().filter(|w| w.object.name != cfg.own).any(|w| {
        let (desired, ready, updated) = progress(&w.object.kind, &w.value);
        updated < desired || ready < desired
    });
    // The controller moves itself last, so its image is the cluster's version:
    // reporting the DaemonSet's would tell Artemis Insight the update is done
    // and the controller would never be sent the image to move itself.
    let image = list
        .iter()
        .find(|w| w.object.name == cfg.own)
        .or_else(|| list.iter().find(|w| w.object.kind == "DaemonSet"))
        .and_then(|w| agent_image(&w.object.kind, &w.value, repo))
        .unwrap_or_else(|| cfg.own_image.clone());
    let state = if *removing {
        "removing"
    } else if paused {
        "paused"
    } else if rolling {
        "updating"
    } else {
        "run"
    };
    if state == "run" && message.is_empty() {
        *message = ensure_agent_rbac(kube, cfg, &list);
    }
    let own = list
        .iter()
        .find(|w| w.object.name == cfg.own && w.object.kind == "Deployment");
    let published = own.and_then(published_policy);
    let published_projects = own.and_then(|w| crate::projects::of_replicaset(&w.value));
    let apm_state = apm_configmap(kube, cfg);
    let mut report = json!({
        "cluster": cfg.cluster, "time": now(), "state": state, "image": image, "message": message.as_str(),
        "namespace_revision": published.as_ref().map(|p| p.revision).unwrap_or(0),
        "project_revision": published_projects.as_ref().map(|m| m.revision).unwrap_or(0),
        "workloads": list.iter().map(|w| {
            let (desired, ready, updated) = progress(&w.object.kind, &w.value);
            json!({"kind": w.object.kind, "name": w.object.name, "image": agent_image(&w.object.kind, &w.value, repo).unwrap_or_default(),
                "desired": desired, "ready": ready, "updated": updated})
        }).collect::<Vec<_>>(),
    });
    add_apm_report(&mut report, cfg, apm_state.as_ref());
    let answer = ask(cfg, &certificate, &key, &report)?;
    message.clear();
    if let Some(apm) = answer.apm.as_ref() {
        if let Err(e) = publish_apm(kube, cfg, apm_state.as_ref(), apm) {
            log::warn("publishing the APM choice failed", &[("err", &e)]);
        }
    }
    if let (Some(own), Some(policy)) = (own, answer.namespaces.as_ref()) {
        if let Err(e) = publish_policy(kube, own, published.as_ref(), policy) {
            log::warn("publishing the namespace choice failed", &[("err", &e)]);
        }
    }
    if let (Some(own), Some(map)) = (own, answer.projects.as_ref()) {
        if let Err(e) = publish_projects(kube, own, published_projects.as_ref(), map) {
            log::warn("publishing the namespaces' projects failed", &[("err", &e)]);
        }
    }
    match answer.state.as_str() {
        "removed" => {
            *removing = true;
            log::info("Artemis Insight removed this cluster; uninstalling", &[]);
            remove(kube, cfg, &objects, &records)?;
            Ok(ROLLING_POLL)
        }
        "paused" => {
            pause(kube, cfg, &list)?;
            Ok(answer.poll)
        }
        _ => {
            if paused {
                resume(kube, &list)?;
                return Ok(ROLLING_POLL);
            }
            if !answer.image.is_empty() && repository(&answer.image) == repo {
                let digest = answer
                    .image
                    .split_once('@')
                    .map_or("", |(_, digest)| digest);
                if let Err(e) = artemis_release::check(
                    "image",
                    version(&answer.image),
                    digest,
                    &answer.image_signature,
                ) {
                    *message = format!("not updating: {e}");
                    log::warn("not updating", &[("err", &e)]);
                    return Ok(answer.poll);
                }
                let (done, note) = update(kube, cfg, &list, &answer.image)?;
                *message = note;
                if !done {
                    return Ok(ROLLING_POLL);
                }
            }
            Ok(if rolling { ROLLING_POLL } else { answer.poll })
        }
    }
}

/// ConfigMap `artemis-apm`: the APM choice this controller stored and the
/// report the APM container wrote. None when APM is off in the chart.
struct ApmState {
    policy: Option<crate::apm::Policy>,
    report: Option<crate::apm::Report>,
}

fn apm_configmap(kube: &Kube, cfg: &Config) -> Option<ApmState> {
    if !cfg.apm {
        return None;
    }
    let cm = kube
        .get(&format!(
            "/api/v1/namespaces/{}/configmaps/{}",
            cfg.namespace,
            crate::apm::CONFIGMAP
        ))
        .ok()
        .flatten()?;
    let field = |k: &str| cm["data"][k].as_str().map(str::to_string);
    Some(ApmState {
        policy: field(crate::apm::POLICY_KEY).and_then(|t| serde_json::from_str(&t).ok()),
        report: field(crate::apm::REPORT_KEY).and_then(|t| serde_json::from_str(&t).ok()),
    })
}

const APM_OFF: &str = "APM is not turned on in this cluster's agent chart (apm.enabled)";

/// What the report says about APM: the APM container's last report, or why
/// there is none.
fn add_apm_report(report: &mut Value, cfg: &Config, state: Option<&ApmState>) {
    let Some(state) = state else {
        report["apm_webhook"] = json!(if cfg.apm {
            "the APM ConfigMap cannot be read"
        } else {
            APM_OFF
        });
        return;
    };
    match state.report.as_ref() {
        Some(r) => {
            report["apm_revision"] = json!(r.revision);
            report["apm_webhook"] = json!(r.webhook);
            report["apm"] = json!(r.workloads);
            report["apm_restart_done"] = json!(r.restart_done);
            if let Some(f) = &r.restart_failed {
                report["apm_restart_failed"] = json!(f);
            }
        }
        None => report["apm_webhook"] = json!("the APM webhook has not reported yet"),
    }
}

/// Stores the APM part of an answer for the APM container, when it changed.
fn publish_apm(
    kube: &Kube,
    cfg: &Config,
    state: Option<&ApmState>,
    answer: &Value,
) -> Result<(), String> {
    let Some(state) = state else {
        return Ok(());
    };
    let Some(wanted) = crate::apm::Policy::merge(state.policy.as_ref(), answer) else {
        return Ok(());
    };
    if state.policy.as_ref() == Some(&wanted) {
        return Ok(());
    }
    let text = serde_json::to_string(&wanted).map_err(|e| e.to_string())?;
    kube.patch(
        &format!(
            "/api/v1/namespaces/{}/configmaps/{}",
            cfg.namespace,
            crate::apm::CONFIGMAP
        ),
        MERGE,
        &json!({"data": {crate::apm::POLICY_KEY: text}}),
    )?;
    log::info(
        "published the APM choice",
        &[
            ("revision", &wanted.revision.to_string()),
            ("namespaces", &wanted.namespaces.join(",")),
        ],
    );
    Ok(())
}

/// The namespace choice on the controller's own Deployment.
fn published_policy(own: &Workload) -> Option<crate::system::Policy> {
    own.value["metadata"]["annotations"][crate::system::POLICY_ANNOTATION]
        .as_str()
        .and_then(crate::system::Policy::parse)
}

/// The merge patch that puts a choice on the controller's Deployment, or None
/// when it is already there (or is the default nobody chose).
fn policy_patch(
    published: Option<&crate::system::Policy>,
    wanted: &crate::system::Policy,
) -> Option<Value> {
    if published == Some(wanted) || (published.is_none() && wanted.revision == 0) {
        return None;
    }
    let text = serde_json::to_string(wanted).ok()?;
    Some(json!({"metadata": {"annotations": {crate::system::POLICY_ANNOTATION: text}}}))
}

/// Writes the cluster's namespace choice on the controller's own Deployment.
/// Only metadata changes, so nothing rolls out; Kubernetes copies the
/// annotation onto the Deployment's ReplicaSet, where the agents read it
/// (`crate::system::refresh`).
fn publish_policy(
    kube: &Kube,
    own: &Workload,
    published: Option<&crate::system::Policy>,
    wanted: &crate::system::Policy,
) -> Result<(), String> {
    let Some(patch) = policy_patch(published, wanted) else {
        return Ok(());
    };
    kube.patch(&own.path, MERGE, &patch)?;
    log::info(
        "published the namespace choice",
        &[
            ("mode", &wanted.mode),
            ("revision", &wanted.revision.to_string()),
        ],
    );
    Ok(())
}

/// The merge patch that puts the namespaces' projects on the controller's
/// Deployment, or None when they are already there (or there are none and
/// none were ever published).
fn projects_patch(
    published: Option<&crate::projects::Map>,
    wanted: &crate::projects::Map,
) -> Option<Value> {
    if published == Some(wanted) || (published.is_none() && wanted.namespaces.is_empty()) {
        return None;
    }
    let text = serde_json::to_string(wanted).ok()?;
    Some(json!({"metadata": {"annotations": {crate::projects::ANNOTATION: text}}}))
}

/// Writes the namespaces' projects on the controller's own Deployment, as
/// `publish_policy` does the namespace choice.
fn publish_projects(
    kube: &Kube,
    own: &Workload,
    published: Option<&crate::projects::Map>,
    wanted: &crate::projects::Map,
) -> Result<(), String> {
    let Some(patch) = projects_patch(published, wanted) else {
        return Ok(());
    };
    kube.patch(&own.path, MERGE, &patch)?;
    log::info(
        "published the namespaces' projects",
        &[
            ("namespaces", &wanted.namespaces.len().to_string()),
            ("revision", &wanted.revision.to_string()),
        ],
    );
    Ok(())
}

pub fn control() -> Result<(), String> {
    let cfg = Config::from_env()?;
    let kube = Kube::in_cluster()?;
    log::info(
        "controller started",
        &[("cluster", &cfg.cluster), ("release", &cfg.release)],
    );
    let mut message = String::new();
    let mut removing = false;
    loop {
        let wait = match tick(&kube, &cfg, &mut message, &mut removing) {
            Ok(seconds) => seconds,
            Err(e) => {
                log::warn("control check failed", &[("err", &e)]);
                message = e.chars().take(300).collect();
                DEFAULT_POLL
            }
        };
        std::thread::sleep(Duration::from_secs(wait));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_block_and_flow_metadata() {
        let manifest = "---\n# Source: a.yaml\napiVersion: apps/v1\nkind: DaemonSet\nmetadata:\n  name: artemis-sensor\n  labels:\n    name: not-this\nspec:\n  template:\n    metadata:\n      name: nor-this\n---\nkind: ClusterRole\nmetadata: {name: artemis-sensor-cluster-artemis, labels: {a: b}}\n---\nkind: ConfigMap\nmetadata:\n  namespace: other\n  name: cfg\n";
        let objects = manifest_objects(manifest);
        assert_eq!(objects.len(), 3);
        assert_eq!(
            objects[0],
            Object {
                kind: "DaemonSet".into(),
                name: "artemis-sensor".into(),
                namespace: None
            }
        );
        assert_eq!(objects[1].name, "artemis-sensor-cluster-artemis");
        assert_eq!(objects[2].namespace.as_deref(), Some("other"));
    }

    #[test]
    fn paths_and_plurals() {
        assert_eq!(
            object_path("PriorityClass", "artemis", "p").unwrap(),
            "/apis/scheduling.k8s.io/v1/priorityclasses/p"
        );
        assert_eq!(
            object_path("DaemonSet", "artemis", "d").unwrap(),
            "/apis/apps/v1/namespaces/artemis/daemonsets/d"
        );
        assert_eq!(
            object_path("NetworkPolicy", "artemis", "n").unwrap(),
            "/apis/networking.k8s.io/v1/namespaces/artemis/networkpolicies/n"
        );
        assert_eq!(
            object_path("Namespace", "", "artemis").unwrap(),
            "/api/v1/namespaces/artemis"
        );
        assert!(object_path("CustomResourceDefinition", "", "x").is_none());
    }

    #[test]
    fn image_patch_moves_only_the_agent_repository() {
        let ds = json!({"spec": {"template": {"spec": {
            "initContainers": [{"image": "registry.example.com/artemis/artemis-sensor:v0.1.0-shadow.104@sha256:aa"}],
            "containers": [{"image": "busybox:1"}, {"image": "registry.example.com/artemis/artemis-sensor:v0.1.0-shadow.104"}]}}}});
        let ops = image_patch(
            "DaemonSet",
            &ds,
            "registry.example.com/artemis/artemis-sensor",
            "registry.example.com/artemis/artemis-sensor:v0.1.0-shadow.105@sha256:bb",
        );
        let paths: Vec<&str> = ops.iter().map(|o| o["path"].as_str().unwrap()).collect();
        assert_eq!(
            paths,
            [
                "/spec/template/spec/initContainers/0/image",
                "/spec/template/spec/containers/1/image"
            ]
        );
        let cron = json!({"spec": {"jobTemplate": {"spec": {"template": {"spec": {"containers": [{"image": "registry.example.com/artemis/artemis-sensor:v1"}]}}}}}});
        assert_eq!(
            image_patch(
                "CronJob",
                &cron,
                "registry.example.com/artemis/artemis-sensor",
                "registry.example.com/artemis/artemis-sensor:v2"
            )[0]["path"],
            "/spec/jobTemplate/spec/template/spec/containers/0/image"
        );
    }

    #[test]
    fn rbac_needs_are_read_only_and_added_once() {
        assert!(AGENT_NEEDS.iter().all(grantable));
        let secret = Need {
            group: "",
            resources: &["secrets"],
            verbs: &["list"],
            feature: "X",
        };
        let write = Need {
            group: "apps",
            resources: &["deployments"],
            verbs: &["patch"],
            feature: "X",
        };
        let wild = Need {
            group: "*",
            resources: &["pods"],
            verbs: &["list"],
            feature: "X",
        };
        assert!(!grantable(&secret) && !grantable(&write) && !grantable(&wild));
        let needs: Vec<&Need> = AGENT_NEEDS.iter().collect();
        let old = json!({"rules": [{"apiGroups": [""], "resources": ["pods"], "verbs": ["list"]}]});
        let ops = missing_rules(&old, &needs);
        assert_eq!(ops.len(), 2);
        let mut rules = old["rules"].as_array().unwrap().clone();
        rules.extend(ops.iter().map(|o| o["value"].clone()));
        assert!(missing_rules(&json!({"rules": rules}), &needs).is_empty());
        // A rule limited to named objects does not count as the list.
        let named = json!({"rules": [{"apiGroups": ["networking.k8s.io"], "resources": ["networkpolicies"], "verbs": ["list"], "resourceNames": ["a"]}]});
        assert_eq!(missing_rules(&named, &needs[1..]).len(), 1);
        assert!(missing_rules(&old, &[&secret]).is_empty());
        assert_eq!(missing_rules(&json!({}), &needs)[0]["path"], "/rules");
    }

    #[test]
    fn the_namespace_choice_is_written_only_when_it_changed() {
        use crate::system::Policy;
        let p = |mode: &str, rev: i64| Policy {
            mode: mode.into(),
            namespaces: vec!["shop".into()],
            revision: rev,
        };
        assert!(policy_patch(
            None,
            &Policy {
                mode: "all".into(),
                namespaces: vec![],
                revision: 0
            }
        )
        .is_none());
        assert!(policy_patch(Some(&p("include", 2)), &p("include", 2)).is_none());
        let patch = policy_patch(Some(&p("include", 2)), &p("exclude", 3)).unwrap();
        let text = patch["metadata"]["annotations"][crate::system::POLICY_ANNOTATION]
            .as_str()
            .unwrap();
        assert_eq!(Policy::parse(text), Some(p("exclude", 3)));
        assert!(policy_patch(None, &p("include", 1)).is_some());
    }

    #[test]
    fn the_namespaces_projects_are_written_only_when_they_change() {
        use crate::projects::Map;
        let m = |pairs: &[(&str, &str)], revision| Map {
            namespaces: pairs
                .iter()
                .map(|(n, p)| (n.to_string(), p.to_string()))
                .collect(),
            revision,
        };
        // Nothing chosen and nothing published: the Deployment is left alone.
        assert!(projects_patch(None, &m(&[], 0)).is_none());
        let a = m(&[("ns-1", "project-a"), ("ns-4", "project-b")], 11);
        assert!(projects_patch(Some(&a), &a).is_none());
        let patch = projects_patch(None, &a).unwrap();
        let text = patch["metadata"]["annotations"][crate::projects::ANNOTATION]
            .as_str()
            .unwrap();
        assert_eq!(Map::parse(text), Some(a.clone()));
        // Taking every namespace out again is written too.
        assert!(projects_patch(Some(&a), &m(&[], 0)).is_some());
    }

    #[test]
    fn repository_and_version() {
        assert_eq!(
            repository("registry.example.com:443/artemis/artemis-sensor:v1@sha256:aa"),
            "registry.example.com:443/artemis/artemis-sensor"
        );
        assert_eq!(
            repository("registry.example.com:443/artemis/artemis-sensor"),
            "registry.example.com:443/artemis/artemis-sensor"
        );
        assert_eq!(
            version("hub/artemis-sensor:v0.1.0-shadow.5@sha256:aa"),
            "v0.1.0-shadow.5"
        );
    }

    #[test]
    fn signs_with_a_sec1_key() {
        // A throwaway key from `openssl ecparam -name prime256v1 -genkey -noout`,
        // the form a hand-issued certificate's key comes in.
        let sec1 = "-----BEGIN EC PRIVATE KEY-----\nMHcCAQEEIE5cUMvbbMDDv5TP7WqBvKz0YMm6mSa6np49ECW8AX/4oAoGCCqGSM49\nAwEHoUQDQgAEIxPdVaCnGp2LEifOG4pPxq8Lu95Yblcd3oza3SPtiWdbiRx2hG5U\nT+dBetTskbTO+M5uTsPleDN4ow64qGGu0Q==\n-----END EC PRIVATE KEY-----\n";
        let key = signing_key(sec1).expect("a SEC1 key");
        let signature = key.sign(&SystemRandom::new(), b"payload").unwrap();
        let public = ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_ASN1,
            ring::signature::KeyPair::public_key(&key).as_ref(),
        );
        assert!(public.verify(b"payload", signature.as_ref()).is_ok());
    }
}
