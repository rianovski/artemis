//! `artemis-sensor hub-control`: the hub's settings from Artemis Insight
//! (Manage Observability › Hub). The hub cannot be reached from there, so this
//! small Deployment beside the hub asks every minute, with its own key, for the
//! settings, and writes them where the hub reads them. It reports the revision
//! it applied and the hub's volumes on its next ask.
//!
//! Nothing it does restarts a store:
//!   - disk guards and trace/profile retention: one `<store>.env` key per store
//!     in ConfigMap `artemis-hub-settings`, which the guards read on every pass;
//!   - log retention: `overrides.yaml` in ConfigMap `artemis-loki-runtime`, the
//!     per-tenant overrides Loki reloads every 10 seconds;
//!   - volume sizes: a claim's requested size is raised and Longhorn grows the
//!     volume online. Never lowered;
//!   - the mobile and web apps the intake accepts (Artemis Insight' projects
//!     with their key hashes and sites): `apps.json` in ConfigMap
//!     `ARTEMIS_MOBILE_APPS_CONFIGMAP`, which the intake re-reads every 30
//!     seconds. Unset, apps are left alone and none is reported.
//!   - disk alerts: vmalert's rules for how full each volume gets before the
//!     hub warns and then raises a critical alert, `artemis-hub-disk.yml` in
//!     ConfigMap `ARTEMIS_HUB_DISK_ALERTS_CONFIGMAP`, which vmalert re-reads
//!     (`-configCheckInterval`). Written on every answer, the defaults while
//!     nobody has changed anything. Unset, left alone;
//!   - the managed Gatus's checks added from Uptime Checks (phase 17.1b):
//!     `user.yaml` in ConfigMap `ARTEMIS_SYNTHETICS_CONFIGMAP`
//!     (`<namespace>/<name>`), which Gatus reloads itself; rendered here
//!     from checked fields, never taken as YAML. Unset, left alone.
//!
//! One setting does restart a store: the metric store's retention
//! (`-retentionPeriod` of StatefulSet `ARTEMIS_METRIC_STATEFULSET`), changed
//! only when an administrator sets it; Kubernetes then restarts its replicas
//! one at a time. Unset, left alone and not reported.
//!
//! With `ARTEMIS_STORE_ADMIN` (`store=admin-url` pairs) and
//! `ARTEMIS_STORE_ADMIN_TOKEN`, the metric, trace and profile retention and
//! the vmstorage/tempo/pyroscope guards go to Artemis' runtime `/settings`
//! (retention and disk guard, no restart), which replaced those stores.
//!
//! Revision 0 means nobody changed anything, and the chart's values stand. The
//! settings are applied on every pass (server-side apply of the same content
//! changes nothing), so a ConfigMap reset by a chart upgrade comes back within
//! a minute.

use crate::enroll::{env, public_agent};
use crate::kube::Kube;
use crate::log;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;

const REVISION: &str = "artemis.example.com/hub-settings-revision";
const APPLY: &str = "application/apply-patch+yaml";
const MERGE: &str = "application/merge-patch+json";
const DEFAULT_POLL: u64 = 60;
const GIB: f64 = (1u64 << 30) as f64;
/// Loki's tenant when auth is off, which is how the hub runs it.
const LOKI_TENANT: &str = "fake";
const LOKI_RUNTIME: &str = "artemis-loki-runtime";
const LONGHORN_NS: &str = "longhorn-system";
const LONGHORN: &str = "/apis/longhorn.io/v1beta2/namespaces/longhorn-system";
/// The largest size a volume can be set to, as core-api checks it.
const VOLUME_MAX_GIB: i64 = 2048;

/// The kind of data whose retention each guard enforces.
const RETENTION_OF_GUARD: [(&str, &str); 2] = [("tempo", "traces"), ("pyroscope", "profiles")];

fn retention_hours(answer: &Value, kind: &str) -> Result<Option<i64>, String> {
    match &answer["retention_hours"][kind] {
        Value::Null => Ok(None),
        value => {
            let hours = value
                .as_i64()
                .ok_or_else(|| format!("{kind} retention is not a whole number"))?;
            if !(24..=720).contains(&hours) {
                return Err(format!("{kind} retention {hours}h is out of range"));
            }
            Ok(Some(hours))
        }
    }
}

/// The guard's limits, as core-api checks them (artemis.ValidateHubSettings).
/// They are checked again here so a wrong answer never reaches a guard.
pub fn guard_files(answer: &Value) -> Result<BTreeMap<String, String>, String> {
    let guards = answer["guards"]
        .as_object()
        .ok_or("the answer holds no guard settings")?;
    let mut files = BTreeMap::new();
    for (store, g) in guards {
        if store.is_empty() || !store.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(format!("unexpected store name {store:?}"));
        }
        let number = |name: &str| {
            g[name]
                .as_i64()
                .ok_or_else(|| format!("{store}: {name} is not a whole number"))
        };
        let enabled = g["enabled"]
            .as_bool()
            .ok_or_else(|| format!("{store}: enabled is not true or false"))?;
        let (high, low, age) = (
            number("high_percent")?,
            number("low_percent")?,
            number("min_age_minutes")?,
        );
        if !(50..=95).contains(&high) || low < 10 || low > high - 5 || !(60..=10080).contains(&age)
        {
            return Err(format!(
                "{store}: limits out of range (high {high}, low {low}, minimum age {age})"
            ));
        }
        let mut file = format!(
            "GUARD_ENABLED={}\nGUARD_HIGH={high}\nGUARD_LOW={low}\nGUARD_MIN_AGE_MINUTES={age}\n",
            u8::from(enabled)
        );
        if let Some((_, kind)) = RETENTION_OF_GUARD.iter().find(|(s, _)| s == store) {
            if let Some(hours) = retention_hours(answer, kind)? {
                if hours * 60 < age {
                    return Err(format!("{kind} retention is shorter than the guard keeps"));
                }
                file.push_str(&format!("GUARD_RETENTION_HOURS={hours}\n"));
            }
        }
        files.insert(format!("{store}.env"), file);
    }
    Ok(files)
}

/// Loki's per-tenant overrides, or None when the answer sets no log retention.
pub fn loki_overrides(answer: &Value) -> Result<Option<String>, String> {
    Ok(retention_hours(answer, "logs")?
        .map(|hours| format!("overrides:\n  {LOKI_TENANT}:\n    retention_period: {hours}h\n")))
}

fn revision_of(configmap: &Value) -> Option<i64> {
    configmap["metadata"]["annotations"][REVISION]
        .as_str()?
        .parse()
        .ok()
}

/// The whole ConfigMap, by server-side apply: created when missing, its keys
/// replaced when not.
fn apply(
    kube: &Kube,
    namespace: &str,
    name: &str,
    revision: i64,
    files: &BTreeMap<String, String>,
) -> Result<(), String> {
    let body = json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": name,
            "namespace": namespace,
            "labels": {"app.kubernetes.io/managed-by": "artemis-hub-control"},
            "annotations": {REVISION: revision.to_string()},
        },
        "data": files,
    });
    kube.patch(
        &format!("/api/v1/namespaces/{namespace}/configmaps/{name}?fieldManager=artemis-hub-control&force=true"),
        APPLY,
        &body,
    )
}

const MAX_APPS: usize = 1000;

fn checked<'a>(value: &'a Value, what: &str, pattern: &regex::Regex) -> Result<&'a str, String> {
    let text = value.as_str().unwrap_or("");
    if pattern.is_match(text) {
        Ok(text)
    } else {
        Err(format!("mobile app {what} {text:?} refused"))
    }
}

