//! System namespaces: the cluster's own (Kubernetes, the cloud's node
//! agents), policy engines and security agents (firewall, antivirus, EDR).
//! Nothing about their pods is sent: no container or process metrics, pod
//! tags, logs, profiles, spans, flows they open, object state or events. A
//! workload's own calls to them (DNS, say) still show on the workload's side.
//!
//! `ARTEMIS_SYSTEM_NAMESPACES` replaces the list (comma or `|` separated);
//! `none` sends everything. The default lives in the binary, not the chart,
//! because an automatic update swaps only the image.
//!
//! On top of that list, an administrator chooses per cluster in Artemis Insight
//! which namespaces are sent (all, only some, all but some). The controller
//! writes the choice as an annotation on its own Deployment; Kubernetes copies
//! a Deployment's annotations onto its ReplicaSet without a rollout, and every
//! agent can read ReplicaSets, so the choice reaches the agents with no chart
//! upgrade and no restart (`refresh`, every 30 seconds). Until a choice is
//! read, or when it cannot be, everything not in the system list is sent.
//! A pod-less process (the host's, a VM's) belongs to no namespace and is
//! always kept.

use serde::{Deserialize, Serialize};
use std::sync::{OnceLock, RwLock};

pub const DEFAULT: &str = "kube-system,kube-public,kube-node-lease,\
cortex-xdr,falcon-system,crowdstrike,trendmicro-system,sentinelone,twistlock,prisma-cloud,\
gatekeeper-system,kyverno,falco,calico-system,tigera-operator,calico-apiserver,\
gmp-system,gmp-public,gke-gmp-system,gke-managed-system,gke-managed-cim,\
azure-arc,azure-extensions-usage-system,amazon-guardduty";

static LIST: OnceLock<Vec<String>> = OnceLock::new();

pub fn parse(value: &str) -> Vec<String> {
    if value.trim() == "none" {
        return Vec::new();
    }
    value
        .split([',', '|'])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn namespaces() -> &'static [String] {
    LIST.get_or_init(|| {
        parse(
            &std::env::var("ARTEMIS_SYSTEM_NAMESPACES")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| DEFAULT.to_string()),
        )
    })
}

pub fn is_system(namespace: &str) -> bool {
    namespaces().iter().any(|n| n == namespace)
}

/// The annotation the controller writes on its Deployment.
pub const POLICY_ANNOTATION: &str = "artemis.example.com/namespaces";
/// What the controller's ReplicaSets are labelled with.
pub const CONTROL_SELECTOR: &str = "app.kubernetes.io%2Fname%3Dartemis-control";
/// How often agents read the choice again.
pub const POLICY_REFRESH: std::time::Duration = std::time::Duration::from_secs(30);

/// The namespaces an administrator chose for this cluster.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    pub mode: String,
    #[serde(default)]
    pub namespaces: Vec<String>,
    #[serde(default)]
    pub revision: i64,
}

impl Policy {
    fn permits(&self, namespace: &str) -> bool {
        if namespace.is_empty() {
            return true;
        }
        let chosen = || self.namespaces.iter().any(|n| n == namespace);
        match self.mode.as_str() {
            "include" => chosen(),
            "exclude" => !chosen(),
            _ => true,
        }
    }

    /// A policy as Artemis Insight sends it, or None when it is not one: an
    /// unknown mode, or "include" with nothing chosen, must never stop
    /// everything by accident.
    pub fn parse(text: &str) -> Option<Policy> {
        let mut p: Policy = serde_json::from_str(text).ok()?;
        if !matches!(p.mode.as_str(), "all" | "include" | "exclude") || p.revision < 0 {
            return None;
        }
        p.namespaces.retain(|n| !n.is_empty() && n.len() <= 63);
        p.namespaces.sort();
        p.namespaces.dedup();
        if p.mode == "include" && p.namespaces.is_empty() {
            return None;
        }
        Some(p)
    }
}

static POLICY: RwLock<Option<Policy>> = RwLock::new(None);

/// Whether a namespace's data is sent: not a system namespace and allowed by
/// the cluster's choice. "" (no pod) is always sent.
pub fn sent(namespace: &str) -> bool {
    match POLICY.read() {
        Ok(p) => sent_under(p.as_ref(), namespace),
        Err(_) => !is_system(namespace),
    }
}

fn sent_under(policy: Option<&Policy>, namespace: &str) -> bool {
    !is_system(namespace) && policy.is_none_or(|p| p.permits(namespace))
}

/// Whether a "namespace/pod" name's data is sent.
pub fn sent_pod(name: &str) -> bool {
    name.split_once('/').is_none_or(|(ns, _)| sent(ns))
}

/// The revision of the choice in force, 0 before any was read.
pub fn policy_revision() -> i64 {
    POLICY
        .read()
        .ok()
        .and_then(|p| p.as_ref().map(|p| p.revision))
        .unwrap_or(0)
}

/// Puts a choice in force. Returns whether it changed anything.
pub fn set_policy(p: Policy) -> bool {
    let Ok(mut current) = POLICY.write() else {
        return false;
    };
    if current.as_ref() == Some(&p) {
        return false;
    }
    *current = Some(p);
    true
}

/// The choice on the controller's newest ReplicaSet (highest
/// `deployment.kubernetes.io/revision`): Kubernetes keeps only that one's
/// annotations in step with the Deployment, the older ones keep whatever they
/// were created with. None when the newest carries no choice (a controller
/// older than 0.16.0, or no choice published yet).
pub fn policy_of_replicasets(items: &[serde_json::Value]) -> Option<Policy> {
    newest_replicaset(items)?["metadata"]["annotations"][POLICY_ANNOTATION]
        .as_str()
        .and_then(Policy::parse)
}

