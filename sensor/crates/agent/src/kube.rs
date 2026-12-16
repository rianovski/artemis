//! The pods on this node, from the Kubernetes API with the agent's service
//! account. The node agent lists only its own node's pods
//! (`fieldSelector=spec.nodeName=…`, served from the API server's cache), so
//! API load does not grow with the size of the cluster.

use crate::export;
use serde_json::value::RawValue;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const SA: &str = "/var/run/secrets/kubernetes.io/serviceaccount";

#[derive(Debug, Clone, Default)]
pub struct Pod {
    pub namespace: String,
    pub name: String,
    pub uid: String,
    /// The UID the kubelet uses for the pod's cgroup; differs from `uid` for
    /// a static pod's mirror.
    pub cgroup_uid: String,
    pub labels: BTreeMap<String, String>,
    pub owners: Vec<(String, String)>,
    /// Container ID (without the runtime prefix) to container name.
    pub containers: BTreeMap<String, String>,
    pub ip: String,
    pub phase: String,
    pub annotations: BTreeMap<String, String>,
    /// Declared container ports.
    pub ports: Vec<u16>,
    /// The containers' exec probe commands (liveness, readiness, startup).
    pub exec_probes: Vec<Vec<String>>,
    /// Container ID to its image reference and image ID (with the digest).
    pub images: BTreeMap<String, (String, String)>,
}

pub struct Kube {
    base: String,
    token: PathBuf,
    agent: ureq::Agent,
}

impl Kube {
    pub fn in_cluster() -> Result<Kube, String> {
        let host =
            std::env::var("KUBERNETES_SERVICE_HOST").map_err(|_| "not running in a cluster")?;
        let port = std::env::var("KUBERNETES_SERVICE_PORT").unwrap_or_else(|_| "443".into());
        let tls = export::tls_config(&export::TlsFiles {
            ca: PathBuf::from(SA).join("ca.crt"),
            cert: None,
            key: None,
        })?;
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host
        };
        Ok(Kube {
            base: format!("https://{host}:{port}"),
            token: PathBuf::from(SA).join("token"),
            agent: export::agent(Arc::clone(&tls), Duration::from_secs(30)),
        })
    }

    /// Every object at a list path (`/api/v1/pods`, `/apis/apps/v1/deployments`),
    /// served from the API server's cache, page by page. Objects stay raw JSON
    /// until the caller parses them, a slice at a time.
    pub fn list(&self, path: &str) -> Result<Vec<Box<RawValue>>, String> {
        self.list_as(path)
    }

    /// Every item of a list, decoded straight from the response into `T`;
    /// fields `T` does not name are skipped rather than held.
    pub fn list_as<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<Vec<T>, String> {
        let mut items = Vec::new();
        self.list_pages(path, |page| items.extend(page))?;
        Ok(items)
    }

    /// A list handed over a page (500 objects) at a time, for callers that
    /// keep only what they derive from each page.
    pub fn list_pages<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        mut each: impl FnMut(Vec<T>),
    ) -> Result<(), String> {
        #[derive(serde::Deserialize)]
        struct Meta {
            #[serde(default, rename = "continue")]
            cont: String,
        }
        #[derive(serde::Deserialize)]
        #[serde(bound = "T: serde::de::DeserializeOwned")]
        struct Page<T> {
            #[serde(default = "Vec::new")]
            items: Vec<T>,
            metadata: Option<Meta>,
        }
        let token = std::fs::read_to_string(&self.token).map_err(|e| e.to_string())?;
        let mut cont = String::new();
        for _ in 0..200 {
            let mut req = self
                .agent
                .get(&format!("{}{path}", self.base))
                .query("limit", "500")
                .set("Authorization", &format!("Bearer {}", token.trim()))
                .set("Accept", "application/json");
            if cont.is_empty() {
                req = req.query("resourceVersion", "0");
            } else {
                req = req.query("continue", &cont);
            }
            let page: Page<T> = req
                .call()
                .map_err(|e| format!("{path}: {e}"))?
                .into_json()
                .map_err(|e| e.to_string())?;
            each(page.items);
            cont = page.metadata.map(|m| m.cont).unwrap_or_default();
            if cont.is_empty() {
                break;
            }
        }
        Ok(())
    }

    fn bearer(&self) -> Result<String, String> {
        let token = std::fs::read_to_string(&self.token).map_err(|e| e.to_string())?;
        Ok(format!("Bearer {}", token.trim()))
    }

    /// The object at an API path, or None when it does not exist.
    pub fn get(&self, path: &str) -> Result<Option<Value>, String> {
        match self
            .agent
            .get(&format!("{}{path}", self.base))
            .set("Authorization", &self.bearer()?)
            .call()
        {
            Ok(response) => response.into_json().map(Some).map_err(|e| e.to_string()),
            Err(ureq::Error::Status(404, _)) => Ok(None),
            Err(e) => Err(format!("GET {path}: {e}")),
        }
    }

    /// Patches the object at an API path; `content_type` names the patch kind
    /// (merge, strategic merge or JSON patch).
    pub fn patch(&self, path: &str, content_type: &str, body: &Value) -> Result<(), String> {
        self.agent
            .request("PATCH", &format!("{}{path}", self.base))
            .set("Authorization", &self.bearer()?)
            .set("Content-Type", content_type)
            .send_json(body.clone())
            .map(|_| ())
            .map_err(|e| format!("PATCH {path}: {e}"))
    }

    /// Deletes the object at an API path. One already gone is not an error.
    pub fn delete(&self, path: &str) -> Result<(), String> {
        match self
            .agent
            .delete(&format!("{}{path}", self.base))
            .set("Authorization", &self.bearer()?)
            .call()
        {
            Ok(_) | Err(ureq::Error::Status(404, _)) => Ok(()),
            Err(e) => Err(format!("DELETE {path}: {e}")),
        }
    }

    /// A Secret, or None when it does not exist.
    pub fn secret(&self, namespace: &str, name: &str) -> Result<Option<Value>, String> {
        let token = std::fs::read_to_string(&self.token).map_err(|e| e.to_string())?;
        let url = format!("{}/api/v1/namespaces/{namespace}/secrets/{name}", self.base);
        match self
            .agent
            .get(&url)
            .set("Authorization", &format!("Bearer {}", token.trim()))
            .call()
        {
            Ok(response) => response.into_json().map(Some).map_err(|e| e.to_string()),
            Err(ureq::Error::Status(404, _)) => Ok(None),
            Err(e) => Err(format!("reading Secret {namespace}/{name}: {e}")),
        }
    }

    /// Creates a Secret or merges `string_data` into the existing one.
    pub fn store_secret(
        &self,
        namespace: &str,
        name: &str,
        string_data: &Value,
        exists: bool,
    ) -> Result<(), String> {
        let token = std::fs::read_to_string(&self.token).map_err(|e| e.to_string())?;
        let bearer = format!("Bearer {}", token.trim());
        let base = format!("{}/api/v1/namespaces/{namespace}/secrets", self.base);
        let result = if exists {
            self.agent
                .request("PATCH", &format!("{base}/{name}"))
                .set("Authorization", &bearer)
                .set("Content-Type", "application/merge-patch+json")
                .send_json(serde_json::json!({"stringData": string_data}))
        } else {
            self.agent
                .post(&base)
                .set("Authorization", &bearer)
                .send_json(serde_json::json!({
                    "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
                    "metadata": {"name": name}, "stringData": string_data,
                }))
        };
        result
            .map(|_| ())
            .map_err(|e| format!("writing Secret {namespace}/{name}: {e}"))
    }

    pub fn pods_on_node(&self, node: &str) -> Result<Vec<Pod>, String> {
        // The token is projected and rotated, so it is read for every call.
        let token = std::fs::read_to_string(&self.token).map_err(|e| e.to_string())?;
        let body: Value = self
            .agent
            .get(&format!("{}/api/v1/pods", self.base))
            .query("fieldSelector", &format!("spec.nodeName={node}"))
            .query("resourceVersion", "0")
            .set("Authorization", &format!("Bearer {}", token.trim()))
            .set("Accept", "application/json")
            .call()
            .map_err(|e| e.to_string())?
            .into_json()
            .map_err(|e| e.to_string())?;
        Ok(body["items"]
            .as_array()
            .map(|items| items.iter().map(parse_pod).collect())
            .unwrap_or_default())
    }
}