/// The intake's app list from an answer: `None` when the answer carries none
/// (an older core-api), else the revision and the file. Everything is checked
/// again here, since it ends up in what the intake trusts.
pub fn mobile_apps_file(answer: &Value) -> Result<Option<(String, String)>, String> {
    let Some(list) = answer.get("mobile_apps").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let list = list.as_array().ok_or("mobile_apps is not a list")?;
    if list.len() > MAX_APPS {
        return Err("too many mobile apps".into());
    }
    static NAME: std::sync::OnceLock<[regex::Regex; 5]> = std::sync::OnceLock::new();
    let [name, env, origin, hash, revision] = NAME.get_or_init(|| {
        [
            regex::Regex::new(r"^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$").unwrap(),
            regex::Regex::new(r"^[A-Za-z0-9._-]{0,64}$").unwrap(),
            regex::Regex::new(r"^https?://[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?(:[0-9]{1,5})?$")
                .unwrap(),
            regex::Regex::new(r"^[0-9a-f]{64}$").unwrap(),
            regex::Regex::new(r"^[0-9a-f]{1,64}$").unwrap(),
        ]
    });
    let rev = checked(&answer["mobile_apps_revision"], "revision", revision)?.to_string();
    let mut apps = Vec::with_capacity(list.len());
    for app in list {
        // An app reports under its own pair (cluster "mobile" or "web") or
        // joins a cluster project, so its RUM sits next to that cluster's
        // services; core-api decides which, the label only has to be one.
        let cluster = checked(&app["cluster"], "cluster", name)?;
        let origins = app["origins"].as_array().cloned().unwrap_or_default();
        let keys = app["key_sha256"].as_array().cloned().unwrap_or_default();
        if origins.len() > 20 || keys.is_empty() || keys.len() > 20 {
            return Err("mobile app sites or keys refused".into());
        }
        apps.push(json!({
            "name": checked(&app["name"], "name", name)?,
            "cluster": cluster,
            "project": checked(&app["project"], "project", name)?,
            "env": checked(&app["env"], "env", env)?,
            "origins": origins.iter().map(|o| checked(o, "site", origin)).collect::<Result<Vec<_>, _>>()?,
            "key_sha256": keys.iter().map(|k| checked(k, "key hash", hash)).collect::<Result<Vec<_>, _>>()?,
        }));
        let entry = apps.last_mut().expect("just pushed");
        if app["hash_user_ids"].as_bool() == Some(true) {
            entry["hash_user_ids"] = json!(true);
        }
        if !app["config"].is_null() {
            entry["config"] = app_config(&app["config"])?;
        }
    }
    let file = serde_json::to_string(&json!({"revision": rev, "apps": apps}))
        .map_err(|e| e.to_string())?;
    Ok(Some((rev, file)))
}

/// An app's remote config (the SDK reads it from the intake's /v1/config),
/// rebuilt from the fields Artemis Insight sets and checked again: anything
/// else refuses the whole list.
fn app_config(config: &Value) -> Result<Value, String> {
    static PATTERNS: std::sync::OnceLock<[regex::Regex; 2]> = std::sync::OnceLock::new();
    let [host, endpoint] = PATTERNS.get_or_init(|| {
        [
            regex::Regex::new(r"^(\*\.)?[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?$").unwrap(),
            regex::Regex::new(
                r"^https://[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?(:[0-9]{1,5})?(/[A-Za-z0-9._~/-]{0,200})?$",
            )
            .unwrap(),
        ]
    });
    let fields = config
        .as_object()
        .ok_or("mobile app config is not an object")?;
    let mut out = serde_json::Map::new();
    for (key, value) in fields {
        let ok = match key.as_str() {
            "disabled" | "mask_all_text" => value.is_boolean(),
            "session_sample_rate" | "replay_sample_rate" => {
                value.as_f64().is_some_and(|r| (0.0..=1.0).contains(&r))
            }
            "batch_interval_seconds" => value.as_u64().is_some_and(|s| (5..=300).contains(&s)),
            "first_party_hosts" | "endpoints" => {
                let (pattern, max) = if key == "endpoints" {
                    (endpoint, 4)
                } else {
                    (host, 20)
                };
                value.as_array().is_some_and(|list| {
                    list.len() <= max
                        && list
                            .iter()
                            .all(|v| v.as_str().is_some_and(|t| pattern.is_match(t)))
                })
            }
            _ => false,
        };
        if !ok {
            return Err(format!("mobile app config field {key:?} refused"));
        }
        out.insert(key.clone(), value.clone());
    }
    Ok(Value::Object(out))
}

const SYNTHETICS_REVISION: &str = "artemis.example.com/synthetics-revision";
const MAX_CHECKS: usize = 300;

/// The managed Gatus's check file from an answer: `None` when the answer
/// carries none (an older core-api), else the revision and `user.yaml`
/// (JSON, which is YAML). Every field is checked again, since it ends up in
/// what Gatus probes; anything off refuses the whole list.
pub fn synthetics_file(answer: &Value, proxy: &str) -> Result<Option<(String, String)>, String> {
    let Some(list) = answer.get("synthetic_checks").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let list = list.as_array().ok_or("synthetic_checks is not a list")?;
    if list.len() > MAX_CHECKS {
        return Err("too many checks".into());
    }
    static PATTERNS: std::sync::OnceLock<[regex::Regex; 4]> = std::sync::OnceLock::new();
    let [name, workspace, url, revision] = PATTERNS.get_or_init(|| {
        [
            regex::Regex::new(r"^[A-Za-z0-9][A-Za-z0-9 ._()-]{0,62}$").unwrap(),
            regex::Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:@ -]{0,62}$").unwrap(),
            regex::Regex::new(
                r"^https?://([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}(:(80|443|8080|8443))?(/[A-Za-z0-9._~/%+:@!$&'()*,;=-]*)?(\?[A-Za-z0-9._~/%+:@!$&'()*,;=-]*)?$",
            )
            .unwrap(),
            regex::Regex::new(r"^[0-9a-f]{1,64}$").unwrap(),
        ]
    });
    let field = |check: &Value, key: &str, pattern: &regex::Regex| -> Result<String, String> {
        let text = check[key].as_str().unwrap_or("");
        if pattern.is_match(text) && text.len() <= 300 {
            Ok(text.to_string())
        } else {
            Err(format!("check {key} {text:?} refused"))
        }
    };
    let number =
        |check: &Value, key: &str, range: std::ops::RangeInclusive<u64>| -> Result<u64, String> {
            check[key]
                .as_u64()
                .filter(|n| range.contains(n))
                .ok_or_else(|| format!("check {key} refused"))
        };
    let rev = answer["synthetic_checks_revision"].as_str().unwrap_or("");
    if !revision.is_match(rev) {
        return Err(format!("checks revision {rev:?} refused"));
    }
    let mut endpoints = Vec::with_capacity(list.len());
    for check in list {
        let check_name = field(check, "name", name)?;
        let cluster = field(check, "cluster", workspace)?;
        let project = check["project"].as_str().unwrap_or("");
        if !project.is_empty() && !workspace.is_match(project) {
            return Err(format!("check project {project:?} refused"));
        }
        let target = field(check, "url", url)?;
        let interval = number(check, "interval_seconds", 30..=3600)?;
        let response = number(check, "max_response_ms", 100..=60000)?;
        let status = number(check, "status_below", 0..=500)?;
        if ![0, 300, 400, 500].contains(&status) {
            return Err("check status_below refused".into());
        }
        let cert = number(check, "cert_min_days", 0..=90)?;
        let mut conditions = Vec::new();
        if status > 0 {
            conditions.push(format!("[STATUS] < {status}"));
        }
        conditions.push(format!("[RESPONSE_TIME] < {response}"));
        if cert > 0 && target.starts_with("https://") {
            conditions.push(format!("[CERTIFICATE_EXPIRATION] > {}h", cert * 24));
        }
        let group = if project.is_empty() {
            cluster.clone()
        } else {
            format!("{cluster}/{project}")
        };
        let mut endpoint = json!({
            "name": format!("{check_name} | {target}"),
            "group": group,
            "url": target,
            "interval": format!("{interval}s"),
            "conditions": conditions,
        });
        if check["via_proxy"].as_bool() == Some(true) && !proxy.is_empty() {
            endpoint["client"] = json!({"proxy-url": proxy});
        }
        endpoints.push(endpoint);
    }
    let file = serde_json::to_string_pretty(&json!({"endpoints": endpoints}))
        .map_err(|e| e.to_string())?;
    Ok(Some((rev.to_string(), file + "\n")))
}

/// Writes the check file with its revision as an annotation.
fn apply_synthetics(
    kube: &Kube,
    namespace: &str,
    name: &str,
    revision: &str,
    file: String,
) -> Result<(), String> {
    let body = json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": name,
            "namespace": namespace,
            "labels": {"app.kubernetes.io/managed-by": "artemis-hub-control"},
            "annotations": {SYNTHETICS_REVISION: revision},
        },
        "data": {"user.yaml": file},
    });
    kube.patch(
        &format!("/api/v1/namespaces/{namespace}/configmaps/{name}?fieldManager=artemis-hub-control&force=true"),
        APPLY,
        &body,
    )
}

/// The revision of the app list a ConfigMap holds ("" when none).
fn apps_revision_of(configmap: &Value) -> String {
    configmap["data"]["apps.json"]
        .as_str()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .and_then(|file| file["revision"].as_str().map(str::to_string))
        .unwrap_or_default()
}

