//! Gateway tracing (2026-11-14): the cluster's edge proxy starts a W3C trace
//! for every request that arrives without one and passes the `traceparent`
//! on, so the backend's spans (captured by the node agent, which honours the
//! header since 0.16.9) land in one trace with no change to application pods.
//!
//! `artemis-control` runs this when the chart turns it on
//! (`gatewayTracing.enabled`, env `ARTEMIS_GATEWAY_TRACING=on`). It keeps the
//! cluster in that state rather than applying it once, because the gateway's
//! own Helm charts undo it on every upgrade. What it does, by gateway:
//!
//! - NGINX Gateway Fabric: points the class's NginxProxy exporter at the
//!   agent's intake when no exporter is set, and keeps one
//!   ObservabilityPolicy per 16 routes (the CRD's limit) on every HTTPRoute
//!   and GRPCRoute of the class's Gateways (`ratio: 100`, `propagate`). NGF
//!   rejects every policy while two routes share hostname and path, so such
//!   pairs are merged into one route when that keeps routing identical (same
//!   rules, same parents): the hostnames of both on one route, the other
//!   deleted. Any other overlap is only reported.
//! - ingress-nginx 1.10 and later: adds the OpenTelemetry keys to the
//!   controller's ConfigMap. Older controllers get `http-snippet` and
//!   `location-snippet` instead: nginx makes the `traceparent` from its own
//!   `$request_id`, no module needed. A key the ConfigMap already sets is
//!   left as it is. The controller tests the config before it reloads nginx.
//! - Traefik: reported only; its tracing is a startup flag, so turning it on
//!   restarts the proxy.
//! - A plain nginx or HAProxy that proxies (its config from a ConfigMap, read
//!   once at start): reported only, with the lines to add kept in the state
//!   ConfigMap (`nginx-snippet`, `haproxy-snippet`). Taking a change needs a
//!   restart the team picks the time of, and the file is theirs.
//!
//! Every write is a server-side apply under the field manager `artemis`, so
//! only the fields named here are owned, and every object it creates carries
//! `app.kubernetes.io/managed-by: artemis`. What it did and what it left is
//! logged and kept in the ConfigMap `artemis-gateway-tracing`.

use crate::kube::Kube;
use crate::log;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::Duration;

pub const MANAGER: &str = "artemis";
const MANAGED_BY: &str = "app.kubernetes.io/managed-by";
const MERGED_FROM: &str = "artemis.example.com/merged-from";
/// The hostnames a merge added to the kept route, comma-separated: taken off
/// again when the dropped route comes back with rules of its own.
const MERGED_HOSTS: &str = "artemis.example.com/merged-hostnames";
const POLICY_PREFIX: &str = "artemis-tracing-";
const POLICY_TARGETS: usize = 16;
const NGF_CONTROLLER: &str = "gateway.nginx.org/nginx-gateway-controller";
const NGF_API: &str = "gateway.nginx.org/v1alpha2";
const GW_API: &str = "/apis/gateway.networking.k8s.io/v1";
const MERGE: &str = "application/merge-patch+json";
const INTERVAL: Duration = Duration::from_secs(60);

/// A route of an NGF Gateway, as far as overlaps and policies need it.
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub kind: String,
    pub namespace: String,
    pub name: String,
    pub hostnames: Vec<String>,
    /// `(type, value)` of every path match; a rule without matches is `/`.
    pub paths: Vec<(String, String)>,
    pub rules: Value,
    /// The parent Gateways, `namespace/name[/section]`, sorted.
    pub parents: Vec<String>,
    /// A merge done here: the dropped route's name and the hostnames added.
    pub merged: Option<(String, Vec<String>)>,
}

impl Route {
    fn key(&self) -> String {
        format!("{}/{}", self.namespace, self.name)
    }
}

/// One change the reconciler makes this round.
#[derive(Debug, PartialEq)]
pub enum Change {
    /// Server-side apply of `body` at `path`.
    Apply {
        path: String,
        body: Value,
    },
    /// JSON merge patch.
    Patch {
        path: String,
        body: Value,
    },
    Delete {
        path: String,
    },
}

#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub changes: Vec<Change>,
    /// What was found and left alone, for people to act on.
    pub notes: Vec<String>,
}

// --- NGINX Gateway Fabric -------------------------------------------------

/// NGF's GatewayClasses: name and the NginxProxy (`namespace`, `name`) they
/// point at, if any.
pub fn ngf_classes(classes: &[Value]) -> Vec<(String, Option<(String, String)>)> {
    classes
        .iter()
        .filter(|c| c["spec"]["controllerName"].as_str() == Some(NGF_CONTROLLER))
        .map(|c| {
            let p = &c["spec"]["parametersRef"];
            let proxy = (p["kind"].as_str() == Some("NginxProxy")).then(|| {
                (
                    p["namespace"].as_str().unwrap_or_default().to_string(),
                    p["name"].as_str().unwrap_or_default().to_string(),
                )
            });
            (str_of(&c["metadata"]["name"]), proxy)
        })
        .collect()
}

/// The Gateways (`namespace/name`) of the given classes.
pub fn class_gateways(gateways: &[Value], classes: &BTreeSet<String>) -> BTreeSet<String> {
    gateways
        .iter()
        .filter(|g| classes.contains(g["spec"]["gatewayClassName"].as_str().unwrap_or_default()))
        .map(|g| {
            format!(
                "{}/{}",
                str_of(&g["metadata"]["namespace"]),
                str_of(&g["metadata"]["name"])
            )
        })
        .collect()
}

