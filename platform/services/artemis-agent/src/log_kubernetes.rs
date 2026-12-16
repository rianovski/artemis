use std::{
    collections::BTreeSet,
    fs::{self, DirEntry, ReadDir},
    io,
    path::{Path, PathBuf},
};

use artemis_config::{KubernetesLogs, kubernetes_name};
use serde::{Deserialize, Serialize};

const MAX_SCAN_ENTRIES: usize = 65_536;

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    pub namespace: String,
    pub pod: String,
    pub uid: String,
    pub container: String,
    pub restart: u32,
}

fn label(name: &str) -> bool {
    name.len() <= 63 && !name.contains('.') && kubernetes_name(name)
}

fn pod_directory(name: &str) -> Option<(&str, &str, &str)> {
    let (namespace, rest) = name.split_once('_')?;
    let (pod, uid) = rest.split_once('_')?;
    (label(namespace) && kubernetes_name(pod) && valid_uid(uid)).then_some((namespace, pod, uid))
}

fn valid_uid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && value.as_bytes()[0].is_ascii_alphanumeric()
}

impl Target {
    pub fn valid(&self, config: &KubernetesLogs) -> bool {
        label(&self.namespace)
            && allowed(config, &self.namespace)
            && kubernetes_name(&self.pod)
            && valid_uid(&self.uid)
            && label(&self.container)
            && self.namespace.len() + self.pod.len() + self.uid.len() + 2 <= 255
    }

    pub fn path(&self, root: &Path) -> PathBuf {
        root.join(format!("{}_{}_{}", self.namespace, self.pod, self.uid))
            .join(&self.container)
            .join(format!("{}.log", self.restart))
    }
}

pub(crate) struct Scan {
    pub tracked: BTreeSet<Target>,
    pub candidates: BTreeSet<Target>,
    pub total: usize,
}

fn allowed(config: &KubernetesLogs, namespace: &str) -> bool {
    config.namespaces.is_empty() || config.namespaces.iter().any(|name| name == namespace)
}

fn read_children(entry: &DirEntry) -> io::Result<Option<ReadDir>> {
    match fs::read_dir(entry.path()) {
        Ok(entries) => Ok(Some(entries)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn inspect(entry: io::Result<DirEntry>, remaining: &mut usize) -> io::Result<DirEntry> {
    *remaining = remaining
        .checked_sub(1)
        .ok_or_else(|| io::Error::other("Kubernetes log discovery entry limit exceeded"))?;
    entry
}

fn restart_number(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".log")?;
    if (stem.len() > 1 && stem.starts_with('0')) || !stem.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    stem.parse().ok()
}

pub(crate) fn scan(config: &KubernetesLogs, tracked: &BTreeSet<Target>) -> io::Result<Scan> {
    if !fs::symlink_metadata(&config.root)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "pod log root is not a directory",
        ));
    }
    let mut remaining = MAX_SCAN_ENTRIES;
    let mut found = Scan {
        tracked: BTreeSet::new(),
        candidates: BTreeSet::new(),
        total: 0,
    };
    for pod_dir in fs::read_dir(&config.root)? {
        let pod_dir = inspect(pod_dir, &mut remaining)?;
        let name = pod_dir.file_name();
        let Some((namespace, pod, uid)) = name.to_str().and_then(pod_directory) else {
            continue;
        };
        if !allowed(config, namespace) || !pod_dir.file_type()?.is_dir() {
            continue;
        }
        let Some(containers) = read_children(&pod_dir)? else {
            continue;
        };
        for container_dir in containers {
            let container_dir = inspect(container_dir, &mut remaining)?;
            let name = container_dir.file_name();
            let Some(container) = name.to_str().filter(|name| label(name)) else {
                continue;
            };
            if !container_dir.file_type()?.is_dir() {
                continue;
            }
            let Some(files) = read_children(&container_dir)? else {
                continue;
            };
            for log in files {
                let log = inspect(log, &mut remaining)?;
                let name = log.file_name();
                let Some(restart) = name.to_str().and_then(restart_number) else {
                    continue;
                };
                if !log.file_type()?.is_file() {
                    continue;
                }
                let target = Target {
                    namespace: namespace.into(),
                    pod: pod.into(),
                    uid: uid.into(),
                    container: container.into(),
                    restart,
                };
                found.total += 1;
                if tracked.contains(&target) {
                    found.tracked.insert(target);
                } else if found.candidates.len() < config.max_files {
                    found.candidates.insert(target);
                } else if found.candidates.last().is_some_and(|last| &target < last) {
                    found.candidates.pop_last();
                    found.candidates.insert(target);
                }
            }
        }
    }
    Ok(found)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn scan_keeps_tracked_targets_and_bounds_new_candidates() {
        let root = std::env::temp_dir().join(format!(
            "artemis-pod-log-discovery-{:016x}",
            fastrand::u64(..)
        ));
        for name in [
            "applications_first_uid/emitter/0.log",
            "applications_first_uid/emitter/1.log",
            "applications_first_uid/emitter/01.log",
            "applications_second_uid/sidecar/0.log",
            "other_hidden_uid/emitter/0.log",
        ] {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        std::os::unix::fs::symlink(
            root.join("other_hidden_uid"),
            root.join("applications_link_uid"),
        )
        .unwrap();
        let config = KubernetesLogs {
            root: root.clone(),
            namespaces: vec!["applications".into()],
            max_files: 1,
            ..KubernetesLogs::default()
        };
        let tracked = Target {
            namespace: "applications".into(),
            pod: "second".into(),
            uid: "uid".into(),
            container: "sidecar".into(),
            restart: 0,
        };
        let found = scan(&config, &BTreeSet::from([tracked.clone()])).unwrap();
        assert_eq!(found.total, 3);
        assert_eq!(found.tracked, BTreeSet::from([tracked]));
        assert_eq!(found.candidates.len(), 1);
        let candidate = found.candidates.first().unwrap();
        assert_eq!(
            candidate.path(&root),
            root.join("applications_first_uid/emitter/0.log")
        );
        assert!(candidate.valid(&config));
        fs::remove_dir_all(root).unwrap();
    }
}
