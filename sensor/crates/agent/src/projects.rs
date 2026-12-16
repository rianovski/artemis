//! Which project a pod's data belongs to. A cluster may hold several
//! projects, each a set of namespaces. The first that applies wins:
//!
//! 1. the pod's label `artemis.example.com/project`;
//! 2. the namespace's project: its own label `artemis.example.com/project`,
//!    else the namespace an administrator put in a project in Artemis Insight;
//! 3. the agent's default (`ARTEMIS_PROJECT`, the cluster name).
//!
//! Step 2 reaches the agents as one mapping. The cluster agent reports each
//! namespace's label (`artemis_cluster_namespace_pods{project}`), Artemis Insight
//! merges the labels with the administrator's choice (a label wins) and sends
//! the mapping in the controller's answer, and the controller writes it on its
//! own Deployment as `ANNOTATION`. Agents read it from the ReplicaSet with the
//! namespace choice (`crate::system::refresh`), so it needs no new
//! permission, chart upgrade or restart. Until one is read, step 2 is skipped.

use crate::kube::Pod;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::RwLock;

/// The pod and namespace label naming a project.
pub const LABEL: &str = "artemis.example.com/project";
/// The annotation the controller writes on its Deployment.
pub const ANNOTATION: &str = "artemis.example.com/projects";
/// A mapping larger than this is refused (an annotation holds 256 KiB).
const MAX_NAMESPACES: usize = 2000;

/// Namespace → project, as Artemis Insight sends it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Map {
    #[serde(default)]
    pub namespaces: BTreeMap<String, String>,
    #[serde(default)]
    pub revision: i64,
}

/// A Kubernetes label value that is not empty: what a project may be called.
fn label_value(v: &str) -> bool {
    let b = v.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}

impl Map {
    /// A mapping as Artemis Insight sends it, or None when it is not one. Entries
    /// with a name Kubernetes would refuse are dropped.
    pub fn parse(text: &str) -> Option<Map> {
        let mut m: Map = serde_json::from_str(text).ok()?;
        if m.revision < 0 || m.namespaces.len() > MAX_NAMESPACES {
            return None;
        }
        m.namespaces
            .retain(|ns, project| ns.len() <= 63 && label_value(ns) && label_value(project));
        Some(m)
    }
}

static MAP: RwLock<Option<Map>> = RwLock::new(None);

/// Puts a mapping in force. Returns whether it changed anything.
pub fn set(m: Map) -> bool {
    let Ok(mut current) = MAP.write() else {
        return false;
    };
    if current.as_ref() == Some(&m) {
        return false;
    }
    *current = Some(m);
    true
}

/// The revision in force, 0 before any was read.
#[allow(dead_code)]
pub fn revision() -> i64 {
    MAP.read()
        .ok()
        .and_then(|m| m.as_ref().map(|m| m.revision))
        .unwrap_or(0)
}

/// The project a namespace was put in, if any.
pub fn of_namespace(namespace: &str) -> Option<String> {
    MAP.read()
        .ok()?
        .as_ref()?
        .namespaces
        .get(namespace)
        .cloned()
}

/// The rule above, for a pod label (maybe empty), its namespace and the
/// agent's default.
pub fn pick(pod_label: Option<&str>, namespace: &str, default: &str) -> String {
    if let Some(p) = pod_label.filter(|p| !p.is_empty()) {
        return p.to_string();
    }
    of_namespace(namespace).unwrap_or_else(|| default.to_string())
}

/// A pod's project.
pub fn of_pod(pod: &Pod, default: &str) -> String {
    pick(
        pod.labels.get(LABEL).map(String::as_str),
        &pod.namespace,
        default,
    )
}

/// The mapping on a ReplicaSet's annotations.
pub fn of_replicaset(rs: &serde_json::Value) -> Option<Map> {
    rs["metadata"]["annotations"][ANNOTATION]
        .as_str()
        .and_then(Map::parse)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mapping_keeps_only_names_kubernetes_accepts() {
        let m = Map::parse(
            r#"{"namespaces":{"shop":"project-a","Bad_ns!":"x","pay":"","cart":"project_b.1"},"revision":7}"#,
        )
        .unwrap();
        assert_eq!(m.revision, 7);
        assert_eq!(
            m.namespaces.into_iter().collect::<Vec<_>>(),
            vec![
                ("cart".to_string(), "project_b.1".to_string()),
                ("shop".to_string(), "project-a".to_string()),
            ]
        );
        assert!(Map::parse(r#"{"namespaces":{},"revision":-1}"#).is_none());
        assert!(Map::parse("not json").is_none());
    }

    #[test]
    fn a_pod_label_wins_then_the_namespace_then_the_default() {
        // Tests run at once over the one mapping: only namespaces no other
        // test uses, and no reset at the end.
        set(Map {
            namespaces: [("projects-test-ns".to_string(), "project-a".to_string())].into(),
            revision: 1,
        });
        assert_eq!(pick(None, "projects-test-ns", "cluster-a"), "project-a");
        assert_eq!(pick(Some(""), "projects-test-ns", "cluster-a"), "project-a");
        assert_eq!(pick(Some("own"), "projects-test-ns", "cluster-a"), "own");
        assert_eq!(pick(None, "projects-test-other", "cluster-a"), "cluster-a");
    }
}