/// The ReplicaSet with the highest `deployment.kubernetes.io/revision`.
pub fn newest_replicaset(items: &[serde_json::Value]) -> Option<&serde_json::Value> {
    items.iter().max_by_key(|rs| {
        rs["metadata"]["annotations"]["deployment.kubernetes.io/revision"]
            .as_str()
            .and_then(|r| r.parse::<i64>().ok())
            .unwrap_or(-1)
    })
}

/// Reads the choice, and the namespaces' projects (`crate::projects`), from
/// the controller's ReplicaSets in the agent's own namespace. Nothing found
/// leaves the one in force.
pub fn refresh(kube: &crate::kube::Kube) -> Result<(), String> {
    let namespace =
        std::fs::read_to_string("/var/run/secrets/kubernetes.io/serviceaccount/namespace")
            .map_err(|e| format!("own namespace: {e}"))?;
    let items: Vec<serde_json::Value> = kube.list_as(&format!(
        "/apis/apps/v1/namespaces/{}/replicasets?labelSelector={CONTROL_SELECTOR}",
        namespace.trim()
    ))?;
    if let Some(p) = policy_of_replicasets(&items) {
        let summary = format!(
            "{} {} (revision {})",
            p.mode,
            p.namespaces.len(),
            p.revision
        );
        if set_policy(p) {
            crate::log::info("namespace choice in force", &[("policy", &summary)]);
        }
    }
    if let Some(m) = newest_replicaset(&items).and_then(crate::projects::of_replicaset) {
        let summary = format!("{} (revision {})", m.namespaces.len(), m.revision);
        if crate::projects::set(m) {
            crate::log::info("namespace projects in force", &[("namespaces", &summary)]);
        }
    }
    Ok(())
}

/// Reads the choice once now (so a starting agent does not send what it
/// should not), then every `POLICY_REFRESH` on its own thread.
pub fn follow_policy() {
    let Ok(kube) = crate::kube::Kube::in_cluster() else {
        return;
    };
    if let Err(e) = refresh(&kube) {
        crate::log::warn("reading the namespace choice failed", &[("err", &e)]);
    }
    let _ = std::thread::Builder::new()
        .name("namespace-policy".into())
        .spawn(move || loop {
            std::thread::sleep(POLICY_REFRESH);
            if let Err(e) = refresh(&kube) {
                crate::log::warn("reading the namespace choice failed", &[("err", &e)]);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_covers_the_cluster_and_security_agents() {
        let list = parse(DEFAULT);
        for ns in [
            "kube-system",
            "cortex-xdr",
            "gatekeeper-system",
            "kube-node-lease",
        ] {
            assert!(list.iter().any(|n| n == ns), "{ns}");
        }
        for ns in ["monitoring", "default", "artemis", "demo-app-microsvc"] {
            assert!(!list.iter().any(|n| n == ns), "{ns}");
        }
    }

    #[test]
    fn a_choice_narrows_what_is_sent_and_never_brings_back_system() {
        let include =
            Policy::parse(r#"{"mode":"include","namespaces":["shop","kube-system"],"revision":3}"#)
                .unwrap();
        assert!(include.permits("shop") && !include.permits("api") && include.permits(""));
        let exclude =
            Policy::parse(r#"{"mode":"exclude","namespaces":["shop"],"revision":4}"#).unwrap();
        assert!(!exclude.permits("shop") && exclude.permits("api"));
        assert!(Policy::parse(r#"{"mode":"include","namespaces":[],"revision":1}"#).is_none());
        assert!(Policy::parse(r#"{"mode":"only","namespaces":["a"],"revision":1}"#).is_none());
        assert!(Policy::parse("not json").is_none());
        let p = Some(&include);
        assert!(
            sent_under(p, "shop")
                && !sent_under(p, "api")
                && !sent_under(p, "kube-system")
                && sent_under(p, "")
        );
        assert!(sent_under(None, "api") && !sent_under(None, "kube-system"));
        // The global is left alone: other tests read `sent` in parallel.
        assert!(sent_pod("no-slash"));
    }

    #[test]
    fn the_newest_replicaset_choice_wins() {
        // An older ReplicaSet keeps a higher policy revision it was created
        // with; the Deployment's newest one is what counts.
        let rs = |deploy: &str, rev: i64| {
            serde_json::json!({"metadata": {"annotations": {
            "deployment.kubernetes.io/revision": deploy,
            POLICY_ANNOTATION: format!(r#"{{"mode":"exclude","namespaces":["n{rev}"],"revision":{rev}}}"#)}}})
        };
        let items = vec![rs("4", 999), rs("10", 2), rs("5", 7)];
        assert_eq!(policy_of_replicasets(&items).unwrap().revision, 2);
        let bare = serde_json::json!({"metadata": {"annotations": {"deployment.kubernetes.io/revision": "11"}}});
        assert!(policy_of_replicasets(&[rs("10", 2), bare]).is_none());
        assert!(policy_of_replicasets(&[]).is_none());
    }

    #[test]
    fn none_sends_everything_and_lists_are_trimmed() {
        assert!(parse("none").is_empty());
        assert_eq!(parse(" a | b,,c "), vec!["a", "b", "c"]);
    }
}