fn strings(v: &Value) -> BTreeMap<String, String> {
    v.as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_pod(item: &Value) -> Pod {
    let meta = &item["metadata"];
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let uid = s(&meta["uid"]);
    let annotations = strings(&meta["annotations"]);
    let cgroup_uid = annotations
        .get("kubernetes.io/config.mirror")
        .cloned()
        .unwrap_or_else(|| uid.clone());
    let mut containers = BTreeMap::new();
    let mut images = BTreeMap::new();
    for list in [
        "initContainerStatuses",
        "containerStatuses",
        "ephemeralContainerStatuses",
    ] {
        for c in item["status"][list].as_array().into_iter().flatten() {
            if let Some(id) = c["containerID"]
                .as_str()
                .and_then(|id| id.split_once("://"))
                .map(|(_, id)| id.to_string())
            {
                images.insert(id.clone(), (s(&c["image"]), s(&c["imageID"])));
                containers.insert(id, s(&c["name"]));
            }
        }
    }
    let owners = meta["ownerReferences"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|o| (s(&o["kind"]), s(&o["name"])))
        .collect();
    Pod {
        namespace: s(&meta["namespace"]),
        name: s(&meta["name"]),
        uid,
        cgroup_uid,
        labels: strings(&meta["labels"]),
        owners,
        containers,
        ip: s(&item["status"]["podIP"]),
        phase: s(&item["status"]["phase"]),
        annotations,
        ports: item["spec"]["containers"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|c| {
                c["ports"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|p| p["containerPort"].as_u64())
                    .map(|p| p as u16)
            })
            .collect(),
        images,
        exec_probes: item["spec"]["containers"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|c| {
                ["livenessProbe", "readinessProbe", "startupProbe"]
                    .iter()
                    .filter_map(|k| c[*k]["exec"]["command"].as_array())
                    .map(|cmd| cmd.iter().map(&s).collect::<Vec<_>>())
                    .filter(|cmd| !cmd.is_empty())
                    .collect::<Vec<_>>()
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pod_keeps_its_containers_owner_and_mirror_uid() {
        let v: Value = serde_json::json!({
            "metadata": {"namespace": "app", "name": "api-1", "uid": "u-1",
                "labels": {"app.kubernetes.io/name": "api"},
                "annotations": {"kubernetes.io/config.mirror": "hash-1"},
                "ownerReferences": [{"kind": "ReplicaSet", "name": "api-7d"}]},
            "status": {"containerStatuses": [{"name": "app", "containerID": "containerd://abc"}],
                       "initContainerStatuses": [{"name": "init", "containerID": "containerd://def"}]}
        });
        let p = parse_pod(&v);
        assert_eq!(
            (p.namespace.as_str(), p.name.as_str(), p.cgroup_uid.as_str()),
            ("app", "api-1", "hash-1")
        );
        assert_eq!(p.containers.get("abc").map(String::as_str), Some("app"));
        assert_eq!(p.containers.get("def").map(String::as_str), Some("init"));
        assert_eq!(
            p.owners,
            vec![("ReplicaSet".to_string(), "api-7d".to_string())]
        );
    }
}