/// The routes attached to one of `gateways`.
pub fn routes_on(kind: &str, items: &[Value], gateways: &BTreeSet<String>) -> Vec<Route> {
    let mut out = Vec::new();
    for r in items {
        let namespace = str_of(&r["metadata"]["namespace"]);
        let mut parents: Vec<String> = r["spec"]["parentRefs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["kind"].as_str().unwrap_or("Gateway") == "Gateway")
            .map(|p| {
                let ns = p["namespace"].as_str().unwrap_or(&namespace);
                let base = format!("{ns}/{}", str_of(&p["name"]));
                match p["sectionName"].as_str() {
                    Some(s) => format!("{base}/{s}"),
                    None => base,
                }
            })
            .collect();
        parents.sort();
        if !parents
            .iter()
            .any(|p| gateways.contains(&p.splitn(3, '/').take(2).collect::<Vec<_>>().join("/")))
        {
            continue;
        }
        let rules = r["spec"]["rules"].clone();
        let mut paths = Vec::new();
        for rule in rules.as_array().into_iter().flatten() {
            let matches = rule["matches"].as_array().filter(|m| !m.is_empty());
            match matches {
                None => paths.push(("PathPrefix".into(), "/".into())),
                Some(ms) => {
                    for m in ms {
                        let p = &m["path"];
                        paths.push((
                            p["type"].as_str().unwrap_or("PathPrefix").into(),
                            p["value"].as_str().unwrap_or("/").into(),
                        ));
                    }
                }
            }
        }
        out.push(Route {
            kind: kind.into(),
            namespace,
            name: str_of(&r["metadata"]["name"]),
            hostnames: r["spec"]["hostnames"]
                .as_array()
                .map(|h| {
                    h.iter()
                        .filter_map(|v| v.as_str())
                        .map(String::from)
                        .collect()
                })
                .filter(|h: &Vec<String>| !h.is_empty())
                .unwrap_or_else(|| vec!["*".into()]),
            paths,
            rules,
            parents,
            merged: r["metadata"]["annotations"][MERGED_FROM]
                .as_str()
                .map(|from| {
                    let hosts = r["metadata"]["annotations"][MERGED_HOSTS]
                        .as_str()
                        .unwrap_or_default();
                    (
                        from.to_string(),
                        hosts
                            .split(',')
                            .filter(|h| !h.is_empty())
                            .map(String::from)
                            .collect(),
                    )
                }),
        });
    }
    out.sort_by_key(|r| (r.namespace.clone(), r.kind.clone(), r.name.clone()));
    out
}

/// Whether two Gateway API hostnames can both match one request:
/// `*.example.com` covers any name below example.com, `*` covers all.
pub fn hosts_overlap(a: &str, b: &str) -> bool {
    let covers = |wild: &str, host: &str| {
        wild == "*"
            || wild
                .strip_prefix('*')
                .is_some_and(|suffix| host.ends_with(suffix) && host.len() > suffix.len())
    };
    a == b || covers(a, b) || covers(b, a)
}

fn gateways_of(r: &Route) -> BTreeSet<String> {
    r.parents
        .iter()
        .map(|p| p.splitn(3, '/').take(2).collect::<Vec<_>>().join("/"))
        .collect()
}

/// Pairs of routes on a common Gateway that share a path on overlapping
/// hostnames: NGF's "TargetConflict", which makes it reject every policy.
pub fn overlaps(routes: &[Route]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for i in 0..routes.len() {
        for j in i + 1..routes.len() {
            let (a, b) = (&routes[i], &routes[j]);
            if a.kind != b.kind || gateways_of(a).is_disjoint(&gateways_of(b)) {
                continue;
            }
            let path = a.paths.iter().any(|p| b.paths.contains(p));
            let host = a
                .hostnames
                .iter()
                .any(|h| b.hostnames.iter().any(|g| hosts_overlap(h, g)));
            if path && host {
                out.push((i, j));
            }
        }
    }
    out
}

/// The merge of an overlapping pair when it keeps routing identical: one
/// namespace, the same parents and the same rules, so both hostnames on one
/// route answer exactly as the two did. Returns (kept, dropped, hostnames).
/// The route without a wildcard host is kept (it is usually the one other
/// routes of the same host sit beside).
pub fn safe_merge<'a>(a: &'a Route, b: &'a Route) -> Option<(&'a Route, &'a Route, Vec<String>)> {
    if a.kind != "HTTPRoute"
        || a.kind != b.kind
        || a.namespace != b.namespace
        || a.parents != b.parents
        || a.rules != b.rules
    {
        return None;
    }
    let wild = |r: &Route| r.hostnames.iter().any(|h| h.starts_with('*'));
    let (keep, drop) = match (wild(a), wild(b)) {
        (true, false) => (b, a),
        (false, true) => (a, b),
        _ if a.name <= b.name => (a, b),
        _ => (b, a),
    };
    if keep.hostnames.iter().any(|h| h == "*") || drop.hostnames.iter().any(|h| h == "*") {
        // A route with no hostnames answers every name; merging it would
        // narrow it to the other's names.
        return None;
    }
    let mut hostnames = keep.hostnames.clone();
    for h in &drop.hostnames {
        if !hostnames.contains(h) {
            hostnames.push(h.clone());
        }
    }
    Some((keep, drop, hostnames))
}

fn route_path(r: &Route) -> String {
    format!(
        "{GW_API}/namespaces/{}/{}s/{}",
        r.namespace,
        r.kind.to_lowercase(),
        r.name
    )
}

fn policy_path(namespace: &str, name: &str) -> String {
    format!("/apis/gateway.nginx.org/v1alpha2/namespaces/{namespace}/observabilitypolicies/{name}")
}

/// Every route a policy not made here already targets: NGF allows one
/// ObservabilityPolicy per route, and the team's own wins.
pub fn foreign_targets(policies: &[Value]) -> HashSet<String> {
    let mut out = HashSet::new();
    for p in policies.iter().filter(|p| !ours(p)) {
        let ns = str_of(&p["metadata"]["namespace"]);
        for t in p["spec"]["targetRefs"].as_array().into_iter().flatten() {
            out.insert(format!(
                "{}/{}/{}",
                str_of(&t["kind"]),
                ns,
                str_of(&t["name"])
            ));
        }
    }
    out
}

fn ours(object: &Value) -> bool {
    object["metadata"]["labels"][MANAGED_BY].as_str() == Some(MANAGER)
}

/// The policies there should be: per namespace, the routes in name order, 16
/// to a policy. A route named in a policy the team made is left out.
pub fn desired_policies(routes: &[Route], foreign: &HashSet<String>) -> Vec<Value> {
    let mut by_ns: BTreeMap<&str, Vec<&Route>> = BTreeMap::new();
    for r in routes {
        if !foreign.contains(&format!("{}/{}/{}", r.kind, r.namespace, r.name)) {
            by_ns.entry(&r.namespace).or_default().push(r);
        }
    }
    let mut out = Vec::new();
    for (ns, list) in by_ns {
        for (i, chunk) in list.chunks(POLICY_TARGETS).enumerate() {
            out.push(json!({
                "apiVersion": NGF_API, "kind": "ObservabilityPolicy",
                "metadata": {"name": format!("{POLICY_PREFIX}{i}"), "namespace": ns, "labels": {MANAGED_BY: MANAGER}},
                "spec": {
                    "tracing": {"strategy": "ratio", "ratio": 100, "context": "propagate"},
                    "targetRefs": chunk.iter().map(|r| json!({"group": "gateway.networking.k8s.io", "kind": r.kind, "name": r.name})).collect::<Vec<_>>(),
                },
            }));
        }
    }
    out
}

pub struct NgfInput<'a> {
    pub classes: &'a [Value],
    pub gateways: &'a [Value],
    pub http_routes: &'a [Value],
    pub grpc_routes: &'a [Value],
    pub policies: &'a [Value],
    /// The NginxProxies the classes name, by `namespace/name` (None: missing).
    pub proxies: &'a BTreeMap<String, Option<Value>>,
    /// The agent intake's address, `artemis-intake.<ns>.svc:34317`.
    pub intake: &'a str,
}

