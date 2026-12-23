//! Settings an operator changes while a service runs (retention and the disk
//! guard), kept next to the data so they outlive a restart and win over the
//! values the config file starts with.

use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use serde::{Deserialize, Serialize};

use crate::StorageError;

const FILE: &str = "settings.json";
const HOUR_NS: i128 = 3_600_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// How long data is kept, in seconds.
    pub retention_secs: u64,
    /// Dropping the oldest data early when the disk fills; none keeps data
    /// for the whole retention whatever the disk.
    #[serde(default)]
    pub disk_guard: Option<DiskGuard>,
    /// Past an age, keeping only the traces worth it; none keeps every one
    /// for the whole retention. Only the trace store has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thin: Option<Thin>,
}

/// Traces older than `after_secs` stay only if they failed, were slow for
/// their endpoint (and took `slow_ms` or more), are an example of one, or
/// fall in the sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Thin {
    pub after_secs: u64,
    pub slow_ms: u64,
    pub sample_ppm: u32,
}

/// Above `high_pct` of the filesystem in use, the oldest data is dropped
/// until use is at most `low_pct` (or only the last hour is left).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiskGuard {
    pub high_pct: u8,
    pub low_pct: u8,
}

impl Settings {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(60..=31_536_000).contains(&self.retention_secs) {
            return Err("retention_secs must be 60..=31536000");
        }
        if let Some(guard) = self.disk_guard
            && !(1 <= guard.low_pct && guard.low_pct < guard.high_pct && guard.high_pct <= 99)
        {
            return Err("disk guard needs 1 <= low_pct < high_pct <= 99");
        }
        if let Some(thin) = self.thin
            && !((86_400..self.retention_secs).contains(&thin.after_secs)
                && (1..=3_600_000).contains(&thin.slow_ms)
                && thin.sample_ppm <= 1_000_000)
        {
            return Err(
                "thin needs 86400 <= after_secs < retention_secs, slow_ms 1..=3600000 \
                 and sample_ppm <= 1000000",
            );
        }
        Ok(())
    }

    /// The settings saved in `dir`, if any were.
    pub fn load(dir: &Path) -> Result<Option<Self>, StorageError> {
        let bytes = match fs::read(dir.join(FILE)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let settings: Self =
            serde_json::from_slice(&bytes).map_err(|_| StorageError::Corrupt("settings file"))?;
        settings
            .validate()
            .map_err(|_| StorageError::Corrupt("settings file"))?;
        Ok(Some(settings))
    }

    /// Saves the settings in `dir`: written to a temporary file, synced and
    /// renamed over the old one, so a crash leaves the old or the new.
    pub fn save(&self, dir: &Path) -> Result<(), StorageError> {
        self.validate().map_err(StorageError::Limit)?;
        let temporary = dir.join(format!("{FILE}.tmp"));
        let mut file = File::create(&temporary)?;
        file.write_all(&serde_json::to_vec_pretty(self).expect("settings json"))?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, dir.join(FILE))?;
        File::open(dir)?.sync_all()?;
        Ok(())
    }
}

/// The share of the filesystem holding `path` that is in use, in percent,
/// counting what only root may still write as used (as `df` does).
pub fn disk_used_pct(path: &Path) -> std::io::Result<f64> {
    let stat = rustix::fs::statvfs(path)?;
    let total = stat.f_blocks as f64;
    if total == 0.0 {
        return Ok(0.0);
    }
    let available = stat.f_bavail as f64;
    let free = stat.f_bfree as f64;
    let used = total - free;
    Ok(100.0 * used / (used + available))
}

/// Applies the disk guard: while `used()` is at least the high mark, raises
/// the retention floor from `floor` (nanoseconds) by steps through `raise`
/// until use is at most the low mark, never past an hour before `now`.
/// Returns the floor it left, or none when the disk was below the high mark.
pub fn guard_floor<E>(
    guard: DiskGuard,
    (floor, now): (i128, i128),
    mut used: impl FnMut() -> std::io::Result<f64>,
    mut raise: impl FnMut(i128) -> Result<(), E>,
) -> Result<Option<i128>, GuardError<E>> {
    let mut percent = used().map_err(GuardError::Io)?;
    if percent < f64::from(guard.high_pct) {
        return Ok(None);
    }
    let ceiling = now - HOUR_NS;
    let step = ((ceiling - floor) / 48).max(HOUR_NS);
    let mut floor = floor;
    while percent > f64::from(guard.low_pct) && floor < ceiling {
        floor = (floor + step).min(ceiling);
        raise(floor).map_err(GuardError::Raise)?;
        percent = used().map_err(GuardError::Io)?;
    }
    Ok(Some(floor))
}

