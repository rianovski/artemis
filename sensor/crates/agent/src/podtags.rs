//! `artemis_pod_tags` and `artemis_pod_owner`: which project (`crate::projects`),
//! env, service and version each pod belongs to, and its owner workload. The same rules as
//! today's agent (kube-state-metrics plus Alloy relabelling): the
//! `artemis.example.com/*` labels win, then `app.kubernetes.io/*`, then the
//! agent's defaults.

use crate::kube::Pod;
use crate::labels;
use crate::model::Out;

pub struct Defaults {
    pub project: String,
    pub env: String,
}

fn first(pod: &Pod, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| pod.labels.get(*k).filter(|v| !v.is_empty()))
        .cloned()
        .unwrap_or_default()
}

pub fn collect(pods: &[Pod], d: &Defaults, out: &mut Out) {
    for pod in pods {
        let project = crate::projects::of_pod(pod, &d.project);
        let env = first(pod, &["artemis.example.com/env"]);
        out.gauge(
            "artemis_pod_tags",
            labels!(
                "component" => "pod-tags",
                "namespace" => pod.namespace,
                "pod" => pod.name,
                "project" => project,
                "env" => if env.is_empty() { d.env.clone() } else { env },
                "service" => service_name(pod, ""),
                "version" => first(pod, &["artemis.example.com/version", "app.kubernetes.io/version"]),
            ),
            1.0,
        );
        if pod.owners.is_empty() {
            out.gauge(
                "artemis_pod_owner",
                labels!("component" => "pod-tags", "namespace" => pod.namespace, "pod" => pod.name),
                1.0,
            );
        }
        for (kind, name) in &pod.owners {
            out.gauge(
                "artemis_pod_owner",
                labels!("component" => "pod-tags", "namespace" => pod.namespace, "pod" => pod.name, "owner_kind" => kind, "owner_name" => name),
                1.0,
            );
        }
    }
}

/// `artemis_service_backend`: which application each Kubernetes Service of
/// this node's pods leads to. The agent names a call to a Service's address by
/// the Service ("orders-api"), the application calls itself "orders"; this is
/// how the hub joins the two. `backends` is `flows::IpMap::backends`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn service_backends(
    pods: &[Pod],
    backends: &std::collections::HashMap<String, Vec<String>>,
    d: &Defaults,
    out: &mut Out,
) {
    let mut seen = std::collections::BTreeSet::new();
    for pod in pods {
        let Some(services) = backends.get(&format!("{}/{}", pod.namespace, pod.name)) else {
            continue;
        };
        let project = crate::projects::of_pod(pod, &d.project);
        let app = service_name(pod, "");
        for k8s in services {
            if !seen.insert((
                pod.namespace.clone(),
                k8s.clone(),
                app.clone(),
                project.clone(),
            )) {
                continue;
            }
            out.gauge(
                "artemis_service_backend",
                labels!(
                    "component" => "pod-tags",
                    "namespace" => pod.namespace,
                    "k8s_service" => k8s,
                    "service" => app,
                    "project" => project,
                ),
                1.0,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artemis_labels_win_and_defaults_fill_the_rest() {
        let mut pod = Pod {
            namespace: "app".into(),
            name: "api-1".into(),
            ..Default::default()
        };
        pod.labels
            .insert("app.kubernetes.io/name".into(), "api".into());
        pod.labels
            .insert("artemis.example.com/service".into(), "orders".into());
        pod.labels
            .insert("app.kubernetes.io/version".into(), "1.2".into());
        let mut out = Out::default();
        collect(
            &[pod],
            &Defaults {
                project: "p".into(),
                env: "e".into(),
            },
            &mut out,
        );
        let (l, _) = &out.families["artemis_pod_tags"].points[0];
        let get = |k: &str| l.iter().find(|(n, _)| *n == k).map(|(_, v)| v.as_str());
        assert_eq!(
            (get("service"), get("version"), get("project"), get("env")),
            (Some("orders"), Some("1.2"), Some("p"), Some("e"))
        );
        assert_eq!(out.families["artemis_pod_owner"].points.len(), 1);
    }

    #[test]
    fn a_service_backend_names_the_application_once() {
        let mut pod = Pod {
            namespace: "app".into(),
            name: "orders-6d4f9c8b7-x2k9p".into(),
            ..Default::default()
        };
        pod.owners
            .push(("ReplicaSet".into(), "orders-6d4f9c8b7".into()));
        let other = Pod {
            name: "orders-6d4f9c8b7-zzzzz".into(),
            ..pod.clone()
        };
        let mut backends = std::collections::HashMap::new();
        for p in [&pod, &other] {
            backends.insert(
                format!("app/{}", p.name),
                vec!["orders-api".to_string(), "orders-headless".to_string()],
            );
        }
        let mut out = Out::default();
        service_backends(
            &[pod, other],
            &backends,
            &Defaults {
                project: "p".into(),
                env: "e".into(),
            },
            &mut out,
        );
        let points = &out.families["artemis_service_backend"].points;
        assert_eq!(points.len(), 2, "one per Service, not per pod");
        let (l, _) = &points[0];
        let get = |k: &str| l.iter().find(|(n, _)| *n == k).map(|(_, v)| v.as_str());
        assert_eq!(
            (get("k8s_service"), get("service"), get("project")),
            (Some("orders-api"), Some("orders"), Some("p"))
        );
    }
}

/// The service a pod's telemetry belongs to, the same rule Beyla and today's
/// agent use: the Artemis service label, the owner workload (a ReplicaSet
/// without its hash, a StatefulSet, DaemonSet or Job), `app.kubernetes.io/name`,
/// then the container name. The workload comes before that label because a
/// shared Helm chart gives every workload it installs the same one.
pub fn service_name(pod: &Pod, container: &str) -> String {
    let chosen = first(pod, &["artemis.example.com/service"]);
    if !chosen.is_empty() {
        return chosen;
    }
    for (kind, name) in &pod.owners {
        match kind.as_str() {
            "ReplicaSet" => {
                if let Some((base, hash)) = name.rsplit_once('-') {
                    if (5..=10).contains(&hash.len())
                        && hash
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                    {
                        return base.to_string();
                    }
                }
            }
            "StatefulSet" | "DaemonSet" | "Job" => return name.clone(),
            _ => {}
        }
    }
    let labelled = first(pod, &["app.kubernetes.io/name"]);
    if !labelled.is_empty() {
        return labelled;
    }
    container.to_string()
}

#[cfg(test)]
mod service_tests {
    use super::*;

    #[test]
    fn service_name_falls_back_through_owner_to_container() {
        let mut pod = Pod {
            owners: vec![("ReplicaSet".into(), "orders-66676bcc6b".into())],
            ..Default::default()
        };
        assert_eq!(service_name(&pod, "app"), "orders");
        pod.owners = vec![("Node".into(), "n1".into())];
        assert_eq!(service_name(&pod, "app"), "app");
        pod.labels
            .insert("app.kubernetes.io/name".into(), "api".into());
        assert_eq!(service_name(&pod, "app"), "api");
        // A label a shared chart gives every workload does not name the service.
        pod.owners = vec![("ReplicaSet".into(), "orders-66676bcc6b".into())];
        assert_eq!(service_name(&pod, "app"), "orders");
        pod.labels
            .insert("artemis.example.com/service".into(), "billing".into());
        assert_eq!(service_name(&pod, "app"), "billing");
    }
}