pub fn plan_ngf(input: &NgfInput) -> Plan {
    let mut plan = Plan::default();
    let classes = ngf_classes(input.classes);
    if classes.is_empty() {
        return plan;
    }
    for (class, proxy) in &classes {
        let Some((ns, name)) = proxy else {
            plan.notes.push(format!(
                "GatewayClass {class} names no NginxProxy, so NGF has nowhere to set the exporter: add a parametersRef to an NginxProxy"
            ));
            continue;
        };
        match input.proxies.get(&format!("{ns}/{name}")).and_then(|p| p.as_ref()) {
            None => plan.notes.push(format!("NginxProxy {ns}/{name} of class {class} does not exist")),
            Some(p) => match p["spec"]["telemetry"]["exporter"]["endpoint"].as_str() {
                Some(e) if e == input.intake => {}
                Some(e) => plan.notes.push(format!(
                    "NginxProxy {ns}/{name} already exports to {e}; left as it is, so its spans do not reach Artemis"
                )),
                None => plan.changes.push(Change::Apply {
                    path: format!("/apis/gateway.nginx.org/v1alpha2/namespaces/{ns}/nginxproxies/{name}"),
                    body: json!({"apiVersion": NGF_API, "kind": "NginxProxy",
                        "metadata": {"name": name, "namespace": ns},
                        "spec": {"telemetry": {"exporter": {"endpoint": input.intake}}}}),
                }),
            },
        }
    }
    let names: BTreeSet<String> = classes.iter().map(|(c, _)| c.clone()).collect();
    let gateways = class_gateways(input.gateways, &names);
    let mut routes = routes_on("HTTPRoute", input.http_routes, &gateways);
    routes.extend(routes_on("GRPCRoute", input.grpc_routes, &gateways));

    // Overlaps: merge the safe ones (each route at most once a round), report the rest.
    let mut gone: HashSet<String> = HashSet::new();
    // A merge undone first: the dropped route is back with rules of its own
    // (the team changed it), so the hostnames added here come off the kept
    // route and the team's route answers them, as before the merge.
    for keep in &routes {
        let Some((from, added)) = &keep.merged else {
            continue;
        };
        let Some(back) = routes
            .iter()
            .find(|r| r.namespace == keep.namespace && r.kind == keep.kind && &r.name == from)
        else {
            continue;
        };
        if safe_merge(keep, back).is_some() {
            continue;
        }
        let hostnames: Vec<String> = keep
            .hostnames
            .iter()
            .filter(|h| !added.contains(h))
            .cloned()
            .collect();
        if added.is_empty() || hostnames.is_empty() {
            plan.notes.push(format!(
                "{} came back with different rules, but which hostnames the merge added into {} is not recorded: left for the team",
                back.key(), keep.key()
            ));
        } else {
            plan.changes.push(Change::Patch {
                path: route_path(keep),
                body: json!({"metadata": {"annotations": {MERGED_FROM: null, MERGED_HOSTS: null}}, "spec": {"hostnames": hostnames}}),
            });
            plan.notes.push(format!(
                "{} came back with different rules: took {} off {} so the team's route answers them again",
                back.key(), added.join(", "), keep.key()
            ));
        }
        gone.insert(keep.key());
        gone.insert(back.key());
    }
    for (i, j) in overlaps(&routes) {
        let (a, b) = (&routes[i], &routes[j]);
        if gone.contains(&a.key()) || gone.contains(&b.key()) {
            continue;
        }
        match safe_merge(a, b) {
            Some((keep, drop, hostnames)) => {
                let added: Vec<&String> = hostnames.iter().filter(|h| !keep.hostnames.contains(h)).collect();
                let mut recorded: Vec<String> = keep.merged.as_ref().map(|m| m.1.clone()).unwrap_or_default();
                recorded.extend(added.into_iter().filter(|h| !recorded.contains(h)).cloned().collect::<Vec<_>>());
                plan.changes.push(Change::Patch {
                    path: route_path(keep),
                    body: json!({"metadata": {"annotations": {MERGED_FROM: drop.name, MERGED_HOSTS: recorded.join(",")}}, "spec": {"hostnames": hostnames}}),
                });
                plan.changes.push(Change::Delete { path: route_path(drop) });
                plan.notes.push(format!(
                    "merged {} into {} (same rules, hostnames {}): NGF rejects every tracing policy while two routes share a host and path",
                    drop.key(), keep.key(), hostnames.join(", ")
                ));
                gone.insert(keep.key());
                gone.insert(drop.key());
            }
            None => plan.notes.push(format!(
                "{} and {} share a host and path with different rules: NGF rejects every tracing policy until the team merges them",
                a.key(), b.key()
            )),
        }
    }
    // A dropped route is gone after this round; the kept one stays.
    let dropped: HashSet<String> = plan
        .changes
        .iter()
        .filter_map(|c| match c {
            Change::Delete { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    routes.retain(|r| !dropped.contains(&route_path(r)));

    let desired = desired_policies(&routes, &foreign_targets(input.policies));
    let wanted: HashSet<(String, String)> = desired
        .iter()
        .map(|p| {
            (
                str_of(&p["metadata"]["namespace"]),
                str_of(&p["metadata"]["name"]),
            )
        })
        .collect();
    for p in input.policies.iter().filter(|p| ours(p)) {
        let (ns, name) = (
            str_of(&p["metadata"]["namespace"]),
            str_of(&p["metadata"]["name"]),
        );
        if !wanted.contains(&(ns.clone(), name.clone())) {
            plan.changes.push(Change::Delete {
                path: policy_path(&ns, &name),
            });
        }
    }
    let current: BTreeMap<(String, String), &Value> = input
        .policies
        .iter()
        .filter(|p| ours(p))
        .map(|p| {
            (
                (
                    str_of(&p["metadata"]["namespace"]),
                    str_of(&p["metadata"]["name"]),
                ),
                p,
            )
        })
        .collect();
    for body in desired {
        let key = (
            str_of(&body["metadata"]["namespace"]),
            str_of(&body["metadata"]["name"]),
        );
        if current.get(&key).is_some_and(|p| p["spec"] == body["spec"]) {
            continue;
        }
        plan.changes.push(Change::Apply {
            path: policy_path(&key.0, &key.1),
            body,
        });
    }
    plan
}

// --- ingress-nginx and Traefik --------------------------------------------

/// `v1.12.1` → (1, 12); None when the tag is no version.
pub fn image_version(image: &str) -> Option<(u32, u32)> {
    let tag = image.split('@').next()?.rsplit(':').next()?;
    let mut parts = tag.trim_start_matches('v').split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// The `http {}` lines that make nginx start a trace from its own
/// `$request_id` (32 hex characters, the length of a trace id) when the
/// request carries none, and pass an incoming `traceparent` on unchanged.
pub const NGINX_MAPS: &str = r#"map $request_id $artemis_span_id { "~(?<s>[0-9a-f]{16})$" $s; }
map $http_traceparent $artemis_traceparent {
    ""      "00-${request_id}-${artemis_span_id}-01";
    default $http_traceparent;
}"#;

/// The line for every proxying `location` (nginx does not inherit
/// `proxy_set_header` into a block that sets one of its own).
pub const NGINX_HEADER: &str = "proxy_set_header traceparent $artemis_traceparent;";

/// The same for HAProxy 2.1 and later, in each `frontend` (checked on 2.3.4).
pub const HAPROXY_LINES: &str = r#"http-request set-var(txn.artemis_tid) uuid(4),regsub(-,,g) unless { req.hdr(traceparent) -m found }
http-request set-header traceparent 00-%[var(txn.artemis_tid)]-%[var(txn.artemis_tid),bytes(16,16)]-01 unless { req.hdr(traceparent) -m found }"#;

/// An ingress-nginx controller: its namespace/name, image and the ConfigMap
/// (`namespace`, `name`) its `--configmap` flag names.
#[derive(Debug, PartialEq)]
pub struct IngressNginx {
    pub workload: String,
    pub image: String,
    pub configmap: Option<(String, String)>,
}

/// A plain nginx or HAProxy: it reads its config file once, at start.
#[derive(Debug, PartialEq)]
pub struct FileProxy {
    /// "nginx" or "HAProxy".
    pub kind: &'static str,
    pub workload: String,
    pub image: String,
    /// The ConfigMaps the container mounts, `namespace/name`.
    pub configmaps: Vec<String>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Edges {
    pub ingress: Vec<IngressNginx>,
    pub traefik: Vec<String>,
    pub files: Vec<FileProxy>,
}

impl Edges {
    pub fn is_empty(&self) -> bool {
        self.ingress.is_empty() && self.traefik.is_empty() && self.files.is_empty()
    }

    /// Every ConfigMap the plan reads, `namespace/name`.
    pub fn configmaps(&self) -> BTreeSet<String> {
        let mut out: BTreeSet<String> = self
            .ingress
            .iter()
            .filter_map(|c| c.configmap.as_ref().map(|(ns, n)| format!("{ns}/{n}")))
            .collect();
        out.extend(self.files.iter().flat_map(|f| f.configmaps.iter().cloned()));
        out
    }
}

/// `docker.io/library/nginx:1.27@sha256:..` → `docker.io/library/nginx`.
fn repository(image: &str) -> &str {
    let image = image.split('@').next().unwrap_or_default();
    match image.rsplit_once(':') {
        Some((repo, tag)) if !tag.contains('/') => repo,
        _ => image,
    }
}

/// The proxies a cluster's workloads (Deployments and DaemonSets) run.
pub fn edge_proxies(workloads: &[Value]) -> Edges {
    let mut edges = Edges::default();
    for w in workloads {
        let ns = str_of(&w["metadata"]["namespace"]);
        let name = format!("{ns}/{}", str_of(&w["metadata"]["name"]));
        let pod = &w["spec"]["template"]["spec"];
        // Volume name → ConfigMap, for the plain proxies' config files.
        let volumes: BTreeMap<String, String> = pod["volumes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                let cm = v["configMap"]["name"].as_str()?;
                Some((str_of(&v["name"]), format!("{ns}/{cm}")))
            })
            .collect();
        for c in pod["containers"].as_array().into_iter().flatten() {
            let image = str_of(&c["image"]);
            let repo = repository(&image);
            let last = repo.rsplit('/').next().unwrap_or_default();
            if repo.contains("ingress-nginx/controller") {
                let configmap = c["args"].as_array().into_iter().flatten().find_map(|a| {
                    let value = a.as_str()?.strip_prefix("--configmap=")?;
                    let value = value.replace("$(POD_NAMESPACE)", &ns);
                    let (cns, cname) = value.split_once('/')?;
                    Some((cns.to_string(), cname.to_string()))
                });
                edges.ingress.push(IngressNginx {
                    workload: name.clone(),
                    image,
                    configmap,
                });
            } else if last.contains("traefik") {
                if !edges.traefik.contains(&name) {
                    edges.traefik.push(name.clone());
                }
            } else if let Some(kind) = match last {
                // NGF's data plane image is `.../nginx-gateway-fabric/nginx`.
                "nginx" | "nginx-unprivileged" if !repo.contains("nginx-gateway-fabric") => {
                    Some("nginx")
                }
                "haproxy" => Some("HAProxy"),
                _ => None,
            } {
                let configmaps = c["volumeMounts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|m| volumes.get(m["name"].as_str()?).cloned())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                edges.files.push(FileProxy {
                    kind,
                    workload: name.clone(),
                    image,
                    configmaps,
                });
            }
        }
    }
    edges
}

/// The ConfigMap keys that turn ingress-nginx's built-in OpenTelemetry on.
pub fn ingress_nginx_keys(intake_host: &str) -> [(&'static str, String); 6] {
    [
        ("enable-opentelemetry", "true".into()),
        ("otlp-collector-host", intake_host.into()),
        ("otlp-collector-port", "34317".into()),
        ("opentelemetry-trust-incoming-span", "true".into()),
        ("otel-sampler", "AlwaysOn".into()),
        ("otel-sampler-parent-based", "false".into()),
    ]
}

/// The keys for a controller older than 1.10: no span of its own, only the
/// `traceparent` the backends' spans join.
pub fn ingress_nginx_snippet_keys() -> Vec<(&'static str, String)> {
    vec![
        ("http-snippet", NGINX_MAPS.into()),
        ("location-snippet", NGINX_HEADER.into()),
    ]
}

pub fn plan_edges(
    workloads: &[Value],
    configmaps: &BTreeMap<String, Option<Value>>,
    intake_host: &str,
) -> Plan {
    let mut plan = Plan::default();
    let edges = edge_proxies(workloads);
    for c in edges.ingress {
        let keys: Vec<(&str, String)> = match image_version(&c.image) {
            Some(v) if v >= (1, 10) => ingress_nginx_keys(intake_host).into(),
            Some(_) => ingress_nginx_snippet_keys(),
            None => {
                plan.notes.push(format!(
                    "ingress-nginx {} runs {}: its version is not in the tag, left as it is",
                    c.workload,
                    c.image.split('@').next().unwrap_or_default()
                ));
                continue;
            }
        };
        let Some((ns, name)) = c.configmap else {
            plan.notes
                .push(format!("ingress-nginx {} names no --configmap", c.workload));
            continue;
        };
        let Some(Some(cm)) = configmaps.get(&format!("{ns}/{name}")) else {
            plan.notes.push(format!(
                "ingress-nginx {}: ConfigMap {ns}/{name} does not exist",
                c.workload
            ));
            continue;
        };
        let mut add = serde_json::Map::new();
        for (key, want) in keys {
            match cm["data"][key].as_str() {
                Some(have) if have == want => {}
                // Absent, or an earlier version of these lines.
                None => {
                    add.insert(key.into(), Value::String(want));
                }
                Some(have) if have.contains("$artemis_") => {
                    add.insert(key.into(), Value::String(want));
                }
                Some(have) => plan.notes.push(if have.contains("traceparent") {
                    format!("ingress-nginx {ns}/{name} sets {key} with a traceparent of its own; left as it is")
                } else if key.ends_with("-snippet") {
                    format!("ingress-nginx {ns}/{name} has a {key} of its own; left as it is: add the lines of nginx-snippet to it")
                } else {
                    format!("ingress-nginx {ns}/{name} sets {key}={have}; left as it is")
                }),
            }
        }
        if !add.is_empty() {
            plan.changes.push(Change::Apply {
                path: format!("/api/v1/namespaces/{ns}/configmaps/{name}"),
                body: json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": name, "namespace": ns}, "data": add}),
            });
        }
    }
    for t in edges.traefik {
        plan.notes.push(format!(
            "Traefik {t}: its tracing is a startup flag, so turning it on restarts it; not changed"
        ));
    }
    for f in edges.files {
        // Only the words are looked at; the files (a key or certificate may
        // sit beside the config) are never copied anywhere.
        let texts: Vec<&str> = f
            .configmaps
            .iter()
            .filter_map(|k| configmaps.get(k)?.as_ref())
            .flat_map(|cm| cm["data"].as_object().into_iter().flatten())
            .filter_map(|(_, v)| v.as_str())
            .collect();
        if texts.iter().any(|t| t.contains("traceparent")) {
            continue;
        }
        let image = f.image.split('@').next().unwrap_or_default();
        let snippet = if f.kind == "HAProxy" {
            "haproxy-snippet"
        } else {
            "nginx-snippet"
        };
        if texts.is_empty() {
            plan.notes.push(format!(
                "{} {} ({image}): its config is in the image; add the lines of {snippet} there",
                f.kind, f.workload
            ));
            continue;
        }
        // An nginx that only serves files has no trace to start.
        if f.kind == "nginx" && !texts.iter().any(|t| t.contains("proxy_pass")) {
            continue;
        }
        plan.notes.push(format!(
            "{} {} ({image}) proxies with its config from {}: it reads it only at start, so add the lines of {snippet} there and roll it out; not changed",
            f.kind,
            f.workload,
            f.configmaps.join(", ")
        ));
    }
    plan
}

// --- running it -------------------------------------------------------------

fn str_of(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// What the plan reads of an object: name, namespace, labels and spec.
/// `managedFields` and `status` (a policy's holds a condition per route) are
/// skipped while decoding: on a cluster with hundreds of routes they are most
/// of the bytes, and the controller runs in 192Mi.
#[derive(serde::Deserialize)]
struct Slim {
    #[serde(default)]
    metadata: SlimMeta,
    #[serde(default)]
    spec: Value,
}

#[derive(serde::Deserialize, Default)]
struct SlimMeta {
    #[serde(default)]
    name: String,
    #[serde(default)]
    namespace: String,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
}

/// A list that is empty when the API (a CRD) is not installed.
fn list_or_none(kube: &Kube, path: &str) -> Result<Vec<Value>, String> {
    match kube.list_as::<Slim>(path) {
        Ok(items) => Ok(items
            .into_iter()
            .map(|o| {
                // Ours only: a last-applied-configuration annotation is a
                // copy of the whole object.
                let annotations: BTreeMap<String, String> = o
                    .metadata
                    .annotations
                    .into_iter()
                    .filter(|(k, _)| k.starts_with("artemis.example.com/"))
                    .collect();
                json!({"metadata": {"name": o.metadata.name, "namespace": o.metadata.namespace, "labels": o.metadata.labels, "annotations": annotations}, "spec": o.spec})
            })
            .collect()),
        Err(e) if e.contains("404") => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn round(kube: &Kube, namespace: &str) -> Result<Plan, String> {
    let intake_host = format!("artemis-intake.{namespace}.svc");
    let intake = format!("{intake_host}:34317");
    let classes = list_or_none(kube, &format!("{GW_API}/gatewayclasses"))?;
    let mut plan = Plan::default();
    if !ngf_classes(&classes).is_empty() {
        let mut proxies = BTreeMap::new();
        for (_, proxy) in ngf_classes(&classes) {
            if let Some((ns, name)) = proxy {
                let path =
                    format!("/apis/gateway.nginx.org/v1alpha2/namespaces/{ns}/nginxproxies/{name}");
                proxies.insert(format!("{ns}/{name}"), kube.get(&path)?);
            }
        }
        let gateways = list_or_none(kube, &format!("{GW_API}/gateways"))?;
        let http_routes = list_or_none(kube, &format!("{GW_API}/httproutes"))?;
        let grpc_routes = list_or_none(kube, &format!("{GW_API}/grpcroutes"))?;
        let policies = list_or_none(
            kube,
            "/apis/gateway.nginx.org/v1alpha2/observabilitypolicies",
        )?;
        plan = plan_ngf(&NgfInput {
            classes: &classes,
            gateways: &gateways,
            http_routes: &http_routes,
            grpc_routes: &grpc_routes,
            policies: &policies,
            proxies: &proxies,
            intake: &intake,
        });
    }
    // Only the proxies are kept, a page at a time: a cluster's every
    // Deployment held at once would be most of the controller's memory.
    let mut workloads = Vec::new();
    for path in ["/apis/apps/v1/deployments", "/apis/apps/v1/daemonsets"] {
        kube.list_pages::<Slim>(path, |page| {
            workloads.extend(
                page.into_iter()
                    .map(|o| json!({"metadata": {"name": o.metadata.name, "namespace": o.metadata.namespace}, "spec": o.spec}))
                    .filter(|w| !edge_proxies(std::slice::from_ref(w)).is_empty()),
            )
        })?;
    }
    let mut configmaps = BTreeMap::new();
    for key in edge_proxies(&workloads).configmaps() {
        let (ns, name) = key.split_once('/').unwrap_or_default();
        let cm = kube.get(&format!("/api/v1/namespaces/{ns}/configmaps/{name}"))?;
        configmaps.insert(key, cm);
    }
    let edges = plan_edges(&workloads, &configmaps, &intake_host);
    plan.changes.extend(edges.changes);
    plan.notes.extend(edges.notes);
    Ok(plan)
}

fn apply_path(path: &str) -> String {
    format!("{path}?fieldManager={MANAGER}&force=true")
}

fn carry_out(kube: &Kube, plan: &Plan) -> Vec<String> {
    let mut failed = Vec::new();
    for change in &plan.changes {
        let result = match change {
            Change::Apply { path, body } => {
                kube.patch(&apply_path(path), "application/apply-patch+yaml", body)
            }
            Change::Patch { path, body } => kube.patch(path, MERGE, body),
            Change::Delete { path } => kube.delete(path),
        };
        match result {
            Ok(()) => {
                let (verb, path) = match change {
                    Change::Apply { path, .. } => ("applied", path),
                    Change::Patch { path, .. } => ("patched", path),
                    Change::Delete { path } => ("deleted", path),
                };
                log::info("gateway tracing", &[("did", verb), ("object", path)]);
            }
            Err(e) => {
                log::warn("gateway tracing change failed", &[("err", &e)]);
                failed.push(e);
            }
        }
    }
    failed
}

/// The ConfigMap people (and Artemis Insight) read the state from.
fn report(kube: &Kube, namespace: &str, plan: &Plan, failed: &[String]) {
    let body = json!({"apiVersion": "v1", "kind": "ConfigMap",
    "metadata": {"name": "artemis-gateway-tracing", "namespace": namespace, "labels": {MANAGED_BY: MANAGER}},
    "data": {
        "notes": plan.notes.join("\n"),
        "failed": failed.join("\n"),
        "changes": plan.changes.len().to_string(),
        "nginx-snippet": format!("# http {{}} block\n{NGINX_MAPS}\n\n# every location that proxies\n{NGINX_HEADER}\n"),
        "haproxy-snippet": format!("# each frontend (HAProxy 2.1 and later)\n{HAPROXY_LINES}\n"),
    }});
    let path = apply_path(&format!(
        "/api/v1/namespaces/{namespace}/configmaps/artemis-gateway-tracing"
    ));
    if let Err(e) = kube.patch(&path, "application/apply-patch+yaml", &body) {
        log::warn("writing the gateway tracing state failed", &[("err", &e)]);
    }
}

/// Runs a round a minute, for as long as the controller runs.
pub fn run(kube: Kube, namespace: String) {
    let mut last_notes: Vec<String> = Vec::new();
    loop {
        match round(&kube, &namespace) {
            Ok(plan) => {
                let failed = carry_out(&kube, &plan);
                if plan.notes != last_notes {
                    for n in &plan.notes {
                        log::info("gateway tracing note", &[("note", n)]);
                    }
                }
                if plan.notes != last_notes || !plan.changes.is_empty() || !failed.is_empty() {
                    report(&kube, &namespace, &plan, &failed);
                }
                last_notes = plan.notes;
            }
            Err(e) => log::warn("gateway tracing check failed", &[("err", &e)]),
        }
        std::thread::sleep(INTERVAL);
    }
}

/// `artemis-sensor gateway-plan DIR`: the plan for `kubectl get -o json` dumps
/// in DIR (gatewayclasses, gateways, httproutes, grpcroutes,
/// observabilitypolicies, nginxproxies, workloads, configmaps .json), printed
/// and not applied. For checking a cluster before turning the feature on.
pub fn plan_from_dir(dir: &str) -> Result<String, String> {
    let read = |name: &str| -> Result<Vec<Value>, String> {
        let path = format!("{dir}/{name}.json");
        match std::fs::read(&path) {
            Ok(raw) => {
                let v: Value = serde_json::from_slice(&raw).map_err(|e| format!("{path}: {e}"))?;
                Ok(v["items"].as_array().cloned().unwrap_or_default())
            }
            Err(_) => Ok(Vec::new()),
        }
    };
    let keyed = |items: Vec<Value>| -> BTreeMap<String, Option<Value>> {
        items
            .into_iter()
            .map(|v| {
                (
                    format!(
                        "{}/{}",
                        str_of(&v["metadata"]["namespace"]),
                        str_of(&v["metadata"]["name"])
                    ),
                    Some(v),
                )
            })
            .collect()
    };
    let classes = read("gatewayclasses")?;
    let proxies = keyed(read("nginxproxies")?);
    let mut plan = plan_ngf(&NgfInput {
        classes: &classes,
        gateways: &read("gateways")?,
        http_routes: &read("httproutes")?,
        grpc_routes: &read("grpcroutes")?,
        policies: &read("observabilitypolicies")?,
        proxies: &proxies,
        intake: "artemis-intake.artemis.svc:34317",
    });
    let edges = plan_edges(
        &read("workloads")?,
        &keyed(read("configmaps")?),
        "artemis-intake.artemis.svc",
    );
    plan.changes.extend(edges.changes);
    plan.notes.extend(edges.notes);
    let mut out = String::new();
    for c in &plan.changes {
        out.push_str(&match c {
            Change::Apply { path, .. } => format!("apply  {path}\n"),
            Change::Patch { path, body } => format!("patch  {path} {body}\n"),
            Change::Delete { path } => format!("delete {path}\n"),
        });
    }
    for n in &plan.notes {
        out.push_str(&format!("note   {n}\n"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(ns: &str, name: &str, hosts: &[&str], path: &str, backend: &str) -> Value {
        json!({"metadata": {"namespace": ns, "name": name},
            "spec": {"hostnames": hosts, "parentRefs": [{"group": "gateway.networking.k8s.io", "kind": "Gateway", "name": "gw"}],
                "rules": [{"matches": [{"path": {"type": "PathPrefix", "value": path}}], "backendRefs": [{"name": backend, "port": 80}]}]}})
    }

    fn input_routes() -> Vec<Value> {
        vec![
            route(
                "edge",
                "app-download",
                &["apple.example.co.id"],
                "/app/download",
                "web",
            ),
            route(
                "edge",
                "app-download-shop",
                &["*.example.co.id"],
                "/app/download",
                "web",
            ),
            route(
                "edge",
                "well-known",
                &["apple.example.co.id"],
                "/.well-known",
                "web",
            ),
            route(
                "other",
                "elsewhere",
                &["*.example.co.id"],
                "/app/download",
                "web",
            ),
        ]
    }

    fn classes() -> Vec<Value> {
        vec![
            json!({"metadata": {"name": "nginx"}, "spec": {"controllerName": NGF_CONTROLLER, "parametersRef": {"group": "gateway.nginx.org", "kind": "NginxProxy", "name": "cfg", "namespace": "ngf"}}}),
            json!({"metadata": {"name": "istio"}, "spec": {"controllerName": "istio.io/gateway-controller"}}),
        ]
    }

    fn gateways() -> Vec<Value> {
        vec![
            json!({"metadata": {"namespace": "edge", "name": "gw"}, "spec": {"gatewayClassName": "nginx"}}),
            json!({"metadata": {"namespace": "other", "name": "gw"}, "spec": {"gatewayClassName": "istio"}}),
        ]
    }

    #[test]
    fn wildcards_cover_names_below_them() {
        assert!(hosts_overlap("*.a.co.id", "x.a.co.id"));
        assert!(hosts_overlap("x.y.a.co.id", "*.a.co.id"));
        assert!(hosts_overlap("*", "x.a.co.id"));
        assert!(!hosts_overlap("*.a.co.id", "a.co.id"));
        assert!(!hosts_overlap("*.a.co.id", "x.b.co.id"));
    }

    #[test]
    fn only_routes_of_ngf_gateways_count() {
        let names: BTreeSet<String> = ngf_classes(&classes()).into_iter().map(|c| c.0).collect();
        let gws = class_gateways(&gateways(), &names);
        let routes = routes_on("HTTPRoute", &input_routes(), &gws);
        let keys: Vec<String> = routes.iter().map(|r| r.key()).collect();
        assert_eq!(
            keys,
            [
                "edge/app-download",
                "edge/app-download-shop",
                "edge/well-known"
            ]
        );
    }

    #[test]
    fn identical_overlapping_routes_merge_into_the_exact_host_one() {
        let names: BTreeSet<String> = ["nginx".to_string()].into();
        let gws = class_gateways(&gateways(), &names);
        let routes = routes_on("HTTPRoute", &input_routes(), &gws);
        let pairs = overlaps(&routes);
        assert_eq!(pairs, [(0, 1)]);
        let (keep, drop, hosts) = safe_merge(&routes[0], &routes[1]).unwrap();
        assert_eq!(
            (keep.name.as_str(), drop.name.as_str()),
            ("app-download", "app-download-shop")
        );
        assert_eq!(hosts, ["apple.example.co.id", "*.example.co.id"]);
    }

    #[test]
    fn different_rules_are_never_merged() {
        let items = vec![
            route("edge", "a", &["apple.example.co.id"], "/x", "web"),
            route("edge", "b", &["*.example.co.id"], "/x", "api"),
        ];
        let names: BTreeSet<String> = ["nginx".to_string()].into();
        let routes = routes_on("HTTPRoute", &items, &class_gateways(&gateways(), &names));
        assert_eq!(overlaps(&routes).len(), 1);
        assert!(safe_merge(&routes[0], &routes[1]).is_none());
    }

    #[test]
    fn the_ngf_plan_sets_the_exporter_merges_and_covers_every_route() {
        let proxies: BTreeMap<String, Option<Value>> = [(
            "ngf/cfg".to_string(),
            Some(json!({"spec": {"ipFamily": "dual"}})),
        )]
        .into();
        let mut routes = input_routes();
        for i in 0..20 {
            routes.push(route(
                "edge",
                &format!("r{i:02}"),
                &[&format!("h{i}.example.co.id")],
                "/",
                "web",
            ));
        }
        let foreign = json!({"metadata": {"namespace": "edge", "name": "team"},
            "spec": {"targetRefs": [{"kind": "HTTPRoute", "name": "r00"}]}});
        let stale = json!({"metadata": {"namespace": "edge", "name": "artemis-tracing-9", "labels": {MANAGED_BY: MANAGER}}, "spec": {}});
        let plan = plan_ngf(&NgfInput {
            classes: &classes(),
            gateways: &gateways(),
            http_routes: &routes,
            grpc_routes: &[],
            policies: &[foreign, stale],
            proxies: &proxies,
            intake: "artemis-intake.artemis.svc:34317",
        });
        let Change::Apply { path, body } = &plan.changes[0] else {
            panic!("{:?}", plan.changes[0])
        };
        assert!(path.ends_with("/namespaces/ngf/nginxproxies/cfg"));
        assert_eq!(
            body["spec"]["telemetry"]["exporter"]["endpoint"],
            "artemis-intake.artemis.svc:34317"
        );
        assert!(
            matches!(&plan.changes[1], Change::Patch { path, .. } if path.ends_with("/httproutes/app-download"))
        );
        assert!(
            matches!(&plan.changes[2], Change::Delete { path } if path.ends_with("/httproutes/app-download-shop"))
        );
        assert!(
            matches!(&plan.changes[3], Change::Delete { path } if path.ends_with("/artemis-tracing-9"))
        );
        let targets: Vec<String> = plan
            .changes
            .iter()
            .filter_map(|c| match c {
                Change::Apply { body, .. } if body["kind"] == "ObservabilityPolicy" => Some(body),
                _ => None,
            })
            .flat_map(|b| {
                b["spec"]["targetRefs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| str_of(&t["name"]))
                    .collect::<Vec<_>>()
            })
            .collect();
        // 23 routes on the NGF gateway, less the dropped duplicate and the team's own: 21, in two policies.
        assert_eq!(targets.len(), 21);
        assert!(
            !targets.contains(&"r00".to_string())
                && !targets.contains(&"app-download-shop".to_string())
        );
        assert!(plan
            .notes
            .iter()
            .any(|n| n.starts_with("merged edge/app-download-shop")));
    }

    #[test]
    fn an_exporter_set_elsewhere_is_left_and_unchanged_policies_are_not_reapplied() {
        let proxies: BTreeMap<String, Option<Value>> = [(
            "ngf/cfg".to_string(),
            Some(json!({"spec": {"telemetry": {"exporter": {"endpoint": "otel.team:4317"}}}})),
        )]
        .into();
        let routes = vec![route("edge", "a", &["a.example.co.id"], "/", "web")];
        let names: BTreeSet<String> = ["nginx".to_string()].into();
        let desired = desired_policies(
            &routes_on("HTTPRoute", &routes, &class_gateways(&gateways(), &names)),
            &HashSet::new(),
        );
        let mut current = desired[0].clone();
        current["metadata"]["labels"] = json!({MANAGED_BY: MANAGER});
        let plan = plan_ngf(&NgfInput {
            classes: &classes(),
            gateways: &gateways(),
            http_routes: &routes,
            grpc_routes: &[],
            policies: &[current],
            proxies: &proxies,
            intake: "artemis-intake.artemis.svc:34317",
        });
        assert!(plan.changes.is_empty(), "{:?}", plan.changes);
        assert!(plan.notes[0].contains("otel.team:4317"));
    }

    #[test]
    fn ingress_nginx_gets_only_missing_keys_and_old_ones_are_reported() {
        let ds = |ns: &str, image: &str| {
            json!({"metadata": {"namespace": ns, "name": "ingress-nginx-controller"},
            "spec": {"template": {"spec": {"containers": [{"image": image, "args": ["/nginx-ingress-controller", "--configmap=$(POD_NAMESPACE)/ingress-nginx-controller"]}]}}}})
        };
        let workloads = vec![
            ds(
                "new",
                "registry.k8s.io/ingress-nginx/controller:v1.12.1@sha256:aa",
            ),
            ds(
                "old",
                "registry.k8s.io/ingress-nginx/controller:v1.8.1@sha256:bb",
            ),
            json!({"metadata": {"namespace": "kube-system", "name": "traefik"}, "spec": {"template": {"spec": {"containers": [{"image": "rancher/mirrored-library-traefik:2.10.5"}, {"image": "traefik:v3.1"}]}}}}),
        ];
        let configmaps: BTreeMap<String, Option<Value>> = [
            (
                "new/ingress-nginx-controller".to_string(),
                Some(json!({"data": {"otel-sampler": "TraceIdRatioBased"}})),
            ),
            (
                "old/ingress-nginx-controller".to_string(),
                Some(json!({"data": {"allow-snippet-annotations": "true", "location-snippet": "more_set_headers \"X-Team: a\";"}})),
            ),
        ]
        .into();
        let plan = plan_edges(&workloads, &configmaps, "artemis-intake.artemis.svc");
        assert_eq!(plan.changes.len(), 2);
        let Change::Apply { path, body } = &plan.changes[0] else {
            panic!()
        };
        assert_eq!(
            path,
            "/api/v1/namespaces/new/configmaps/ingress-nginx-controller"
        );
        assert_eq!(body["data"]["enable-opentelemetry"], "true");
        assert_eq!(
            body["data"]["otlp-collector-host"],
            "artemis-intake.artemis.svc"
        );
        assert!(body["data"].get("otel-sampler").is_none());
        // 1.8.1: the snippet, but never over the team's own location-snippet.
        let Change::Apply { path, body } = &plan.changes[1] else {
            panic!()
        };
        assert_eq!(
            path,
            "/api/v1/namespaces/old/configmaps/ingress-nginx-controller"
        );
        assert_eq!(body["data"]["http-snippet"], NGINX_MAPS);
        assert!(body["data"].get("location-snippet").is_none());
        assert!(body["data"].get("allow-snippet-annotations").is_none());
        assert_eq!(plan.notes.len(), 3, "{:?}", plan.notes);
        assert!(plan.notes[0].contains("otel-sampler=TraceIdRatioBased"));
        assert!(plan.notes[1].contains("location-snippet of its own"));
        assert!(plan.notes[2].starts_with("Traefik kube-system/traefik"));
    }

    #[test]
    fn an_earlier_version_of_our_snippet_is_replaced() {
        let workloads = vec![json!({"metadata": {"namespace": "ing", "name": "c"},
            "spec": {"template": {"spec": {"containers": [{"image": "registry.k8s.io/ingress-nginx/controller:v1.9.6", "args": ["--configmap=ing/c"]}]}}}})];
        let configmaps: BTreeMap<String, Option<Value>> = [(
            "ing/c".to_string(),
            Some(json!({"data": {"http-snippet": "map $request_id $artemis_span_id { old }", "location-snippet": NGINX_HEADER}})),
        )]
        .into();
        let plan = plan_edges(&workloads, &configmaps, "x");
        let Change::Apply { body, .. } = &plan.changes[0] else {
            panic!()
        };
        assert_eq!(body["data"].as_object().unwrap().len(), 1);
        assert_eq!(body["data"]["http-snippet"], NGINX_MAPS);
        assert!(plan.notes.is_empty(), "{:?}", plan.notes);
    }

    #[test]
    fn plain_nginx_and_haproxy_that_proxy_are_reported_never_changed() {
        let w = |name: &str, image: &str, cm: &str| {
            json!({"metadata": {"namespace": "edge", "name": name},
            "spec": {"template": {"spec": {
                "volumes": [{"name": "conf", "configMap": {"name": cm}}, {"name": "tmp", "emptyDir": {}}],
                "containers": [{"image": image, "volumeMounts": [{"name": "conf", "mountPath": "/etc/x"}, {"name": "tmp", "mountPath": "/tmp"}]}, {"image": "own/app:1"}]}}}})
        };
        let workloads = vec![
            w("proxy", "nginx:latest", "proxy-conf"),
            w("static", "nginx:1.31.0", "static-conf"),
            w("done", "docker.io/library/nginx:1.27", "done-conf"),
            w("hap", "haproxy:2.3.4-alpine", "hap-conf"),
            w("baked", "haproxy:2.8", "missing"),
            w(
                "ngf",
                "ghcr.io/nginx/nginx-gateway-fabric/nginx:2.6.2",
                "ngf",
            ),
        ];
        let edges = edge_proxies(&workloads);
        assert_eq!(edges.files.len(), 5, "NGF's data plane is no plain nginx");
        assert_eq!(
            edges.files[0].configmaps,
            vec!["edge/proxy-conf".to_string()]
        );
        let cm = |data: Value| Some(json!({ "data": data }));
        let configmaps: BTreeMap<String, Option<Value>> = [
            (
                "edge/proxy-conf".to_string(),
                cm(json!({"nginx.conf": "location / { proxy_pass http://app; }"})),
            ),
            (
                "edge/static-conf".to_string(),
                cm(json!({"nginx.conf": "location / { root /usr/share/nginx/html; }"})),
            ),
            (
                "edge/done-conf".to_string(),
                cm(json!({"nginx.conf": "proxy_pass http://a; proxy_set_header traceparent $x;"})),
            ),
            (
                "edge/hap-conf".to_string(),
                cm(json!({"haproxy.cfg": "frontend fe", "gw.pem": "-----BEGIN PRIVATE KEY-----"})),
            ),
        ]
        .into();
        let plan = plan_edges(&workloads, &configmaps, "x");
        assert!(plan.changes.is_empty());
        assert_eq!(plan.notes.len(), 3, "{:?}", plan.notes);
        assert!(plan.notes[0].starts_with("nginx edge/proxy (nginx:latest) proxies"));
        assert!(plan.notes[0].contains("nginx-snippet"));
        assert!(plan.notes[1].starts_with("HAProxy edge/hap"));
        assert!(plan.notes[1].contains("haproxy-snippet"));
        assert!(plan.notes[2].contains("config is in the image"));
        assert!(plan.notes.iter().all(|n| !n.contains("PRIVATE")));
    }

    #[test]
    fn a_merge_is_undone_when_the_dropped_route_comes_back_different() {
        let mut kept = route(
            "edge",
            "app-download",
            &["apple.example.co.id", "*.example.co.id"],
            "/app/download",
            "web",
        );
        kept["metadata"]["annotations"] =
            json!({MERGED_FROM: "app-download-shop", MERGED_HOSTS: "*.example.co.id"});
        let back = route(
            "edge",
            "app-download-shop",
            &["*.example.co.id"],
            "/app/download",
            "web-v2",
        );
        let proxies: BTreeMap<String, Option<Value>> = [(
            "ngf/cfg".to_string(),
            Some(json!({"spec": {"telemetry": {"exporter": {"endpoint": "i:34317"}}}})),
        )]
        .into();
        let plan = plan_ngf(&NgfInput {
            classes: &classes(),
            gateways: &gateways(),
            http_routes: &[kept.clone(), back],
            grpc_routes: &[],
            policies: &[],
            proxies: &proxies,
            intake: "i:34317",
        });
        let Change::Patch { path, body } = &plan.changes[0] else {
            panic!("{:?}", plan.changes)
        };
        assert!(path.ends_with("/httproutes/app-download"));
        assert_eq!(body["spec"]["hostnames"], json!(["apple.example.co.id"]));
        assert_eq!(body["metadata"]["annotations"][MERGED_FROM], Value::Null);
        assert!(!plan
            .changes
            .iter()
            .any(|c| matches!(c, Change::Delete { .. })));
        // The same route back unchanged is merged again, with the hostnames still recorded.
        let same = route(
            "edge",
            "app-download-shop",
            &["*.example.co.id"],
            "/app/download",
            "web",
        );
        let plan = plan_ngf(&NgfInput {
            classes: &classes(),
            gateways: &gateways(),
            http_routes: &[kept, same],
            grpc_routes: &[],
            policies: &[],
            proxies: &proxies,
            intake: "i:34317",
        });
        let Change::Patch { body, .. } = &plan.changes[0] else {
            panic!("{:?}", plan.changes)
        };
        assert_eq!(
            body["metadata"]["annotations"][MERGED_HOSTS],
            "*.example.co.id"
        );
        assert!(
            matches!(&plan.changes[1], Change::Delete { path } if path.ends_with("/app-download-shop"))
        );
    }

    #[test]
    fn versions_from_image_tags() {
        assert_eq!(
            image_version("registry.k8s.io/ingress-nginx/controller:v1.8.1@sha256:e5"),
            Some((1, 8))
        );
        assert_eq!(image_version("x/controller:v1.12.0"), Some((1, 12)));
        assert_eq!(image_version("x/controller:latest"), None);
    }
}