/// A service's settings while it runs: what it was started with or last
/// saved, who may change them, and what the disk guard last did.
pub struct Runtime {
    dir: PathBuf,
    current: Mutex<Settings>,
    /// SHA-256 of the admin token; without one the settings are read-only.
    admin: Option<[u8; 32]>,
    disk_used_bits: AtomicU64,
    guard_raises: AtomicU64,
    /// Request, maintenance and process counters for `/metrics`.
    pub ops: crate::ops::Ops,
}

/// What a request to the snapshot admin API asks for.
#[derive(Clone, Copy, Debug)]
pub enum SnapshotCall<'a> {
    List,
    Create,
    Delete(&'a str),
}

impl<'a> SnapshotCall<'a> {
    /// The call for an HTTP method on `/snapshots` (`name` none) or
    /// `/snapshots/<name>`; none when the method does not apply.
    pub fn of(method: &str, name: Option<&'a str>) -> Option<Self> {
        match (method, name) {
            ("GET", None) => Some(Self::List),
            ("POST", None) => Some(Self::Create),
            ("DELETE", Some(name)) => Some(Self::Delete(name)),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum UpdateError {
    /// No admin token is configured, or the request did not carry it.
    Forbidden,
    Invalid(&'static str),
    Storage,
}

impl Runtime {
    /// Settings saved in `dir`, else a retention of `retention_secs` and no
    /// disk guard.
    pub fn open(
        dir: &Path,
        retention_secs: u64,
        admin: Option<[u8; 32]>,
    ) -> Result<Self, StorageError> {
        let current = Settings::load(dir)?.unwrap_or(Settings {
            retention_secs,
            disk_guard: None,
            thin: None,
        });
        Ok(Self {
            dir: dir.to_path_buf(),
            current: Mutex::new(current),
            admin,
            disk_used_bits: AtomicU64::new(f64::NAN.to_bits()),
            guard_raises: AtomicU64::new(0),
            ops: crate::ops::Ops::default(),
        })
    }

    pub fn get(&self) -> Settings {
        *self
            .current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether `authorization` (an `Authorization` header) carries the admin
    /// token. Without an admin token configured nothing does.
    pub fn authorized(&self, authorization: Option<&str>) -> bool {
        let Some(verifier) = self.admin else {
            return false;
        };
        authorization
            .and_then(artemis_auth::bearer)
            .and_then(|token| artemis_auth::hash_token(token.as_bytes()))
            .is_some_and(|digest| artemis_auth::matches(&verifier, &digest))
    }

    /// Answers the snapshot admin API for the `kind` store: `GET /snapshots`
    /// lists them, `POST /snapshots` takes one (admin token), `DELETE
    /// /snapshots/<name>` deletes one (admin token). `capture` adds the
    /// store's files with its write lock held; it is called only for a
    /// POST. Returns the HTTP status and a JSON body. Blocking: call it off
    /// the async runtime.
    pub fn snapshots<E: std::fmt::Display>(
        &self,
        kind: &str,
        call: SnapshotCall<'_>,
        authorization: Option<&str>,
        capture: impl FnOnce(&mut crate::snapshot::Snapshot) -> Result<(), E>,
    ) -> (u16, String) {
        use crate::snapshot;
        let error = |status: u16, message: &str| {
            (
                status,
                serde_json::json!({"status": "error", "error": message}).to_string(),
            )
        };
        match call {
            SnapshotCall::List => match snapshot::list(&self.dir) {
                Ok(list) => (
                    200,
                    serde_json::json!({"status": "success", "data": list}).to_string(),
                ),
                Err(_) => error(500, "could not list snapshots"),
            },
            _ if !self.authorized(authorization) => error(403, "the admin token is required"),
            SnapshotCall::Delete(name) => match snapshot::delete(&self.dir, name) {
                Ok(true) => (200, serde_json::json!({"status": "success"}).to_string()),
                Ok(false) => error(404, "no such snapshot"),
                Err(_) => error(500, "could not delete the snapshot"),
            },
            SnapshotCall::Create => {
                let result = (|| {
                    let _ = snapshot::remove_partial(&self.dir);
                    let mut taken = snapshot::Snapshot::begin(&self.dir, kind)
                        .map_err(|error| error.to_string())?;
                    capture(&mut taken).map_err(|error| error.to_string())?;
                    if self.dir.join(FILE).try_exists().unwrap_or(false) {
                        let bytes =
                            serde_json::to_vec(&self.get()).map_err(|error| error.to_string())?;
                        taken
                            .write(FILE, &bytes)
                            .map_err(|error| error.to_string())?;
                    }
                    taken.finish().map_err(|error| error.to_string())
                })();
                self.ops.snapshot_done(result.is_ok());
                match result {
                    Ok(manifest) => (
                        200,
                        serde_json::json!({"status": "success", "data": manifest}).to_string(),
                    ),
                    Err(message) => {
                        let _ = snapshot::remove_partial(&self.dir);
                        error(500, &format!("snapshot failed: {message}"))
                    }
                }
            }
        }
    }

    /// Replaces the settings with `body` (JSON) for a request whose
    /// `Authorization` header is `authorization`, saving them first.
    pub fn update(
        &self,
        authorization: Option<&str>,
        body: &[u8],
    ) -> Result<Settings, UpdateError> {
        let verifier = self.admin.ok_or(UpdateError::Forbidden)?;
        let digest = authorization
            .and_then(artemis_auth::bearer)
            .and_then(|token| artemis_auth::hash_token(token.as_bytes()))
            .ok_or(UpdateError::Forbidden)?;
        if !artemis_auth::matches(&verifier, &digest) {
            return Err(UpdateError::Forbidden);
        }
        let settings: Settings =
            serde_json::from_slice(body).map_err(|_| UpdateError::Invalid("settings JSON"))?;
        settings.validate().map_err(UpdateError::Invalid)?;
        let mut current = self
            .current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        settings.save(&self.dir).map_err(|_| UpdateError::Storage)?;
        *current = settings;
        Ok(settings)
    }

    /// The retention floor at `now` (nanoseconds since the epoch).
    pub fn floor_ns(&self, now: i128) -> i128 {
        now - i128::from(self.get().retention_secs) * 1_000_000_000
    }

    /// Runs the disk guard over the data directory with the floor at
    /// `floor` (nanoseconds), raising it through `raise`. Returns the floor
    /// it left when it raised it.
    pub fn guard<E>(
        &self,
        (floor, now): (i128, i128),
        raise: impl FnMut(i128) -> Result<(), E>,
    ) -> Result<Option<i128>, GuardError<E>> {
        let used = || {
            let percent = disk_used_pct(&self.dir)?;
            self.disk_used_bits
                .store(percent.to_bits(), Ordering::Relaxed);
            Ok(percent)
        };
        let Some(guard) = self.get().disk_guard else {
            used().map_err(GuardError::Io)?;
            return Ok(None);
        };
        let raised = guard_floor(guard, (floor, now), used, raise)?;
        if raised.is_some() {
            self.guard_raises.fetch_add(1, Ordering::Relaxed);
        }
        // Stuck: the guard raised the floor as far as it may (an hour before
        // now) and the disk is still above the low mark.
        let last = f64::from_bits(self.disk_used_bits.load(Ordering::Relaxed));
        self.ops
            .set_guard_stuck(raised.is_some() && last > f64::from(guard.low_pct));
        Ok(raised)
    }

    /// Prometheus text for `/metrics`: the settings in force, the guard,
    /// and [`crate::ops::Ops`]; `healthy` is whether the store accepts
    /// writes.
    pub fn metrics_text(&self, service: &str, healthy: bool) -> String {
        let settings = self.get();
        let used = f64::from_bits(self.disk_used_bits.load(Ordering::Relaxed));
        let (high, low) = settings
            .disk_guard
            .map_or((0, 0), |guard| (guard.high_pct, guard.low_pct));
        format!(
            "# TYPE artemis_{service}_retention_seconds gauge\n\
             artemis_{service}_retention_seconds {}\n\
             # TYPE artemis_{service}_disk_guard_high_percent gauge\n\
             artemis_{service}_disk_guard_high_percent {high}\n\
             # TYPE artemis_{service}_disk_guard_low_percent gauge\n\
             artemis_{service}_disk_guard_low_percent {low}\n\
             # TYPE artemis_{service}_disk_used_percent gauge\n\
             artemis_{service}_disk_used_percent {used}\n\
             # TYPE artemis_{service}_disk_guard_raises_total counter\n\
             artemis_{service}_disk_guard_raises_total {}\n",
            settings.retention_secs,
            self.guard_raises.load(Ordering::Relaxed),
        ) + &self.ops.text(service, healthy)
    }
}

#[derive(Debug)]
pub enum GuardError<E> {
    Io(std::io::Error),
    Raise(E),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_validate_round_trip_and_survive_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Settings::load(dir.path()).unwrap(), None);
        let settings = Settings {
            retention_secs: 86_400,
            disk_guard: Some(DiskGuard {
                high_pct: 85,
                low_pct: 75,
            }),
            thin: None,
        };
        settings.save(dir.path()).unwrap();
        assert_eq!(Settings::load(dir.path()).unwrap(), Some(settings));
        for bad in [
            Settings {
                retention_secs: 59,
                disk_guard: None,
                thin: None,
            },
            Settings {
                retention_secs: 3600,
                disk_guard: Some(DiskGuard {
                    high_pct: 75,
                    low_pct: 75,
                }),
                thin: None,
            },
            Settings {
                retention_secs: 3600,
                disk_guard: Some(DiskGuard {
                    high_pct: 100,
                    low_pct: 75,
                }),
                thin: None,
            },
        ] {
            assert!(bad.save(dir.path()).is_err());
        }
        assert_eq!(Settings::load(dir.path()).unwrap(), Some(settings));
        fs::write(dir.path().join(FILE), b"{\"retention_secs\":1}").unwrap();
        assert!(Settings::load(dir.path()).is_err());
        assert!(disk_used_pct(dir.path()).unwrap() > 0.0);
    }

    #[test]
    fn thinning_starts_before_the_retention_ends_and_is_optional() {
        let parse = |text: &str| serde_json::from_str::<Settings>(text).unwrap();
        let plain = r#"{"retention_secs":2592000,"disk_guard":null}"#;
        assert_eq!(serde_json::to_string(&parse(plain)).unwrap(), plain);
        let with = |after: u64| {
            parse(&format!(
                r#"{{"retention_secs":2592000,"thin":{{"after_secs":{after},"slow_ms":1000,"sample_ppm":10000}}}}"#
            ))
        };
        assert!(with(1_296_000).validate().is_ok());
        assert!(with(2_592_000).validate().is_err());
        assert!(with(3_600).validate().is_err());
    }

    #[test]
    fn only_the_admin_token_changes_settings_and_they_survive_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let token = "t".repeat(40);
        let verifier = artemis_auth::hash_token(token.as_bytes()).unwrap();
        let body = br#"{"retention_secs":7200,"disk_guard":{"high_pct":85,"low_pct":75}}"#;
        let read_only = Runtime::open(dir.path(), 3600, None).unwrap();
        assert_eq!(read_only.get().retention_secs, 3600);
        assert_eq!(
            read_only.update(Some(&format!("Bearer {token}")), body),
            Err(UpdateError::Forbidden)
        );
        let runtime = Runtime::open(dir.path(), 3600, Some(verifier)).unwrap();
        for authorization in [None, Some("Bearer ".to_owned() + &"x".repeat(40))] {
            assert_eq!(
                runtime.update(authorization.as_deref(), body),
                Err(UpdateError::Forbidden)
            );
        }
        let bearer = format!("Bearer {token}");
        assert!(matches!(
            runtime.update(Some(&bearer), br#"{"retention_secs":7200,"extra":1}"#),
            Err(UpdateError::Invalid(_))
        ));
        assert!(matches!(
            runtime.update(Some(&bearer), br#"{"retention_secs":30}"#),
            Err(UpdateError::Invalid(_))
        ));
        assert_eq!(runtime.get().retention_secs, 3600);
        let saved = runtime.update(Some(&bearer), body).unwrap();
        assert_eq!(runtime.get(), saved);
        assert_eq!(
            runtime.floor_ns(10_000_000_000_000),
            10_000_000_000_000 - 7_200_000_000_000
        );
        // The saved settings win over the config's retention after a restart.
        let reopened = Runtime::open(dir.path(), 3600, None).unwrap();
        assert_eq!(reopened.get(), saved);
        let text = reopened.metrics_text("logs", true);
        assert!(text.contains("artemis_logs_retention_seconds 7200\n"));
        assert!(text.contains("artemis_logs_disk_guard_high_percent 85\n"));
    }

    #[test]
    fn the_guard_raises_the_floor_until_the_low_mark_and_keeps_the_last_hour() {
        let guard = DiskGuard {
            high_pct: 85,
            low_pct: 75,
        };
        let now = 100 * HOUR_NS;
        // Below the high mark: nothing happens.
        let raised = guard_floor::<()>(guard, (0, now), || Ok(84.9), |_| panic!("raised"));
        assert_eq!(raised.unwrap(), None);
        // Each raise frees 2 %: from 90 % it takes eight steps to 74 %.
        let percent = std::cell::Cell::new(90.0);
        let mut floors = Vec::new();
        let raised = guard_floor::<()>(
            guard,
            (0, now),
            || Ok(percent.get()),
            |floor| {
                floors.push(floor);
                percent.set(percent.get() - 2.0);
                Ok(())
            },
        );
        assert_eq!(floors.len(), 8);
        assert!(floors.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(raised.unwrap(), floors.last().copied());
        // A disk that never empties stops an hour before now.
        let mut last = 0;
        let raised = guard_floor::<()>(
            guard,
            (0, now),
            || Ok(99.0),
            |floor| {
                last = floor;
                Ok(())
            },
        );
        assert_eq!(raised.unwrap(), Some(now - HOUR_NS));
        assert_eq!(last, now - HOUR_NS);
        // An error while raising is returned as it is.
        assert!(matches!(
            guard_floor(guard, (0, now), || Ok(99.0), |_| Err("no")),
            Err(GuardError::Raise("no"))
        ));
    }
}