/// A Kubernetes quantity ("100Gi", "107374182400", "10G") in bytes.
pub fn quantity_bytes(text: &str) -> Option<f64> {
    let text = text.trim();
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: f64 = number.parse().ok()?;
    let scale = match unit {
        "" => 1.0,
        "Ki" => 1024f64,
        "Mi" => 1024f64.powi(2),
        "Gi" => 1024f64.powi(3),
        "Ti" => 1024f64.powi(4),
        "Pi" => 1024f64.powi(5),
        "k" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        "P" => 1e15,
        _ => return None,
    };
    Some(number * scale)
}

fn gib_of(value: &Value) -> i64 {
    value
        .as_str()
        .and_then(quantity_bytes)
        .map(|b| (b / GIB).round() as i64)
        .unwrap_or(0)
}

/// The workload a hub volume belongs to, from its claim's name
/// (`data-artemis-loki-write-0` → `loki-write`, `unified-tempo-data` → `tempo`).
pub fn store_of(claim: &str) -> String {
    for store in [
        "artemis-metrics-ingester",
        "artemis-metrics-distributor",
        "artemis-metrics",
        "artemis-traces",
        "artemis-logs",
        "artemis-profiles",
        "artemis-buffer",
        "loki-write",
        "loki-backend",
        "vmstorage",
        "alloy-apm",
        "prometheus-lt",
        "prometheus",
        "tempo",
        "pyroscope",
        "vulns",
    ] {
        if claim.contains(store) {
            return store.to_string();
        }
    }
    String::new()
}

/// Longhorn's room on one disk for more scheduled storage, in bytes: what its
/// scheduler checks before it grows a replica there.
pub fn disk_room(
    disk: &Value,
    reserved: f64,
    over_provisioning: f64,
    minimal_available: f64,
) -> f64 {
    let maximum = disk["storageMaximum"].as_f64().unwrap_or(0.0);
    let available = disk["storageAvailable"].as_f64().unwrap_or(0.0);
    let scheduled = disk["storageScheduled"].as_f64().unwrap_or(0.0);
    if maximum <= 0.0 || available <= maximum * minimal_available / 100.0 {
        return 0.0;
    }
    ((maximum - reserved) * over_provisioning / 100.0 - scheduled).max(0.0)
}

struct Longhorn {
    nodes: BTreeMap<String, Value>,
    over_provisioning: f64,
    minimal_available: f64,
}

impl Longhorn {
    fn read(kube: &Kube) -> Result<Self, String> {
        let setting = |name: &str, default: f64| -> Result<f64, String> {
            Ok(kube
                .get(&format!("{LONGHORN}/settings/{name}"))?
                .and_then(|s| s["value"].as_str().and_then(|v| v.parse().ok()))
                .unwrap_or(default))
        };
        let nodes = kube
            .list_as::<Value>(&format!("{LONGHORN}/nodes"))?
            .into_iter()
            .filter_map(|n| Some((n["metadata"]["name"].as_str()?.to_string(), n)))
            .collect();
        Ok(Longhorn {
            nodes,
            over_provisioning: setting("storage-over-provisioning-percentage", 100.0)?,
            minimal_available: setting("storage-minimal-available-percentage", 25.0)?,
        })
    }

    /// How much a volume can grow: the least room on the disks its replicas
    /// sit on, and its replica count.
    fn growth(&self, kube: &Kube, volume: &str) -> Result<(i64, i64), String> {
        let replicas = kube
            .get(&format!("{LONGHORN}/volumes/{volume}"))?
            .and_then(|v| v["spec"]["numberOfReplicas"].as_i64())
            .unwrap_or(0);
        let placed: Vec<Value> = kube.list_as(&format!(
            "{LONGHORN}/replicas?labelSelector=longhornvolume%3D{volume}"
        ))?;
        let mut room = f64::INFINITY;
        for replica in &placed {
            let node = replica["spec"]["nodeID"].as_str().unwrap_or("");
            let disk_id = replica["spec"]["diskID"].as_str().unwrap_or("");
            let Some(node) = self.nodes.get(node) else {
                return Ok((-1, replicas));
            };
            let Some((name, disk)) = node["status"]["diskStatus"].as_object().and_then(|disks| {
                disks
                    .iter()
                    .find(|(_, d)| d["diskUUID"].as_str() == Some(disk_id))
            }) else {
                return Ok((-1, replicas));
            };
            let reserved = node["spec"]["disks"][name]["storageReserved"]
                .as_f64()
                .unwrap_or(0.0);
            room = room.min(disk_room(
                disk,
                reserved,
                self.over_provisioning,
                self.minimal_available,
            ));
        }
        if placed.is_empty() || !room.is_finite() {
            return Ok((-1, replicas));
        }
        Ok(((room / GIB).floor() as i64, replicas))
    }
}

/// The volume claims of each namespace as core-api's HubClaim, with the
/// namespace that holds it. Longhorn's room is best effort: unknown (-1) when
/// it cannot be read.
fn volumes(kube: &Kube, namespaces: &[String]) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for namespace in namespaces {
        out.extend(namespace_volumes(kube, namespace)?);
    }
    Ok(out)
}

