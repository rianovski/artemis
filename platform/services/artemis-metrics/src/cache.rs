use axum::body::Bytes;
use serde::Deserialize;
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub enabled: bool,
    pub max_bytes: usize,
    pub max_tenant_bytes: usize,
    pub max_entries: usize,
    pub max_tenant_entries: usize,
    pub max_entry_bytes: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            enabled: true,
            max_bytes: 8_388_608,
            max_tenant_bytes: 2_097_152,
            max_entries: 64,
            max_tenant_entries: 16,
            max_entry_bytes: 1_048_576,
        }
    }
}
impl Limits {
    pub fn valid(&self) -> bool {
        (1024..=33_554_432).contains(&self.max_bytes)
            && (1024..=self.max_bytes).contains(&self.max_tenant_bytes)
            && (1..=1024).contains(&self.max_entries)
            && (1..=self.max_entries).contains(&self.max_tenant_entries)
            && (1..=self.max_tenant_bytes).contains(&self.max_entry_bytes)
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    tenant: String,
    path: String,
    params: Vec<(String, String)>,
}
impl Key {
    pub fn new(tenant: &str, path: &str, params: &[(String, String)]) -> Option<Self> {
        if path == "/api/v1/query" && !params.iter().any(|(name, _)| name == "time") {
            return None;
        }
        let mut params = params.to_vec();
        params.sort_unstable();
        Some(Self {
            tenant: tenant.into(),
            path: path.into(),
            params,
        })
    }
    fn charge(&self) -> usize {
        1024 + 2
            * (self.tenant.len()
                + self.path.len()
                + self
                    .params
                    .iter()
                    .map(|(name, value)| name.len() + value.len() + 64)
                    .sum::<usize>())
    }
}

struct Entry {
    payload: Bytes,
    charge: usize,
}
pub struct Cache {
    limits: Limits,
    generation: Option<u64>,
    entries: BTreeMap<Key, Entry>,
    fifo: VecDeque<Key>,
    bytes: usize,
    tenants: BTreeMap<String, (usize, usize)>,
}
impl Cache {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            generation: None,
            entries: BTreeMap::new(),
            fifo: VecDeque::new(),
            bytes: 0,
            tenants: BTreeMap::new(),
        }
    }
    fn synchronize(&mut self, generation: u64) {
        if self.generation != Some(generation) {
            self.entries.clear();
            self.fifo.clear();
            self.bytes = 0;
            self.tenants.clear();
            self.generation = Some(generation);
        }
    }
    pub fn get(&mut self, generation: u64, key: &Key) -> Option<Bytes> {
        self.synchronize(generation);
        if !self.limits.enabled {
            return None;
        }
        self.entries.get(key).map(|entry| entry.payload.clone())
    }
    fn remove_oldest(&mut self, tenant: Option<&str>) -> bool {
        let Some(index) = self
            .fifo
            .iter()
            .position(|key| tenant.is_none_or(|tenant| key.tenant == tenant))
        else {
            return false;
        };
        let key = self.fifo.remove(index).expect("existing FIFO entry");
        if let Some(entry) = self.entries.remove(&key) {
            self.bytes -= entry.charge;
            let (count, bytes) = self
                .tenants
                .get_mut(&key.tenant)
                .expect("cached tenant accounting");
            *count -= 1;
            *bytes -= entry.charge;
            if *count == 0 {
                self.tenants.remove(&key.tenant);
            }
        }
        true
    }
    pub fn insert(&mut self, generation: u64, key: Key, payload: Bytes) {
        self.synchronize(generation);
        let charge = key.charge() + payload.len();
        if !self.limits.enabled
            || payload.len() > self.limits.max_entry_bytes
            || charge > self.limits.max_tenant_bytes
            || self.entries.contains_key(&key)
        {
            return;
        }
        while self.tenants.get(&key.tenant).is_some_and(|(count, bytes)| {
            *count >= self.limits.max_tenant_entries
                || *bytes + charge > self.limits.max_tenant_bytes
        }) {
            if !self.remove_oldest(Some(&key.tenant)) {
                return;
            }
        }
        while self.entries.len() >= self.limits.max_entries
            || self.bytes + charge > self.limits.max_bytes
        {
            if !self.remove_oldest(None) {
                return;
            }
        }
        let accounting = self.tenants.entry(key.tenant.clone()).or_default();
        accounting.0 += 1;
        accounting.1 += charge;
        self.bytes += charge;
        self.fifo.push_back(key.clone());
        self.entries.insert(key, Entry { payload, charge });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tenant_keys_generation_and_dynamic_time_do_not_leak_stale_results() {
        let params = vec![("query".into(), "up".into()), ("time".into(), "1".into())];
        let a = Key::new("a", "/api/v1/query", &params).unwrap();
        let b = Key::new("b", "/api/v1/query", &params).unwrap();
        let mut cache = Cache::new(Limits::default());
        cache.insert(1, a.clone(), Bytes::from_static(b"alpha"));
        assert_eq!(cache.get(1, &a).unwrap(), "alpha");
        assert!(cache.get(1, &b).is_none());
        assert!(cache.get(2, &a).is_none());
        assert!(Key::new("a", "/api/v1/query", &[("query".into(), "up".into())]).is_none());
    }
    #[test]
    fn per_tenant_and_global_fifo_limits_release_accounting() {
        let mut cache = Cache::new(Limits {
            max_entries: 3,
            max_tenant_entries: 1,
            ..Limits::default()
        });
        let a = Key::new("a", "/api/v1/labels", &[]).unwrap();
        let a2 = Key::new("a", "/api/v1/metadata", &[]).unwrap();
        let b = Key::new("b", "/api/v1/labels", &[]).unwrap();
        cache.insert(1, b.clone(), Bytes::from_static(b"b"));
        cache.insert(1, a.clone(), Bytes::from_static(b"old"));
        cache.insert(1, a2.clone(), Bytes::from_static(b"new"));
        assert!(cache.get(1, &a).is_none());
        assert!(cache.get(1, &b).is_some());
        assert_eq!(cache.get(1, &a2).unwrap(), "new");
        for tenant in ["c", "d"] {
            cache.insert(
                1,
                Key::new(tenant, "/api/v1/labels", &[]).unwrap(),
                Bytes::from_static(b"x"),
            );
        }
        assert!(cache.get(1, &b).is_none());
        assert_eq!(cache.entries.len(), 3);
        assert_eq!(
            cache.bytes,
            cache
                .entries
                .iter()
                .map(|(key, entry)| key.charge() + entry.payload.len())
                .sum::<usize>()
        );
        cache.synchronize(2);
        assert!(cache.tenants.is_empty());
        assert_eq!(cache.bytes, 0);
    }
    #[test]
    fn disabled_oversized_and_byte_pressure_stay_bounded() {
        let key = Key::new("a", "/api/v1/labels", &[]).unwrap();
        let mut cache = Cache::new(Limits {
            max_bytes: 4096,
            max_tenant_bytes: 4096,
            max_entry_bytes: 2000,
            ..Limits::default()
        });
        cache.insert(0, key.clone(), Bytes::from(vec![0; 2001]));
        assert!(cache.get(0, &key).is_none());
        cache.insert(0, key.clone(), Bytes::from(vec![0; 1800]));
        cache.insert(
            0,
            Key::new("b", "/api/v1/labels", &[]).unwrap(),
            Bytes::from(vec![0; 1800]),
        );
        assert!(cache.get(0, &key).is_none());
        assert!(cache.bytes <= 4096);
        let mut disabled = Cache::new(Limits {
            enabled: false,
            ..Limits::default()
        });
        disabled.insert(0, key.clone(), Bytes::from_static(b"x"));
        assert!(disabled.get(0, &key).is_none());
    }
}