fn namespace_volumes(kube: &Kube, namespace: &str) -> Result<Vec<Value>, String> {
    let claims: Vec<Value> = kube.list_as(&format!(
        "/api/v1/namespaces/{namespace}/persistentvolumeclaims"
    ))?;
    let longhorn = Longhorn::read(kube)
        .map_err(|e| log::warn("reading Longhorn's capacity failed", &[("err", &e)]))
        .ok();
    let mut expandable_by_class: BTreeMap<String, (bool, bool)> = BTreeMap::new();
    let mut out = Vec::new();
    for claim in claims {
        let name = claim["metadata"]["name"].as_str().unwrap_or("").to_string();
        if name.is_empty() || claim["status"]["phase"].as_str() != Some("Bound") {
            continue;
        }
        let class = claim["spec"]["storageClassName"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let (expandable, longhorn_class) = match expandable_by_class.get(&class) {
            Some(known) => *known,
            None => {
                let sc = kube
                    .get(&format!("/apis/storage.k8s.io/v1/storageclasses/{class}"))
                    .unwrap_or(None);
                let known = sc.map_or((false, false), |sc| {
                    (
                        sc["allowVolumeExpansion"].as_bool().unwrap_or(false),
                        sc["provisioner"].as_str() == Some("driver.longhorn.io"),
                    )
                });
                expandable_by_class.insert(class.clone(), known);
                known
            }
        };
        let resizing = claim["status"]["conditions"]
            .as_array()
            .is_some_and(|conditions| {
                conditions.iter().any(|c| {
                    matches!(
                        c["type"].as_str(),
                        Some("Resizing" | "FileSystemResizePending")
                    ) && c["status"].as_str() == Some("True")
                })
            });
        let (mut growth, mut replicas) = (-1, 0);
        if let (true, Some(longhorn), Some(volume)) = (
            longhorn_class,
            &longhorn,
            claim["spec"]["volumeName"].as_str(),
        ) {
            match longhorn.growth(kube, volume) {
                Ok(found) => (growth, replicas) = found,
                Err(e) => log::warn(
                    "reading a volume's replicas failed",
                    &[("volume", &name), ("err", &e)],
                ),
            }
        }
        out.push(json!({
            "name": name,
            "namespace": namespace,
            "store": store_of(&name),
            "capacity_gib": gib_of(&claim["status"]["capacity"]["storage"]),
            "requested_gib": gib_of(&claim["spec"]["resources"]["requests"]["storage"]),
            "max_growth_gib": growth,
            "replicas": replicas,
            "resizing": resizing,
            "expandable": expandable,
        }));
    }
    Ok(out)
}

/// The claims to grow, checked again: only known claims, only larger, within
/// the cap. Returns (namespace, claim, GiB).
pub fn growth_plan(
    answer: &Value,
    reported: &[Value],
) -> Result<Vec<(String, String, i64)>, String> {
    let Some(sizes) = answer["volume_gib"].as_object() else {
        return Ok(Vec::new());
    };
    let mut plan = Vec::new();
    for (name, gib) in sizes {
        let gib = gib
            .as_i64()
            .ok_or_else(|| format!("{name}: size is not a whole number"))?;
        let Some(claim) = reported
            .iter()
            .find(|c| c["name"].as_str() == Some(name.as_str()))
        else {
            return Err(format!("no volume claim {name:?} here"));
        };
        if !(1..=VOLUME_MAX_GIB).contains(&gib) || !claim["expandable"].as_bool().unwrap_or(false) {
            return Err(format!("{name}: {gib} GiB cannot be applied"));
        }
        if gib > claim["requested_gib"].as_i64().unwrap_or(i64::MAX) {
            let namespace = claim["namespace"].as_str().unwrap_or("").to_string();
            plan.push((namespace, name.clone(), gib));
        }
    }
    Ok(plan)
}

const JSON_PATCH: &str = "application/json-patch+json";
/// vmalert's group for the disk alerts; Artemis Insight reads its ALERTS.
const DISK_ALERTS_GROUP: &str = "artemis-hub-disk";
const DISK_ALERTS_FILE: &str = "artemis-hub-disk.yml";
/// The chart's thresholds, for a volume nobody set.
const DEFAULT_WARNING: i64 = 80;
const DEFAULT_CRITICAL: i64 = 90;

/// A Kubernetes object name; it goes into a PromQL label matcher.
fn claim_name_ok(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 253
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-' || *c == b'.')
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
}

/// vmalert's rules for the hub's volumes in `namespaces`: warning past each
/// volume's warning percent for 15 minutes, critical past its critical percent
/// for 5. Volumes with no setting of their own alert at 80% and 90%. Limits are
/// checked again as core-api checks them (artemis.ValidateHubSettings).
pub fn disk_alert_rules(answer: &Value, namespaces: &[String]) -> Result<String, String> {
    if namespaces.is_empty() {
        return Err("no namespace".to_string());
    }
    for namespace in namespaces {
        if !claim_name_ok(namespace) || namespace.contains('.') {
            return Err(format!("unexpected namespace {namespace:?}"));
        }
    }
    let mut custom = Vec::new();
    if let Some(alerts) = answer["volume_alerts"].as_object() {
        for (name, alert) in alerts {
            if !claim_name_ok(name) {
                return Err(format!("unexpected volume name {name:?}"));
            }
            let number = |field: &str| {
                alert[field]
                    .as_i64()
                    .ok_or_else(|| format!("{name}: {field} is not a whole number"))
            };
            let (warning, critical) = (number("warning_percent")?, number("critical_percent")?);
            if !(50..=98).contains(&warning) || critical <= warning || critical > 99 {
                return Err(format!(
                    "{name}: alert limits out of range (warning {warning}, critical {critical})"
                ));
            }
            custom.push((name.clone(), warning, critical));
        }
    }
    custom.sort();
    let base = match namespaces {
        [one] => format!("namespace=\"{one}\""),
        many => format!("namespace=~\"{}\"", many.join("|")),
    };
    let others = if custom.is_empty() {
        base.clone()
    } else {
        // Dots are the only regex character a claim name can hold.
        let names: Vec<String> = custom
            .iter()
            .map(|(n, ..)| n.replace('.', "\\\\."))
            .collect();
        format!("{base},persistentvolumeclaim!~\"{}\"", names.join("|"))
    };
    let mut targets = vec![(others, DEFAULT_WARNING, DEFAULT_CRITICAL)];
    for (name, warning, critical) in &custom {
        targets.push((
            format!("{base},persistentvolumeclaim=\"{name}\""),
            *warning,
            *critical,
        ));
    }
    let mut out = format!(
        "# Written by artemis-hub-control from Manage Observability › Hub; edits are overwritten.\n\
         groups:\n- name: {DISK_ALERTS_GROUP}\n  interval: 1m\n  rules:\n"
    );
    for (matcher, warning, critical) in targets {
        let ratio = format!(
            "max by (persistentvolumeclaim) (kubelet_volume_stats_used_bytes{{{matcher}}} / kubelet_volume_stats_capacity_bytes{{{matcher}}})"
        );
        for (alert, percent, wait, severity) in [
            ("ArtemisHubVolumeFilling", warning, "15m", "warning"),
            ("ArtemisHubVolumeFull", critical, "5m", "critical"),
        ] {
            out.push_str(&format!(
                "  - alert: {alert}\n    expr: '{ratio} > {}'\n    for: {wait}\n    \
                 labels: {{severity: {severity}, scope: artemis-hub, threshold_percent: \"{percent}\"}}\n    \
                 annotations:\n      \
                 summary: 'Volume {{{{ $labels.persistentvolumeclaim }}}} is {{{{ $value | humanizePercentage }}}} full'\n",
                percent as f64 / 100.0
            ));
        }
    }
    Ok(out)
}

/// Where vmstorage's `-retentionPeriod` sits in its StatefulSet, and its value.
pub fn metric_retention(sts: &Value) -> Option<(usize, usize, String)> {
    let containers = sts["spec"]["template"]["spec"]["containers"].as_array()?;
    containers.iter().enumerate().find_map(|(i, c)| {
        c["args"].as_array()?.iter().enumerate().find_map(|(j, a)| {
            a.as_str()?
                .strip_prefix("-retentionPeriod=")
                .map(|v| (i, j, v.to_string()))
        })
    })
}

/// The JSON patch that sets the metric store's retention to `days`, or None
/// when it already has it. The test op makes a patch against a changed
/// StatefulSet fail rather than replace the wrong argument.
pub fn metric_retention_patch(sts: &Value, days: i64) -> Result<Option<Value>, String> {
    if !(7..=400).contains(&days) {
        return Err(format!("metric retention {days} days is out of range"));
    }
    let (i, j, current) =
        metric_retention(sts).ok_or("the metric store has no -retentionPeriod argument")?;
    let want = format!("{days}d");
    if current == want {
        return Ok(None);
    }
    let path = format!("/spec/template/spec/containers/{i}/args/{j}");
    Ok(Some(json!([
        {"op": "test", "path": path, "value": format!("-retentionPeriod={current}")},
        {"op": "replace", "path": path, "value": format!("-retentionPeriod={want}")},
    ])))
}

fn clip(mut text: String) -> String {
    if text.len() > 900 {
        let mut end = 900;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// Everything one answer asks for. Returns what changed, for the report.
/// Artemis, which replaced the hub's VictoriaMetrics, Tempo and Pyroscope
/// (2026-12-01): each store, the guard that stood for it, and the kind of
/// data whose retention it keeps.
pub const ARTEMIS_STORES: [(&str, &str, &str); 4] = [
    ("metrics", "vmstorage", "metrics"),
    ("traces", "tempo", "traces"),
    ("profiles", "pyroscope", "profiles"),
    ("logs", "loki", "logs"),
];

/// The settings an Artemis store should run (its `/settings`: retention and
/// disk guard) given what it runs now and the answer, or None when they
/// already match. What the answer leaves unset stays as it is.
pub fn artemis_settings(
    current: &Value,
    answer: &Value,
    store: &str,
) -> Result<Option<Value>, String> {
    let (_, guard, kind) = ARTEMIS_STORES
        .iter()
        .find(|(name, ..)| *name == store)
        .ok_or_else(|| format!("unknown Artemis store {store}"))?;
    let mut want = current.clone();
    let seconds = if *kind == "metrics" {
        let days = answer["metric_retention_days"].as_i64().unwrap_or(0);
        if days != 0 && !(1..=3650).contains(&days) {
            return Err(format!("metric retention {days} days is out of range"));
        }
        days * 86_400
    } else {
        retention_hours(answer, kind)?.unwrap_or(0) * 3_600
    };
    if seconds > 0 {
        want["retention_secs"] = json!(seconds);
    }
    let thin = &answer["trace_thin"];
    match thin["enabled"].as_bool() {
        Some(true) if *kind == "traces" => {
            want["thin"] = trace_thin(thin, want["retention_secs"].as_i64().unwrap_or(0))?;
        }
        Some(false) if *kind == "traces" => {
            if let Some(want) = want.as_object_mut() {
                want.remove("thin");
            }
        }
        _ => {}
    }
    let g = &answer["guards"][*guard];
    if let Some(enabled) = g["enabled"].as_bool() {
        let (high, low) = (g["high_percent"].as_i64(), g["low_percent"].as_i64());
        want["disk_guard"] = match (enabled, high, low) {
            (false, ..) => Value::Null,
            (true, Some(high), Some(low))
                if (50..=95).contains(&high) && low >= 10 && low <= high - 5 =>
            {
                json!({"low_pct": low, "high_pct": high})
            }
            _ => return Err(format!("{guard}: guard limits out of range")),
        };
    }
    Ok((want != *current).then_some(want))
}

/// Artemis's `thin` from the answer's `trace_thin`, checked again as
/// core-api checks it: what it drops cannot be brought back.
fn trace_thin(thin: &Value, retention_secs: i64) -> Result<Value, String> {
    let bad = || "the rules for older traces are out of range".to_string();
    let after = thin["full_days"].as_i64().ok_or_else(bad)?;
    let slow = thin["slow_ms"].as_i64().ok_or_else(bad)?;
    let sample = thin["sample_percent"].as_f64().ok_or_else(bad)?;
    if !(1..=30).contains(&after)
        || after * 86_400 >= retention_secs
        || !(1..=3_600_000).contains(&slow)
        || !(0.0..=100.0).contains(&sample)
    {
        return Err(bad());
    }
    Ok(json!({
        "after_secs": after * 86_400,
        "slow_ms": slow,
        "sample_ppm": (sample * 10_000.0).round() as i64,
    }))
}

/// Brings each Artemis store in `admins` (store → admin URL) to the answer's
/// settings; the stores it changed, as "store retention Nd". One that cannot
/// be reached does not keep the others from theirs.
fn apply_artemis(
    agent: &ureq::Agent,
    admins: &[(String, String)],
    token: &str,
    answer: &Value,
) -> Result<Vec<String>, String> {
    let mut changed = Vec::new();
    let mut failed = Vec::new();
    for (store, base) in admins {
        match apply_artemis_store(agent, store, base, token, answer) {
            Ok(Some(change)) => changed.push(change),
            Ok(None) => {}
            Err(e) => failed.push(e),
        }
    }
    if failed.is_empty() {
        Ok(changed)
    } else {
        Err(failed.join("; "))
    }
}

fn apply_artemis_store(
    agent: &ureq::Agent,
    store: &str,
    base: &str,
    token: &str,
    answer: &Value,
) -> Result<Option<String>, String> {
    let url = format!("{}/settings", base.trim_end_matches('/'));
    let current: Value = agent
        .get(&url)
        .set("Authorization", &format!("Bearer {token}"))
        .call()
        .map_err(|e| format!("{store}: reading settings: {e}"))?
        .into_json()
        .map_err(|e| format!("{store}: reading settings: {e}"))?;
    if let Some(want) = artemis_settings(&current, answer, store)? {
        agent
            .put(&url)
            .set("Authorization", &format!("Bearer {token}"))
            .send_json(want.clone())
            .map_err(|e| format!("{store}: writing settings: {e}"))?;
        let days = want["retention_secs"].as_i64().unwrap_or(0) as f64 / 86_400.0;
        log::info(
            "artemis settings changed",
            &[("store", store), ("retention_days", &format!("{days:.1}"))],
        );
        return Ok(Some(format!("{store} retention {days:.1}d")));
    }
    Ok(None)
}

/// `ARTEMIS_STORE_ADMIN`: `store=url` pairs, comma separated. A store may
/// appear more than once (each metric ingester keeps its own settings).
pub fn artemis_admins(spec: &str) -> Result<Vec<(String, String)>, String> {
    spec.split(',')
        .filter(|pair| !pair.trim().is_empty())
        .map(|pair| {
            let (store, url) = pair
                .trim()
                .split_once('=')
                .ok_or_else(|| format!("ARTEMIS_STORE_ADMIN entry {pair:?} is not store=url"))?;
            if !ARTEMIS_STORES.iter().any(|(name, ..)| *name == store) {
                return Err(format!("ARTEMIS_STORE_ADMIN: unknown store {store:?}"));
            }
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err(format!("ARTEMIS_STORE_ADMIN: {store} url must be http(s)"));
            }
            Ok((store.to_string(), url.to_string()))
        })
        .collect()
}

fn apply_answer(
    kube: &Kube,
    namespace: &str,
    configmap: &str,
    revision: i64,
    answer: &Value,
    reported: &[Value],
    metric_sts: Option<&str>,
) -> Result<Vec<String>, String> {
    let files = guard_files(answer)?;
    let loki = loki_overrides(answer)?;
    let plan = growth_plan(answer, reported)?;
    apply(kube, namespace, configmap, revision, &files)?;
    if let Some(overrides) = loki {
        let files = BTreeMap::from([("overrides.yaml".to_string(), overrides)]);
        apply(kube, namespace, LOKI_RUNTIME, revision, &files)?;
    }
    let mut grown = Vec::new();
    for (claim_namespace, name, gib) in plan {
        let claim_namespace = if claim_namespace.is_empty() {
            namespace
        } else {
            claim_namespace.as_str()
        };
        kube.patch(
            &format!("/api/v1/namespaces/{claim_namespace}/persistentvolumeclaims/{name}"),
            MERGE,
            &json!({"spec": {"resources": {"requests": {"storage": format!("{gib}Gi")}}}}),
        )?;
        log::info(
            "growing a volume",
            &[("claim", &name), ("gib", &gib.to_string())],
        );
        grown.push(format!("{name} to {gib} GiB"));
    }
    let days = answer["metric_retention_days"].as_i64().unwrap_or(0);
    if let (Some(name), true) = (metric_sts, days > 0) {
        let path = format!("/apis/apps/v1/namespaces/{namespace}/statefulsets/{name}");
        let sts = kube
            .get(&path)?
            .ok_or_else(|| format!("no StatefulSet {name}"))?;
        if let Some(patch) = metric_retention_patch(&sts, days)? {
            kube.patch(&path, JSON_PATCH, &patch)?;
            log::info("metric retention changed", &[("days", &days.to_string())]);
            grown.push(format!(
                "metric retention to {days} days (the metric store restarts)"
            ));
        }
    }
    Ok(grown)
}

pub fn hub_control() -> Result<(), String> {
    let url = format!(
        "{}/api/public/artemis/hub-control",
        env("ARTEMIS_HUB_CONTROL_URL")?.trim_end_matches('/')
    );
    let key = env("ARTEMIS_HUB_CONTROL_KEY")?;
    let namespace = env("POD_NAMESPACE")?;
    // The namespaces whose volumes the hub page lists and grows: the hub's own
    // and any in ARTEMIS_HUB_VOLUME_NAMESPACES (Artemis's, comma separated).
    let mut volume_namespaces = vec![namespace.clone()];
    for extra in std::env::var("ARTEMIS_HUB_VOLUME_NAMESPACES")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|ns| !ns.is_empty())
    {
        if !claim_name_ok(extra) || extra.contains('.') {
            return Err(format!(
                "ARTEMIS_HUB_VOLUME_NAMESPACES: unexpected {extra:?}"
            ));
        }
        if !volume_namespaces.iter().any(|ns| ns == extra) {
            volume_namespaces.push(extra.to_string());
        }
    }
    let configmap = env("ARTEMIS_HUB_GUARD_CONFIGMAP")?;
    let apps_configmap = std::env::var("ARTEMIS_MOBILE_APPS_CONFIGMAP")
        .ok()
        .filter(|name| !name.is_empty());
    // "<namespace>/<name>" of the managed Gatus's check file.
    let synthetics = std::env::var("ARTEMIS_SYNTHETICS_CONFIGMAP")
        .ok()
        .and_then(|v| {
            v.split_once('/')
                .map(|(ns, name)| (ns.to_string(), name.to_string()))
        })
        .filter(|(ns, name)| !ns.is_empty() && !name.is_empty());
    let proxy = std::env::var("ARTEMIS_SYNTHETICS_PROXY").unwrap_or_default();
    let set = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let disk_alerts = set("ARTEMIS_HUB_DISK_ALERTS_CONFIGMAP");
    let metric_sts = set("ARTEMIS_METRIC_STATEFULSET");
    let artemis = match set("ARTEMIS_STORE_ADMIN") {
        Some(spec) => Some((artemis_admins(&spec)?, env("ARTEMIS_STORE_ADMIN_TOKEN")?)),
        None => None,
    };
    let local = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(15))
        .build();
    let kube = Kube::in_cluster()?;
    let agent = public_agent();
    let path = format!("/api/v1/namespaces/{namespace}/configmaps/{configmap}");
    let mut applied = kube
        .get(&path)?
        .and_then(|cm| revision_of(&cm))
        .unwrap_or(0);
    let mut message = if applied > 0 {
        format!("running revision {applied}")
    } else {
        "running the chart's defaults".to_string()
    };
    log::info(
        "hub control started",
        &[("applied", &applied.to_string()), ("longhorn", LONGHORN_NS)],
    );
    loop {
        let mut poll = DEFAULT_POLL;
        // The ConfigMap says what is applied, so one deleted by hand is written again.
        match kube.get(&path) {
            Ok(cm) => applied = cm.as_ref().and_then(revision_of).unwrap_or(0),
            Err(e) => log::warn("reading the settings ConfigMap failed", &[("err", &e)]),
        }
        let reported = volumes(&kube, &volume_namespaces).unwrap_or_else(|e| {
            log::warn("listing the hub's volumes failed", &[("err", &e)]);
            Vec::new()
        });
        let mut report =
            json!({"applied_revision": applied, "message": message, "volumes": reported});
        if let Some(name) = &apps_configmap {
            // What the ConfigMap holds is what the intake runs within 30 s.
            match kube.get(&format!("/api/v1/namespaces/{namespace}/configmaps/{name}")) {
                Ok(cm) => {
                    report["applied_apps_revision"] =
                        json!(cm.as_ref().map(apps_revision_of).unwrap_or_default())
                }
                Err(e) => log::warn("reading the app list ConfigMap failed", &[("err", &e)]),
            }
        }
        if let Some(name) = &metric_sts {
            match kube.get(&format!(
                "/apis/apps/v1/namespaces/{namespace}/statefulsets/{name}"
            )) {
                Ok(Some(sts)) => {
                    if let Some((.., current)) = metric_retention(&sts) {
                        report["metric_retention"] = json!(current);
                    }
                }
                Ok(None) => {}
                Err(e) => log::warn("reading the metric store failed", &[("err", &e)]),
            }
        }
        if let Some((ns, name)) = &synthetics {
            // What the ConfigMap holds is what Gatus runs within seconds.
            match kube.get(&format!("/api/v1/namespaces/{ns}/configmaps/{name}")) {
                Ok(cm) => {
                    report["applied_synthetics_revision"] = json!(cm
                        .as_ref()
                        .and_then(|cm| cm["metadata"]["annotations"][SYNTHETICS_REVISION].as_str())
                        .unwrap_or(""))
                }
                Err(e) => log::warn("reading the checks ConfigMap failed", &[("err", &e)]),
            }
        }
        match agent
            .post(&url)
            .set("X-API-Key", &key)
            .send_json(report.clone())
            .map_err(|e| e.to_string())
            .and_then(|response| response.into_json::<Value>().map_err(|e| e.to_string()))
        {
            Ok(answer) => {
                poll = answer["poll_seconds"]
                    .as_u64()
                    .unwrap_or(DEFAULT_POLL)
                    .clamp(15, 600);
                if let Some(name) = &apps_configmap {
                    let current = report["applied_apps_revision"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    match mobile_apps_file(&answer) {
                        Ok(Some((rev, file))) if rev != current => {
                            let files = BTreeMap::from([("apps.json".to_string(), file)]);
                            match apply(&kube, &namespace, name, 0, &files) {
                                Ok(()) => {
                                    log::info("mobile app list written", &[("revision", &rev)]);
                                    poll = 1;
                                }
                                Err(e) => log::warn("writing the app list failed", &[("err", &e)]),
                            }
                        }
                        Ok(_) => {}
                        Err(e) => log::warn("app list refused", &[("err", &e)]),
                    }
                }
                if let Some((ns, name)) = &synthetics {
                    let current = report["applied_synthetics_revision"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    match synthetics_file(&answer, &proxy) {
                        Ok(Some((rev, file))) if rev != current => {
                            match apply_synthetics(&kube, ns, name, &rev, file) {
                                Ok(()) => {
                                    log::info("uptime checks written", &[("revision", &rev)]);
                                    poll = 1;
                                }
                                Err(e) => {
                                    log::warn("writing the uptime checks failed", &[("err", &e)])
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(e) => log::warn("uptime checks refused", &[("err", &e)]),
                    }
                }
                let revision = answer["revision"].as_i64().unwrap_or(0);
                if let Some(name) = &disk_alerts {
                    // The defaults too, so the hub always has disk alerts.
                    let written = disk_alert_rules(&answer, &volume_namespaces).and_then(|rules| {
                        let files = BTreeMap::from([(DISK_ALERTS_FILE.to_string(), rules)]);
                        apply(&kube, &namespace, name, revision, &files)
                    });
                    if let Err(e) = written {
                        log::warn("writing the disk alerts failed", &[("err", &e)]);
                    }
                }
                if let (Some((admins, token)), true) = (&artemis, revision > 0) {
                    match apply_artemis(&local, admins, token, &answer) {
                        Ok(changed) if !changed.is_empty() => log::info(
                            "artemis settings applied",
                            &[("stores", &changed.join(", "))],
                        ),
                        Ok(_) => {}
                        Err(e) => log::warn("applying the Artemis settings failed", &[("err", &e)]),
                    }
                }
                if revision > 0 {
                    match apply_answer(
                        &kube,
                        &namespace,
                        &configmap,
                        revision,
                        &answer,
                        &reported,
                        metric_sts.as_deref(),
                    ) {
                        Ok(grown) => {
                            if revision != applied || !grown.is_empty() {
                                log::info("applied", &[("revision", &revision.to_string())]);
                                // Report it now rather than a poll later.
                                poll = 1;
                            }
                            applied = revision;
                            message = if grown.is_empty() {
                                format!("applied revision {revision}")
                            } else {
                                clip(format!(
                                    "applied revision {revision}; growing {}",
                                    grown.join(", ")
                                ))
                            };
                        }
                        Err(e) => {
                            log::warn(
                                "not applied",
                                &[("revision", &revision.to_string()), ("err", &e)],
                            );
                            message = clip(format!("revision {revision} not applied: {e}"));
                        }
                    }
                } else {
                    // Loki's backend reads its overrides file at start, so it
                    // exists before anyone changes a setting (the chart's own
                    // retention, as answered).
                    let written = loki_overrides(&answer).and_then(|overrides| match overrides {
                        Some(o) => apply(
                            &kube,
                            &namespace,
                            LOKI_RUNTIME,
                            0,
                            &BTreeMap::from([("overrides.yaml".to_string(), o)]),
                        ),
                        None => Ok(()),
                    });
                    if let Err(e) = written {
                        log::warn("writing Loki's overrides failed", &[("err", &e)]);
                    }
                }
            }
            Err(e) => log::warn("ask failed", &[("err", &e)]),
        }
        std::thread::sleep(Duration::from_secs(poll));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_alerts_default_and_per_volume() {
        let both = disk_alert_rules(
            &json!({}),
            &["artemis-hub".to_string(), "artemis".to_string()],
        )
        .unwrap();
        assert!(
            both.contains("kubelet_volume_stats_used_bytes{namespace=~\"artemis-hub|artemis\"} /")
        );
        let rules = disk_alert_rules(&json!({}), &["artemis-hub".to_string()]).unwrap();
        assert!(rules.contains("kubelet_volume_stats_used_bytes{namespace=\"artemis-hub\"} /"));
        assert!(rules.contains("> 0.8'") && rules.contains("> 0.9'"));
        let rules = disk_alert_rules(
            &json!({"volume_alerts": {"data-artemis-vmstorage-0": {"warning_percent": 70, "critical_percent": 85}, "a.b": {"warning_percent": 60, "critical_percent": 95}}}),
            &["artemis-hub".to_string()],
        )
        .unwrap();
        assert!(
            rules.contains(r#"persistentvolumeclaim!~"a\\.b|data-artemis-vmstorage-0""#),
            "{rules}"
        );
        assert!(
            rules.contains(r#"persistentvolumeclaim="data-artemis-vmstorage-0"}) > 0.7'"#),
            "{rules}"
        );
        assert!(
            rules.contains(r#"persistentvolumeclaim="data-artemis-vmstorage-0"}) > 0.85'"#),
            "{rules}"
        );
        assert_eq!(rules.matches("- alert:").count(), 6);
        assert!(rules.contains(r#"threshold_percent: "60""#), "{rules}");
        for bad in [
            json!({"volume_alerts": {"v": {"warning_percent": 40, "critical_percent": 90}}}),
            json!({"volume_alerts": {"v": {"warning_percent": 80, "critical_percent": 80}}}),
            json!({"volume_alerts": {"v\"}": {"warning_percent": 80, "critical_percent": 90}}}),
        ] {
            assert!(
                disk_alert_rules(&bad, &["artemis-hub".to_string()]).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn artemis_settings_follow_the_answer_and_keep_what_it_leaves_unset() {
        let current = json!({"retention_secs": 604_800, "disk_guard": null});
        let answer = json!({
            "retention_hours": {"traces": 720},
            "guards": {"tempo": {"enabled": true, "high_percent": 85, "low_percent": 75, "min_age_minutes": 360}},
        });
        assert_eq!(
            artemis_settings(&current, &answer, "traces").unwrap(),
            Some(
                json!({"retention_secs": 2_592_000, "disk_guard": {"low_pct": 75, "high_pct": 85}})
            )
        );
        // Profiles: no retention or guard in the answer, nothing changes.
        assert_eq!(
            artemis_settings(&current, &answer, "profiles").unwrap(),
            None
        );
        let metrics =
            json!({"metric_retention_days": 30, "guards": {"vmstorage": {"enabled": false}}});
        let running =
            json!({"retention_secs": 2_592_000, "disk_guard": {"low_pct": 75, "high_pct": 85}});
        assert_eq!(
            artemis_settings(&running, &metrics, "metrics").unwrap(),
            Some(json!({"retention_secs": 2_592_000, "disk_guard": null}))
        );
        let bad =
            json!({"guards": {"tempo": {"enabled": true, "high_percent": 99, "low_percent": 10}}});
        assert!(artemis_settings(&current, &bad, "traces").is_err());
        assert!(artemis_settings(&current, &answer, "nope").is_err());
    }

    #[test]
    fn older_traces_are_thinned_as_the_answer_says() {
        let current = json!({"retention_secs": 1_296_000, "disk_guard": null});
        let rules = |full_days: i64| {
            json!({
                "retention_hours": {"traces": 720},
                "trace_thin": {"enabled": true, "full_days": full_days, "slow_ms": 1000, "sample_percent": 1.5},
            })
        };
        let thinned = artemis_settings(&current, &rules(15), "traces")
            .unwrap()
            .unwrap();
        assert_eq!(
            thinned,
            json!({"retention_secs": 2_592_000, "disk_guard": null,
                "thin": {"after_secs": 1_296_000, "slow_ms": 1000, "sample_ppm": 15_000}})
        );
        assert!(artemis_settings(&current, &rules(30), "traces").is_err());
        assert_eq!(
            artemis_settings(&current, &rules(15), "logs").unwrap(),
            None
        );
        // An older core-api says nothing: the store keeps its rules.
        let silent = json!({"retention_hours": {"traces": 720}});
        assert_eq!(artemis_settings(&thinned, &silent, "traces").unwrap(), None);
        let off = json!({"trace_thin": {"enabled": false}});
        assert_eq!(
            artemis_settings(&thinned, &off, "traces").unwrap(),
            Some(json!({"retention_secs": 2_592_000, "disk_guard": null}))
        );
    }

    #[test]
    fn artemis_admins_parse_store_url_pairs() {
        assert_eq!(
            artemis_admins("metrics=http://m:9010, traces=http://t:9012").unwrap(),
            vec![
                ("metrics".into(), "http://m:9010".into()),
                ("traces".into(), "http://t:9012".into())
            ]
        );
        assert!(artemis_admins("nope=http://l:9014").is_err());
        assert!(artemis_admins("metrics=m:9010").is_err());
    }

    #[test]
    fn metric_retention_patch_replaces_only_the_flag() {
        let sts = json!({"spec": {"template": {"spec": {"containers": [
            {"name": "vmstorage", "args": ["-storageDataPath=/storage", "-retentionPeriod=30d"]}
        ]}}}});
        assert_eq!(metric_retention(&sts).unwrap().2, "30d");
        assert_eq!(metric_retention_patch(&sts, 30).unwrap(), None);
        let patch = metric_retention_patch(&sts, 60).unwrap().unwrap();
        assert_eq!(patch[0]["value"], "-retentionPeriod=30d");
        assert_eq!(patch[1]["path"], "/spec/template/spec/containers/0/args/1");
        assert_eq!(patch[1]["value"], "-retentionPeriod=60d");
        assert!(metric_retention_patch(&sts, 3).is_err());
    }

    fn answer(guards: Value, retention: Value) -> Value {
        json!({"guards": guards, "retention_hours": retention})
    }

    #[test]
    fn writes_one_file_per_store() {
        let files = guard_files(&answer(
            json!({
                "tempo": {"enabled": true, "high_percent": 90, "low_percent": 80, "min_age_minutes": 120},
                "pyroscope": {"enabled": false, "high_percent": 85, "low_percent": 75, "min_age_minutes": 360},
            }),
            json!({"traces": 168, "logs": 72}),
        ))
        .unwrap();
        assert_eq!(
            files["tempo.env"],
            "GUARD_ENABLED=1\nGUARD_HIGH=90\nGUARD_LOW=80\nGUARD_MIN_AGE_MINUTES=120\nGUARD_RETENTION_HOURS=168\n"
        );
        // No profile retention in the answer: the guard keeps its own.
        assert_eq!(
            files["pyroscope.env"],
            "GUARD_ENABLED=0\nGUARD_HIGH=85\nGUARD_LOW=75\nGUARD_MIN_AGE_MINUTES=360\n"
        );
    }

    #[test]
    fn refuses_what_core_api_refuses() {
        let ok =
            json!({"enabled": true, "high_percent": 85, "low_percent": 75, "min_age_minutes": 360});
        let one = |g: Value| guard_files(&answer(json!({ "tempo": g }), json!({})));
        assert!(one(ok.clone()).is_ok());
        for (field, value) in [
            ("high_percent", json!(99)),
            ("low_percent", json!(82)),
            ("low_percent", json!(5)),
            ("min_age_minutes", json!(30)),
            ("high_percent", json!("85")),
            ("enabled", json!("yes")),
        ] {
            let mut g = ok.clone();
            g[field] = value;
            assert!(one(g).is_err(), "{field}");
        }
        assert!(guard_files(&answer(json!({"Tempo; rm": ok.clone()}), json!({}))).is_err());
        assert!(guard_files(&json!({"guards": []})).is_err());
        for retention in [
            json!({"traces": 12}),
            json!({"traces": 800}),
            json!({"traces": "168"}),
            json!({"traces": 5}),
        ] {
            assert!(
                guard_files(&answer(json!({"tempo": ok.clone()}), retention.clone())).is_err(),
                "{retention}"
            );
        }
        assert!(loki_overrides(&json!({"retention_hours": {"logs": 1000}})).is_err());
    }

    #[test]
    fn writes_lokis_overrides() {
        assert_eq!(
            loki_overrides(&json!({"retention_hours": {"logs": 168}}))
                .unwrap()
                .unwrap(),
            "overrides:\n  fake:\n    retention_period: 168h\n"
        );
        assert_eq!(loki_overrides(&json!({})).unwrap(), None);
    }

    #[test]
    fn reads_the_applied_revision() {
        assert_eq!(
            revision_of(&json!({"metadata": {"annotations": {REVISION: "7"}}})),
            Some(7)
        );
        assert_eq!(revision_of(&json!({"metadata": {}})), None);
    }

    #[test]
    fn checks_the_app_list_before_the_intake_trusts_it() {
        let hash = "a".repeat(64);
        let good = json!({"mobile_apps_revision": "0f1e", "mobile_apps": [{
            "name": "shop-web", "cluster": "web", "project": "shop-web", "env": "",
            "origins": ["https://shop.example.co.id"], "key_sha256": [hash]}]});
        let (rev, file) = mobile_apps_file(&good).unwrap().unwrap();
        assert_eq!(rev, "0f1e");
        let parsed: Value = serde_json::from_str(&file).unwrap();
        assert_eq!(parsed["apps"][0]["key_sha256"][0], json!("a".repeat(64)));
        assert_eq!(
            apps_revision_of(&json!({"data": {"apps.json": file}})),
            "0f1e"
        );
        assert!(
            mobile_apps_file(&json!({"revision": 3})).unwrap().is_none(),
            "an older core-api"
        );
        let tuned = json!({"mobile_apps_revision": "0f1f", "mobile_apps": [{
            "name": "orders-android", "cluster": "mobile", "project": "orders-android", "env": "",
            "origins": [], "key_sha256": [hash], "hash_user_ids": true,
            "config": {"disabled": true, "session_sample_rate": 0.5,
                "endpoints": ["https://intake.example.com/artemis"], "first_party_hosts": ["*.example.com"]}}]});
        let parsed: Value =
            serde_json::from_str(&mobile_apps_file(&tuned).unwrap().unwrap().1).unwrap();
        assert_eq!(parsed["apps"][0]["hash_user_ids"], json!(true));
        assert_eq!(parsed["apps"][0]["config"]["disabled"], json!(true));
        for bad in [
            json!({"unknown": 1}),
            json!({"session_sample_rate": 2}),
            json!({"endpoints": ["http://intake.example.com"]}),
            json!({"batch_interval_seconds": 1}),
            json!("off"),
        ] {
            let mut app = tuned.clone();
            app["mobile_apps"][0]["config"] = bad.clone();
            assert!(mobile_apps_file(&app).is_err(), "config {bad} accepted");
        }
        let empty = json!({"mobile_apps_revision": "ab", "mobile_apps": []});
        assert_eq!(
            mobile_apps_file(&empty).unwrap().unwrap().0,
            "ab",
            "every key revoked is a list"
        );
        for (field, bad) in [
            ("cluster", json!("Kube System")),
            ("cluster", json!("")),
            ("name", json!("../x")),
            ("origins", json!(["https://*.example.co.id"])),
            ("origins", json!(["javascript:x"])),
            ("key_sha256", json!(["not-a-hash"])),
            ("key_sha256", json!([])),
            ("env", json!("a b")),
        ] {
            let mut answer = good.clone();
            answer["mobile_apps"][0][field] = bad.clone();
            assert!(mobile_apps_file(&answer).is_err(), "{field} {bad}");
        }
        let mut answer = good.clone();
        answer["mobile_apps_revision"] = json!("XYZ");
        assert!(mobile_apps_file(&answer).is_err());
    }

    #[test]
    fn a_web_app_may_report_under_a_cluster_project() {
        let answer = json!({"mobile_apps_revision": "ab", "mobile_apps": [{
            "name": "demo-shop-dev", "cluster": "demo-shop-dev", "project": "demo-shop-dev", "env": "",
            "origins": ["https://sit.shop.example.com"], "key_sha256": ["a".repeat(64)],
        }]});
        let (_, file) = mobile_apps_file(&answer).unwrap().unwrap();
        let parsed: Value = serde_json::from_str(&file).unwrap();
        assert_eq!(parsed["apps"][0]["cluster"], json!("demo-shop-dev"));
    }

    #[test]
    fn renders_the_uptime_checks_from_checked_fields() {
        let check = json!({"name": "DemoShop SIT", "cluster": "demo-shop-dev", "project": "demo-shop-dev",
            "url": "https://sit.shop.example.com/health", "via_proxy": true, "interval_seconds": 60,
            "max_response_ms": 5000, "status_below": 400, "cert_min_days": 7});
        let answer =
            json!({"synthetic_checks_revision": "0a1b", "synthetic_checks": [check.clone()]});
        let (rev, file) = synthetics_file(&answer, "http://proxy:8080")
            .unwrap()
            .unwrap();
        assert_eq!(rev, "0a1b");
        let file: Value = serde_json::from_str(&file).unwrap();
        let endpoint = &file["endpoints"][0];
        assert_eq!(
            endpoint["name"],
            "DemoShop SIT | https://sit.shop.example.com/health"
        );
        assert_eq!(endpoint["group"], "demo-shop-dev/demo-shop-dev");
        assert_eq!(endpoint["interval"], "60s");
        assert_eq!(endpoint["client"]["proxy-url"], "http://proxy:8080");
        assert_eq!(
            endpoint["conditions"],
            json!([
                "[STATUS] < 400",
                "[RESPONSE_TIME] < 5000",
                "[CERTIFICATE_EXPIRATION] > 168h"
            ])
        );
        // No project: the cluster is the group; http drops the certificate rule.
        let mut plain = check.clone();
        plain["project"] = json!("");
        plain["url"] = json!("http://app.example.com");
        plain["via_proxy"] = json!(false);
        plain["status_below"] = json!(0);
        let answer = json!({"synthetic_checks_revision": "1", "synthetic_checks": [plain]});
        let file: Value =
            serde_json::from_str(&synthetics_file(&answer, "http://p").unwrap().unwrap().1)
                .unwrap();
        assert_eq!(file["endpoints"][0]["group"], "demo-shop-dev");
        assert!(file["endpoints"][0]["client"].is_null());
        assert_eq!(
            file["endpoints"][0]["conditions"],
            json!(["[RESPONSE_TIME] < 5000"])
        );
        // An empty list is still written (every check removed).
        let empty = json!({"synthetic_checks_revision": "2", "synthetic_checks": []});
        assert_eq!(
            serde_json::from_str::<Value>(&synthetics_file(&empty, "").unwrap().unwrap().1)
                .unwrap()["endpoints"],
            json!([])
        );
        assert!(synthetics_file(&json!({"revision": 1}), "")
            .unwrap()
            .is_none());
        for (key, bad) in [
            ("name", json!("a | b")),
            ("name", json!("x\ny")),
            ("cluster", json!("a/b")),
            ("url", json!("https://10.0.0.1/")),
            ("url", json!("https://app.example.com:22/")),
            ("url", json!("https://app.example.com/\"\n- name: x")),
            ("url", json!("file:///etc/passwd")),
            ("interval_seconds", json!(1)),
            ("max_response_ms", json!(0)),
            ("status_below", json!(404)),
            ("cert_min_days", json!(365)),
        ] {
            let mut c = check.clone();
            c[key] = bad.clone();
            let answer = json!({"synthetic_checks_revision": "3", "synthetic_checks": [c]});
            assert!(synthetics_file(&answer, "").is_err(), "{key} {bad}");
        }
        let answer = json!({"synthetic_checks_revision": "XYZ", "synthetic_checks": []});
        assert!(synthetics_file(&answer, "").is_err());
    }

    #[test]
    fn reads_quantities() {
        assert_eq!(quantity_bytes("100Gi"), Some(100.0 * GIB));
        assert_eq!(quantity_bytes("107374182400"), Some(100.0 * GIB));
        assert_eq!(quantity_bytes("10G"), Some(1e10));
        assert_eq!(quantity_bytes("1.5Ti"), Some(1536.0 * GIB));
        assert_eq!(quantity_bytes("10x"), None);
        assert_eq!(gib_of(&json!("50Gi")), 50);
    }

    #[test]
    fn names_the_store() {
        assert_eq!(store_of("data-artemis-loki-write-0"), "loki-write");
        assert_eq!(store_of("unified-tempo-data"), "tempo");
        assert_eq!(store_of("data-artemis-vmstorage-2"), "vmstorage");
        assert_eq!(store_of("hub-alloy-data-artemis-alloy-apm-1"), "alloy-apm");
        assert_eq!(
            store_of("data-artemis-metrics-ingester-3"),
            "artemis-metrics-ingester"
        );
        assert_eq!(store_of("data-artemis-traces-0"), "artemis-traces");
        assert_eq!(store_of("something-else"), "");
    }

    #[test]
    fn measures_room_as_longhorn_does() {
        // 973 GiB disk, 292 reserved, 680 scheduled: 1 GiB left at 100%.
        let disk = json!({"storageMaximum": 973.0 * GIB, "storageAvailable": 700.0 * GIB, "storageScheduled": 680.0 * GIB});
        assert_eq!(
            (disk_room(&disk, 292.0 * GIB, 100.0, 25.0) / GIB).floor(),
            1.0
        );
        assert_eq!(
            (disk_room(&disk, 292.0 * GIB, 200.0, 25.0) / GIB).floor(),
            682.0
        );
        // Below the minimal available share nothing more is scheduled.
        let full = json!({"storageMaximum": 100.0 * GIB, "storageAvailable": 20.0 * GIB, "storageScheduled": 0.0});
        assert_eq!(disk_room(&full, 0.0, 100.0, 25.0), 0.0);
    }

    #[test]
    fn grows_only_known_claims_upwards() {
        let reported = vec![
            json!({"name": "unified-tempo-data", "requested_gib": 100, "expandable": true}),
            json!({"name": "fixed", "requested_gib": 10, "expandable": false}),
            json!({"name": "data-artemis-logs-0", "namespace": "artemis", "requested_gib": 80, "expandable": true}),
        ];
        let plan = growth_plan(
            &json!({"volume_gib": {"unified-tempo-data": 120}}),
            &reported,
        )
        .unwrap();
        assert_eq!(
            plan,
            vec![(String::new(), "unified-tempo-data".to_string(), 120)]
        );
        assert_eq!(
            growth_plan(
                &json!({"volume_gib": {"data-artemis-logs-0": 100}}),
                &reported
            )
            .unwrap(),
            vec![(
                "artemis".to_string(),
                "data-artemis-logs-0".to_string(),
                100
            )]
        );
        assert!(growth_plan(
            &json!({"volume_gib": {"unified-tempo-data": 90}}),
            &reported
        )
        .unwrap()
        .is_empty());
        assert!(growth_plan(&json!({"volume_gib": {"other": 20}}), &reported).is_err());
        assert!(growth_plan(&json!({"volume_gib": {"fixed": 20}}), &reported).is_err());
        assert!(growth_plan(
            &json!({"volume_gib": {"unified-tempo-data": 5000}}),
            &reported
        )
        .is_err());
        assert!(growth_plan(&json!({}), &reported).unwrap().is_empty());
    }
}
