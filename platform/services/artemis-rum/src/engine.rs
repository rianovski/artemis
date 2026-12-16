use std::{
    fs::{self, File, OpenOptions},
    path::Path,
    sync::{
        RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicBool, Ordering},
    },
};

use self::storage as storage_error;
#[path = "error_store.rs"]
mod error_store;
#[path = "explore_store.rs"]
mod explore_store;
#[path = "replay_store.rs"]
mod replay_store;
#[path = "symbolication.rs"]
mod symbolication;
use crate::explore::SessionSummary;
use crate::ledger::{Head, Ledger, Storage};
use crate::model::{Event, EventBatch, Receipt, Scope, Session, StreamPosition, StreamView};
use error_store::{erase_error_groups, observe_error};
use explore_store::{explore_key, project_vital, timeline_position, vital_instance};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

const ROWS: TableDefinition<&str, &[u8]> = TableDefinition::new("rum_v1");
const MAX_RECORD_BYTES: usize = 1_048_576;

#[derive(Clone, Debug)]
pub struct Limits {
    pub max_sessions_per_project: u64,
    pub max_events_per_session: u64,
    /// Logical encoded bytes plus conservative per-error projection reservations,
    /// not the allocated redb file size.
    pub max_project_bytes: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_sessions_per_project: 100_000,
            max_events_per_session: 100_000,
            max_project_bytes: 1_073_741_824,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("session not found or expired")]
    NotFound,
    #[error("identity already exists with different contents or sequence overlaps")]
    Conflict,
    #[error("sequence gap: expected {expected}, received {received}")]
    Gap { expected: u64, received: u64 },
    #[error("project or session quota exceeded")]
    Quota,
    #[error("invalid stored or submitted record: {0}")]
    Invalid(&'static str),
    #[error("metadata storage operation failed")]
    Storage,
}
pub type Result<T> = std::result::Result<T, StoreError>;
fn storage<E>(_: E) -> StoreError {
    StoreError::Storage
}
fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(value).map_err(storage)?;
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(StoreError::Invalid("record exceeds byte limit"));
    }
    Ok(bytes)
}
fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(StoreError::Invalid("record exceeds byte limit"));
    }
    serde_json::from_slice(bytes).map_err(storage)
}
fn hex(s: &str) -> String {
    s.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
}
fn project(scope: &Scope) -> String {
    format!("{}:{}:", hex(&scope.tenant), hex(&scope.project))
}
fn session_key(scope: &Scope, id: &str) -> String {
    format!("{}{}:", project(scope), hex(id))
}
fn end(prefix: &str) -> String {
    format!("{prefix}~")
}
fn valid_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 256 {
        Err(StoreError::Invalid("identity length"))
    } else {
        Ok(())
    }
}
fn validate_scope(scope: &Scope) -> Result<()> {
    scope.validate().map_err(StoreError::Invalid)
}

#[derive(Default, Serialize, Deserialize)]
struct Budget {
    sessions: u64,
    bytes: u64,
}
#[derive(Default, Serialize, Deserialize)]
struct Usage {
    events: u64,
    #[serde(default)]
    replay_chunks: u64,
    bytes: u64,
}
#[derive(Serialize, Deserialize)]
struct Dedup {
    digest: Vec<u8>,
    receipt: Receipt,
}

pub struct Engine {
    db: Database,
    limits: Limits,
    ledger: RwLock<Option<Ledger>>,
    healthy: AtomicBool,
    max_identities: u64,
    blobs: replay_store::Blobs,
}
impl Engine {
    /// The configured parent directory must be trusted. The leaf directory and
    /// database are private; opening the database never follows a leaf symlink.
    fn open_raw(path: &Path, limits: Limits, create: bool) -> Result<Self> {
        if limits.max_sessions_per_project == 0
            || limits.max_events_per_session == 0
            || limits.max_project_bytes == 0
        {
            return Err(StoreError::Invalid("zero quota"));
        }
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(path).map_err(storage)?;
        let metadata = fs::symlink_metadata(path).map_err(storage)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(StoreError::Invalid("data directory type"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 || {
                use std::os::unix::fs::MetadataExt;
                metadata.uid() != rustix::process::geteuid().as_raw()
            } {
                return Err(StoreError::Invalid("data directory permissions"));
            }
        }
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create_new(create)
            .truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(
                (rustix::fs::OFlags::NOFOLLOW
                    | rustix::fs::OFlags::NONBLOCK
                    | rustix::fs::OFlags::CLOEXEC)
                    .bits() as i32,
            );
            options.mode(0o600);
        }
        let file = options.open(path.join("metadata.redb")).map_err(storage)?;
        let metadata = file.metadata().map_err(storage)?;
        if !metadata.is_file() {
            return Err(StoreError::Invalid("database file type"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if metadata.permissions().mode() & 0o077 != 0
                || metadata.uid() != rustix::process::geteuid().as_raw()
                || metadata.nlink() != 1
            {
                return Err(StoreError::Invalid(
                    "database file ownership or permissions",
                ));
            }
        }
        let db = Database::builder()
            .set_cache_size(8 * 1024 * 1024)
            .create_with_backend(redb::backends::FileBackend::new(file).map_err(storage)?)
            .map_err(storage)?;
        let tx = db.begin_write().map_err(storage)?;
        {
            tx.open_table(ROWS).map_err(storage)?;
        }
        tx.commit().map_err(storage)?;
        File::open(path)
            .and_then(|f| f.sync_all())
            .map_err(storage)?;
        Ok(Self {
            db,
            limits,
            ledger: RwLock::new(None),
            healthy: AtomicBool::new(true),
            max_identities: 0,
            blobs: replay_store::Blobs::open(&path.join("replay"))?,
        })
    }

    pub fn initialize(path: &Path, limits: Limits, storage: &Storage) -> Result<()> {
        storage.validate(path, true)?;
        if path.join("metadata.redb").exists() {
            return Err(StoreError::Invalid("data already exists"));
        }
        let ledger = Ledger::open(storage, true)?;
        let engine = Self::open_raw(path, limits, true)?;
        engine.checkpoint(&ledger.head)
    }

    /// Explicit offline migration; it cannot recover deletions absent from legacy metadata.
    pub fn migrate(path: &Path, limits: Limits, storage: &Storage) -> Result<()> {
        if !path.join("metadata.redb").exists() {
            return Err(StoreError::Invalid("legacy data missing"));
        }
        storage.validate(path, true)?;
        let engine = Self::open_raw(path, limits, false)?;
        let tx = engine.db.begin_read().map_err(storage_error)?;
        let table = tx.open_table(ROWS).map_err(storage_error)?;
        if table
            .get("_deletion_head")
            .map_err(storage_error)?
            .is_some()
        {
            return Err(StoreError::Invalid("storage already migrated"));
        }
        let mut ledger =
            Ledger::open(storage, !storage.ledger_dir.join("deletions.redb").exists())?;
        for row in table.range("t:".."t;").map_err(storage_error)? {
            let (k, v) = row.map_err(storage_error)?;
            ledger.append(
                k.value().strip_prefix("t:").ok_or(StoreError::Storage)?,
                decode(v.value())?,
            )?;
        }
        drop(table);
        drop(tx);
        engine.set_identity_count(engine.reconstruct_identity_count()?)?;
        for sequence in 1..=ledger.head.sequence {
            let entry = ledger.entry(sequence)?;
            engine.erase_key(&entry.key, entry.at_ms, &entry.head)?;
        }
        if engine.identity_count()? > storage.max_entries {
            return Err(StoreError::Quota);
        }
        engine.checkpoint(&ledger.head)
    }

    pub fn open(path: &Path, limits: Limits, storage: &Storage) -> Result<Self> {
        storage.validate(path, false)?;
        if !path.join("metadata.redb").exists() {
            return Err(StoreError::Invalid("data missing; initialize explicitly"));
        }
        let ledger = Ledger::open(storage, false)?;
        let mut engine = Self::open_raw(path, limits, false)?;
        let tx = engine.db.begin_read().map_err(storage_error)?;
        let table = tx.open_table(ROWS).map_err(storage_error)?;
        let head: Head = decode(
            table
                .get("_deletion_head")
                .map_err(storage_error)?
                .ok_or(StoreError::Invalid("legacy data requires migration"))?
                .value(),
        )?;
        if !ledger.accepts(&head)? {
            return Err(StoreError::Invalid("deletion ledger rollback or mismatch"));
        }
        drop(table);
        drop(tx);
        if engine.identity_count()? != engine.reconstruct_identity_count()? {
            return Err(StoreError::Invalid(
                "identity reservation accounting mismatch",
            ));
        }
        for sequence in head.sequence + 1..=ledger.head.sequence {
            let entry = ledger.entry(sequence)?;
            engine.erase_key(&entry.key, entry.at_ms, &entry.head)?;
        }
        if engine.identity_count()? > storage.max_entries {
            return Err(StoreError::Quota);
        }
        engine.ensure_explore()?;
        engine.ensure_error_groups()?;
        engine.recover_replay()?;
        engine.max_identities = storage.max_entries;
        engine.ledger = RwLock::new(Some(ledger));
        Ok(engine)
    }
    pub fn healthy(&self) -> bool {
        self.healthy.load(Ordering::Acquire) && !self.ledger.is_poisoned()
    }
    fn gate(&self) -> Result<RwLockReadGuard<'_, Option<Ledger>>> {
        let guard = self.ledger.read().map_err(storage_error)?;
        if !self.healthy() {
            return Err(StoreError::Storage);
        }
        Ok(guard)
    }
    fn write_gate(&self) -> Result<RwLockWriteGuard<'_, Option<Ledger>>> {
        let guard = self.ledger.write().map_err(storage_error)?;
        if !self.healthy() {
            return Err(StoreError::Storage);
        }
        Ok(guard)
    }
    fn checkpoint(&self, head: &Head) -> Result<()> {
        let tx = self.db.begin_write().map_err(storage_error)?;
        {
            let mut t = tx.open_table(ROWS).map_err(storage_error)?;
            if t.get("_identity_count").map_err(storage_error)?.is_none() {
                t.insert("_identity_count", encode(&0u64)?.as_slice())
                    .map_err(storage_error)?;
            }
            t.insert("_deletion_head", encode(head)?.as_slice())
                .map_err(storage_error)?;
        }
        tx.commit().map_err(storage_error)
    }
    fn reconstruct_identity_count(&self) -> Result<u64> {
        let tx = self.db.begin_read().map_err(storage_error)?;
        let table = tx.open_table(ROWS).map_err(storage_error)?;
        let mut count = 0u64;
        for row in table.range("b:".."b;").map_err(storage_error)? {
            let (_, value) = row.map_err(storage_error)?;
            let budget: Budget = decode(value.value())?;
            count = count
                .checked_add(budget.sessions)
                .ok_or(StoreError::Storage)?;
        }
        Ok(count)
    }

    fn identity_count(&self) -> Result<u64> {
        let tx = self.db.begin_read().map_err(storage_error)?;
        let t = tx.open_table(ROWS).map_err(storage_error)?;
        decode(
            t.get("_identity_count")
                .map_err(storage_error)?
                .ok_or(StoreError::Storage)?
                .value(),
        )
    }
    fn set_identity_count(&self, count: u64) -> Result<()> {
        let tx = self.db.begin_write().map_err(storage_error)?;
        {
            let mut t = tx.open_table(ROWS).map_err(storage_error)?;
            t.insert("_identity_count", encode(&count)?.as_slice())
                .map_err(storage_error)?;
        }
        tx.commit().map_err(storage_error)
    }
    pub fn create_session(&self, session: Session) -> Result<()> {
        self.create(session, None).map(|_| ())
    }

    /// Resumes only a matching, unexpired capability without extending its lifetime.
    pub fn create_or_resume_session(&self, session: Session, now_ms: u64) -> Result<Session> {
        self.create(session, Some(now_ms))
    }

    fn create(&self, session: Session, resume_at: Option<u64>) -> Result<Session> {
        let _guard = self.write_gate()?;
        session.validate().map_err(StoreError::Invalid)?;
        validate_scope(&session.scope)?;
        valid_id(&session.id)?;
        let key = session_key(&session.scope, &session.id);
        let sk = format!("s:{key}");
        let bytes = encode(&session)?;
        let qk = explore_key(&session);
        let qv = encode(&session.id)?;
        let zk = format!("z:{key}");
        let zv = encode(&SessionSummary::default())?;
        let charge = (sk.len() + bytes.len() + qk.len() + qv.len() + zk.len() + zv.len()) as u64;
        let tx = self.db.begin_write().map_err(storage)?;
        {
            let mut table = tx.open_table(ROWS).map_err(storage)?;
            if table
                .get(format!("t:{key}").as_str())
                .map_err(storage)?
                .is_some()
            {
                return Err(if resume_at.is_some() {
                    StoreError::NotFound
                } else {
                    StoreError::Conflict
                });
            }
            if let Some(value) = table.get(sk.as_str()).map_err(storage)? {
                let Some(now_ms) = resume_at else {
                    return Err(StoreError::Conflict);
                };
                let existing: Session = decode(value.value())?;
                existing.validate().map_err(StoreError::Invalid)?;
                if existing.scope != session.scope || existing.id != session.id {
                    return Err(StoreError::Invalid("session index mismatch"));
                }
                if now_ms >= existing.expires_at_ms {
                    return Err(StoreError::NotFound);
                }
                let old = artemis_auth::decode_verifier(&existing.capability_hash)
                    .ok_or(StoreError::Storage)?;
                let new = artemis_auth::decode_verifier(&session.capability_hash)
                    .ok_or(StoreError::Invalid("capability verifier"))?;
                if !artemis_auth::matches(&old, &new) || existing.start != session.start {
                    return Err(StoreError::Conflict);
                }
                return Ok(existing);
            }
            if resume_at.is_some_and(|now_ms| now_ms >= session.expires_at_ms) {
                return Err(StoreError::NotFound);
            }
            let count: u64 = decode(
                table
                    .get("_identity_count")
                    .map_err(storage)?
                    .ok_or(StoreError::Storage)?
                    .value(),
            )?;
            if count >= self.max_identities {
                return Err(StoreError::Quota);
            }
            let bk = format!("b:{}", project(&session.scope));
            let mut budget: Budget = table
                .get(bk.as_str())
                .map_err(storage)?
                .map(|v| decode(v.value()))
                .transpose()?
                .unwrap_or_default();
            if budget.sessions >= self.limits.max_sessions_per_project
                || charge > self.limits.max_project_bytes.saturating_sub(budget.bytes)
            {
                return Err(StoreError::Quota);
            }
            table
                .insert("_identity_count", encode(&(count + 1))?.as_slice())
                .map_err(storage)?;
            table.insert(qk.as_str(), qv.as_slice()).map_err(storage)?;
            table.insert(zk.as_str(), zv.as_slice()).map_err(storage)?;
            budget.sessions += 1;
            budget.bytes += charge;
            table
                .insert(sk.as_str(), bytes.as_slice())
                .map_err(storage)?;
            table
                .insert(bk.as_str(), encode(&budget)?.as_slice())
                .map_err(storage)?;
            table
                .insert(
                    format!("u:{key}").as_str(),
                    encode(&Usage {
                        events: 0,
                        replay_chunks: 0,
                        bytes: charge,
                    })?
                    .as_slice(),
                )
                .map_err(storage)?;
        }
        tx.commit().map_err(storage)?;
        Ok(session)
    }

    pub fn get_session(&self, scope: &Scope, id: &str, _now_ms: u64) -> Result<Option<Session>> {
        let _guard = self.gate()?;
        validate_scope(scope)?;
        valid_id(id)?;
        let key = session_key(scope, id);
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        if table
            .get(format!("t:{key}").as_str())
            .map_err(storage)?
            .is_some()
        {
            return Ok(None);
        }
        let value = table.get(format!("s:{key}").as_str()).map_err(storage)?;
        let Some(value) = value else { return Ok(None) };
        let session: Session = decode(value.value())?;
        session.validate().map_err(StoreError::Invalid)?;
        if session.scope != *scope || session.id != id {
            return Err(StoreError::Invalid("session index mismatch"));
        }
        Ok(Some(session))
    }

    pub fn append(
        &self,
        scope: &Scope,
        id: &str,
        batch: &EventBatch,
        now_ms: u64,
    ) -> Result<Receipt> {
        let _guard = self.write_gate()?;
        validate_scope(scope)?;
        valid_id(id)?;
        batch.validate().map_err(StoreError::Invalid)?;
        let bytes = encode(batch)?;
        let digest = Sha256::digest(&bytes).to_vec();
        let key = session_key(scope, id);
        let stream = format!("{key}{}:{:020}:", hex(&batch.stream_id), batch.epoch);
        let dk = format!("d:{stream}{}", hex(&batch.batch_id));
        let nk = format!("n:{stream}");
        let tx = self.db.begin_write().map_err(storage)?;
        let receipt;
        {
            let mut table = tx.open_table(ROWS).map_err(storage)?;
            if table
                .get(format!("t:{key}").as_str())
                .map_err(storage)?
                .is_some()
            {
                return Err(StoreError::NotFound);
            }
            let session: Session = table
                .get(format!("s:{key}").as_str())
                .map_err(storage)?
                .map(|v| decode(v.value()))
                .transpose()?
                .ok_or(StoreError::NotFound)?;
            session.validate().map_err(StoreError::Invalid)?;
            if session.scope != *scope || session.id != id {
                return Err(StoreError::Invalid("session index mismatch"));
            }
            if now_ms >= session.expires_at_ms {
                return Err(StoreError::NotFound);
            }
            if let Some(value) = table.get(dk.as_str()).map_err(storage)? {
                let previous: Dedup = decode(value.value())?;
                if previous.digest != digest {
                    return Err(StoreError::Conflict);
                }
                let mut receipt = previous.receipt;
                receipt.duplicate = true;
                return Ok(receipt);
            }
            let expected: u64 = table
                .get(nk.as_str())
                .map_err(storage)?
                .map(|v| decode(v.value()))
                .transpose()?
                .unwrap_or(0);
            if batch.first_sequence < expected {
                return Err(StoreError::Conflict);
            }
            if batch.first_sequence > expected {
                return Err(StoreError::Gap {
                    expected,
                    received: batch.first_sequence,
                });
            }
            let next = expected
                .checked_add(batch.events.len() as u64)
                .ok_or(StoreError::Invalid("sequence overflow"))?;
            receipt = Receipt {
                batch_id: batch.batch_id.clone(),
                first_sequence: expected,
                last_sequence: next - 1,
                duplicate: false,
            };
            let zk = format!("z:{key}");
            let old_summary = table
                .get(zk.as_str())
                .map_err(storage)?
                .ok_or(StoreError::Storage)?
                .value()
                .to_vec();
            let mut summary: SessionSummary = decode(&old_summary)?;
            let mut rows = Vec::with_capacity(batch.events.len() * 3 + 3);
            let mut error_reservation = 0u64;
            let mut replaced_vital_bytes = 0u64;
            let mut metric_updates = std::collections::BTreeMap::<String, Vec<u8>>::new();
            for (offset, event) in batch.events.iter().enumerate() {
                rows.push((
                    format!("e:{stream}{:020}", expected + offset as u64),
                    encode(event)?,
                ));
            }
            for (offset, event) in batch.events.iter().enumerate() {
                summary.observe(event);
                error_reservation = error_reservation
                    .checked_add(observe_error(&mut table, &session, event)?)
                    .ok_or(StoreError::Storage)?;
                if let Some((identity, value)) = vital_instance(event) {
                    let mk = format!("m:{key}{identity}");
                    let old_bytes = match metric_updates.get(&mk) {
                        Some(bytes) => Some(bytes.clone()),
                        None => table
                            .get(mk.as_str())
                            .map_err(storage)?
                            .map(|v| v.value().to_vec()),
                    };
                    let old = old_bytes
                        .as_ref()
                        .map(|v| decode::<Option<f64>>(v))
                        .transpose()?;
                    project_vital(&mut summary, event, old, value);
                    if !metric_updates.contains_key(&mk)
                        && let Some(old) = old_bytes
                    {
                        replaced_vital_bytes += (mk.len() + old.len()) as u64;
                    }
                    metric_updates.insert(mk, encode(&value)?);
                }
                let position = timeline_position(
                    event.wall_time_ms,
                    &batch.stream_id,
                    batch.epoch,
                    expected + offset as u64,
                );
                rows.push((format!("y:{key}{position}"), Vec::new()));
            }
            rows.extend(metric_updates);
            rows.push((zk.clone(), encode(&summary)?));
            rows.push((
                dk,
                encode(&Dedup {
                    digest,
                    receipt: receipt.clone(),
                })?,
            ));
            let had_next = table.get(nk.as_str()).map_err(storage)?.is_some();
            let next_bytes = encode(&next)?;
            let old_next_bytes = encode(&expected)?;
            let charge = rows
                .iter()
                .map(|(k, v)| (k.len() + v.len()) as u64)
                .sum::<u64>()
                - (zk.len() + old_summary.len()) as u64
                - replaced_vital_bytes
                + if had_next {
                    (next_bytes.len() - old_next_bytes.len()) as u64
                } else {
                    (nk.len() + next_bytes.len()) as u64
                };
            let charge = charge
                .checked_add(error_reservation)
                .ok_or(StoreError::Storage)?;
            let uk = format!("u:{key}");
            let mut usage: Usage = table
                .get(uk.as_str())
                .map_err(storage)?
                .map(|v| decode(v.value()))
                .transpose()?
                .ok_or(StoreError::Storage)?;
            let bk = format!("b:{}", project(scope));
            let mut budget: Budget = table
                .get(bk.as_str())
                .map_err(storage)?
                .map(|v| decode(v.value()))
                .transpose()?
                .ok_or(StoreError::Storage)?;
            if batch.events.len() as u64
                > self
                    .limits
                    .max_events_per_session
                    .saturating_sub(usage.events)
                || charge > self.limits.max_project_bytes.saturating_sub(budget.bytes)
            {
                return Err(StoreError::Quota);
            }
            usage.events += batch.events.len() as u64;
            usage.bytes += charge;
            budget.bytes += charge;
            for (k, v) in rows {
                table.insert(k.as_str(), v.as_slice()).map_err(storage)?;
            }
            table
                .insert(nk.as_str(), next_bytes.as_slice())
                .map_err(storage)?;
            table
                .insert(uk.as_str(), encode(&usage)?.as_slice())
                .map_err(storage)?;
            table
                .insert(bk.as_str(), encode(&budget)?.as_slice())
                .map_err(storage)?;
        }
        tx.commit().map_err(storage)?;
        Ok(receipt)
    }

    pub fn list_sessions(
        &self,
        scope: &Scope,
        after: Option<&str>,
        limit: usize,
        _now_ms: u64,
    ) -> Result<Vec<Session>> {
        let _guard = self.gate()?;
        validate_scope(scope)?;
        if !(1..=100).contains(&limit) {
            return Err(StoreError::Invalid("page limit"));
        }
        if let Some(id) = after {
            valid_id(id)?;
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        let prefix = format!("s:{}", project(scope));
        let start = after
            .map(|id| format!("s:{}", session_key(scope, id)))
            .unwrap_or(prefix.clone());
        let mut result = Vec::new();
        for row in table
            .range(start.as_str()..end(&prefix).as_str())
            .map_err(storage)?
        {
            let (k, v) = row.map_err(storage)?;
            if after.is_some() && k.value() == start {
                continue;
            }
            let session: Session = decode(v.value())?;
            session.validate().map_err(StoreError::Invalid)?;
            if session.scope != *scope {
                return Err(StoreError::Invalid("scope index mismatch"));
            }
            result.push(session);
            if result.len() == limit {
                break;
            }
        }
        Ok(result)
    }

    pub fn streams(
        &self,
        scope: &Scope,
        id: &str,
        after: Option<&StreamPosition>,
        limit: usize,
    ) -> Result<Vec<StreamView>> {
        let _guard = self.gate()?;
        validate_scope(scope)?;
        valid_id(id)?;
        if !(1..=100).contains(&limit)
            || after.is_some_and(|cursor| !crate::model::valid_id(&cursor.stream_id))
        {
            return Err(StoreError::Invalid("stream page bounds"));
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        let key = session_key(scope, id);
        if table
            .get(format!("t:{key}").as_str())
            .map_err(storage)?
            .is_some()
        {
            return Err(StoreError::NotFound);
        }
        let session: Session = table
            .get(format!("s:{key}").as_str())
            .map_err(storage)?
            .map(|v| decode(v.value()))
            .transpose()?
            .ok_or(StoreError::NotFound)?;
        session.validate().map_err(StoreError::Invalid)?;
        if session.scope != *scope || session.id != id {
            return Err(StoreError::Invalid("session index mismatch"));
        }
        let prefix = format!("n:{key}");
        let start = after
            .map(|cursor| format!("{prefix}{}:{:020}:", hex(&cursor.stream_id), cursor.epoch))
            .unwrap_or(prefix.clone());
        let mut result = Vec::new();
        for row in table
            .range(start.as_str()..end(&prefix).as_str())
            .map_err(storage)?
        {
            let (k, v) = row.map_err(storage)?;
            if after.is_some() && k.value() == start {
                continue;
            }
            let suffix = k
                .value()
                .strip_prefix(&prefix)
                .and_then(|value| value.strip_suffix(':'))
                .ok_or(StoreError::Storage)?;
            let (encoded, epoch) = suffix.split_once(':').ok_or(StoreError::Storage)?;
            if encoded.len() != 64 || !encoded.is_ascii() {
                return Err(StoreError::Storage);
            }
            let decoded: std::result::Result<Vec<_>, _> = (0..encoded.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&encoded[i..i + 2], 16))
                .collect();
            let stream_id = String::from_utf8(decoded.map_err(storage)?).map_err(storage)?;
            let position = StreamPosition::parse(&format!("{stream_id}:{epoch}"))
                .ok_or(StoreError::Storage)?;
            result.push(StreamView {
                stream_id,
                epoch: position.epoch,
                next_sequence: decode(v.value())?,
                cursor: position.cursor(),
            });
            if result.len() == limit {
                break;
            }
        }
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn events(
        &self,
        scope: &Scope,
        id: &str,
        stream_id: &str,
        epoch: u64,
        after_sequence: Option<u64>,
        limit: usize,
        _now_ms: u64,
    ) -> Result<Vec<Event>> {
        let _guard = self.gate()?;
        validate_scope(scope)?;
        valid_id(id)?;
        valid_id(stream_id)?;
        if !(1..=100).contains(&limit) {
            return Err(StoreError::Invalid("page limit"));
        }
        // Read session and events under one snapshot so erasure cannot race a read.
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        let key = session_key(scope, id);
        if table
            .get(format!("t:{key}").as_str())
            .map_err(storage)?
            .is_some()
        {
            return Err(StoreError::NotFound);
        }
        let session: Session = table
            .get(format!("s:{key}").as_str())
            .map_err(storage)?
            .map(|v| decode(v.value()))
            .transpose()?
            .ok_or(StoreError::NotFound)?;
        session.validate().map_err(StoreError::Invalid)?;
        if session.scope != *scope || session.id != id {
            return Err(StoreError::Invalid("session index mismatch"));
        }
        let prefix = format!("e:{key}{}:{epoch:020}:", hex(stream_id));
        let Some(first) = after_sequence.map(|n| n.checked_add(1)).unwrap_or(Some(0)) else {
            return Ok(Vec::new());
        };
        let start = format!("{prefix}{first:020}");
        table
            .range(start.as_str()..end(&prefix).as_str())
            .map_err(storage)?
            .take(limit)
            .map(|r| {
                let (_, v) = r.map_err(storage)?;
                let event: Event = decode(v.value())?;
                event.validate().map_err(StoreError::Invalid)?;
                Ok(event)
            })
            .collect()
    }

    /// Blocks access durably and removes logical records. Old database pages and
    /// backups may retain bytes; this is not a physical-erasure guarantee.
    pub fn erase(&self, scope: &Scope, id: &str, now_ms: u64) -> Result<()> {
        validate_scope(scope)?;
        valid_id(id)?;
        let key = session_key(scope, id);
        let mut guard = self.write_gate()?;
        let ledger = guard.as_mut().ok_or(StoreError::Storage)?;
        if !ledger.contains(&key)? {
            let tx = self.db.begin_read().map_err(storage)?;
            let table = tx.open_table(ROWS).map_err(storage)?;
            if table
                .get(format!("u:{key}").as_str())
                .map_err(storage)?
                .is_none()
            {
                return Err(StoreError::NotFound);
            }
        }
        let result = (|| {
            ledger.append(&key, now_ms)?;
            self.erase_key(&key, now_ms, &ledger.head)
        })();
        if result.is_err() {
            self.healthy.store(false, Ordering::Release);
        }
        result
    }
    fn erase_key(&self, key: &str, now_ms: u64, head: &Head) -> Result<()> {
        let tx = self.db.begin_write().map_err(storage)?;
        let mut replay_blobs = Vec::new();
        {
            let mut table = tx.open_table(ROWS).map_err(storage)?;
            let uk = format!("u:{key}");
            let usage: Option<Usage> = table
                .get(uk.as_str())
                .map_err(storage)?
                .map(|v| decode(v.value()))
                .transpose()?;
            let tk = format!("t:{key}");
            if let Some(ref usage) = usage {
                let bk = format!("b:{}", key.split_inclusive(':').take(2).collect::<String>());
                let mut budget: Budget = table
                    .get(bk.as_str())
                    .map_err(storage)?
                    .map(|v| decode(v.value()))
                    .transpose()?
                    .ok_or(StoreError::Storage)?;
                // Keep the slot while its tombstone prevents identity resurrection.
                let tombstone_bytes = (tk.len() + encode(&now_ms)?.len()) as u64;
                budget.bytes = budget
                    .bytes
                    .checked_sub(usage.bytes)
                    .ok_or(StoreError::Storage)?
                    .checked_add(tombstone_bytes)
                    .ok_or(StoreError::Storage)?;
                table
                    .insert(bk.as_str(), encode(&budget)?.as_slice())
                    .map_err(storage)?;
            }
            if usage.is_none() && table.get(tk.as_str()).map_err(storage)?.is_none() {
                let bk = format!("b:{}", key.split_inclusive(':').take(2).collect::<String>());
                let mut budget: Budget = table
                    .get(bk.as_str())
                    .map_err(storage)?
                    .map(|v| decode(v.value()))
                    .transpose()?
                    .unwrap_or_default();
                let count: u64 = decode(
                    table
                        .get("_identity_count")
                        .map_err(storage)?
                        .ok_or(StoreError::Storage)?
                        .value(),
                )?;
                table
                    .insert(
                        "_identity_count",
                        encode(&count.checked_add(1).ok_or(StoreError::Storage)?)?.as_slice(),
                    )
                    .map_err(storage)?;
                budget.sessions = budget.sessions.checked_add(1).ok_or(StoreError::Storage)?;
                budget.bytes = budget
                    .bytes
                    .checked_add((tk.len() + encode(&now_ms)?.len()) as u64)
                    .ok_or(StoreError::Storage)?;
                table
                    .insert(bk.as_str(), encode(&budget)?.as_slice())
                    .map_err(storage)?;
            }
            let session: Option<Session> = table
                .get(format!("s:{key}").as_str())
                .map_err(storage)?
                .map(|v| decode(v.value()))
                .transpose()?;
            erase_error_groups(&mut table, key, session.as_ref())?;
            if let Some(session) = session {
                table
                    .remove(explore_key(&session).as_str())
                    .map_err(storage)?;
            }
            table.remove(format!("z:{key}").as_str()).map_err(storage)?;
            table.remove(format!("s:{key}").as_str()).map_err(storage)?;
            table.remove(uk.as_str()).map_err(storage)?;
            for kind in ["e", "d", "n", "y", "m", "r", "v", "x"] {
                let prefix = format!("{kind}:{key}");
                loop {
                    let first = table
                        .range(prefix.as_str()..end(&prefix).as_str())
                        .map_err(storage)?
                        .next()
                        .transpose()
                        .map_err(storage)?
                        .map(|(k, v)| (k.value().to_owned(), v.value().to_vec()));
                    let Some((first, value)) = first else { break };
                    if kind == "r" {
                        let chunk: crate::replay::Chunk = decode(&value)?;
                        table
                            .remove(format!("o:{}", chunk.blob_id).as_str())
                            .map_err(storage)?;
                        replay_blobs.push(chunk.blob_id);
                    }
                    table.remove(first.as_str()).map_err(storage)?;
                }
            }
            if table.get(tk.as_str()).map_err(storage)?.is_none() {
                table
                    .insert(tk.as_str(), encode(&now_ms)?.as_slice())
                    .map_err(storage)?;
            }
            table
                .insert("_deletion_head", encode(head)?.as_slice())
                .map_err(storage)?;
        }
        tx.commit().map_err(storage)?;
        for blob in replay_blobs {
            self.blobs.remove(&blob)?;
        }
        self.blobs.sync()
    }

    pub fn compact(&mut self) -> Result<()> {
        if !self.healthy() {
            return Err(StoreError::Storage);
        }
        self.db.compact().map_err(storage)?;
        Ok(())
    }
}

#[cfg(test)]
mod deletion_tests {
    use super::*;
    use crate::model::{Consent, Platform, SessionStart};
    use std::{path::PathBuf, sync::Arc};
    struct Fixture {
        _dir: tempfile::TempDir,
        data: PathBuf,
        storage: Storage,
    }
    impl Fixture {
        fn new(max_entries: u64) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().join("data");
            let storage = Storage {
                ledger_dir: dir.path().join("ledger"),
                anchor_dir: dir.path().join("anchor"),
                max_entries,
            };
            Engine::initialize(&data, Limits::default(), &storage).unwrap();
            Self {
                _dir: dir,
                data,
                storage,
            }
        }
        fn open(&self) -> Engine {
            Engine::open(&self.data, Limits::default(), &self.storage).unwrap()
        }
        fn backup(&self, name: &str) -> PathBuf {
            let p = self._dir.path().join(name);
            fs::copy(self.data.join("metadata.redb"), &p).unwrap();
            p
        }
    }
    fn scope() -> Scope {
        Scope {
            tenant: "tenant".into(),
            project: "project".into(),
        }
    }
    fn session(n: u64) -> Session {
        Session {
            id: format!("{n:032x}"),
            scope: scope(),
            start: SessionStart {
                schema_version: 1,
                platform: Platform::Web,
                application: "test".into(),
                release: "1".into(),
                build_id: "1".into(),
                consent: Consent {
                    rum: true,
                    replay: false,
                },
            },
            created_at_ms: 1,
            expires_at_ms: 100,
            capability_hash: "a".repeat(64),
        }
    }
    fn absent(engine: &Engine) {
        assert!(
            engine
                .get_session(&scope(), &session(1).id, 10)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            engine.create_session(session(1)),
            Err(StoreError::Conflict)
        ));
    }
    #[test]
    fn old_data_restore_replays_current_deletions_even_before_session_existed() {
        let f = Fixture::new(10);
        let before = f.backup("before.redb");
        {
            let e = f.open();
            e.create_session(session(1)).unwrap();
        }
        let with_session = f.backup("with.redb");
        {
            let e = f.open();
            e.erase(&scope(), &session(1).id, 10).unwrap();
        }
        for backup in [with_session, before] {
            fs::copy(backup, f.data.join("metadata.redb")).unwrap();
            let e = f.open();
            absent(&e);
            e.erase(&scope(), &session(1).id, 11).unwrap();
            drop(e);
            absent(&f.open());
        }
    }
    #[test]
    fn ledger_and_anchor_before_metadata_commit_are_reconciled() {
        let f = Fixture::new(10);
        {
            let e = f.open();
            e.create_session(session(1)).unwrap();
            let mut g = e.write_gate().unwrap();
            g.as_mut()
                .unwrap()
                .append(&session_key(&scope(), &session(1).id), 10)
                .unwrap();
        }
        absent(&f.open());
    }
    #[test]
    fn ledger_commit_before_anchor_failure_poison_blocks_all_access_and_recovers() {
        let f = Fixture::new(10);
        let anchor = f.storage.anchor_dir.join("head.json");
        let saved = fs::read(&anchor).unwrap();
        {
            let e = f.open();
            e.create_session(session(1)).unwrap();
            fs::remove_file(&anchor).unwrap();
            assert!(e.erase(&scope(), &session(1).id, 10).is_err());
            assert!(!e.healthy());
            assert!(e.get_session(&scope(), &session(1).id, 10).is_err());
            assert!(e.create_session(session(2)).is_err());
        }
        assert!(Engine::open(&f.data, Limits::default(), &f.storage).is_err());
        let mut restored = crate::ledger::file(&anchor, true).unwrap();
        use std::io::Write;
        restored.write_all(&saved).unwrap();
        restored.sync_all().unwrap();
        drop(restored);
        absent(&f.open());
    }
    #[test]
    fn rollback_detected_by_anchor_and_by_newer_metadata() {
        let f = Fixture::new(10);
        let ledger = f.storage.ledger_dir.join("deletions.redb");
        let anchor = f.storage.anchor_dir.join("head.json");
        {
            let e = f.open();
            e.create_session(session(1)).unwrap();
        }
        let old = f._dir.path().join("old-ledger.redb");
        fs::copy(&ledger, &old).unwrap();
        let old_anchor = fs::read(&anchor).unwrap();
        {
            let e = f.open();
            e.erase(&scope(), &session(1).id, 10).unwrap();
        }
        fs::copy(&old, &ledger).unwrap();
        assert!(Engine::open(&f.data, Limits::default(), &f.storage).is_err());
        fs::write(&anchor, old_anchor).unwrap();
        assert!(Engine::open(&f.data, Limits::default(), &f.storage).is_err());
    }
    #[test]
    fn missing_artifacts_never_initialize_on_open() {
        for name in ["data", "ledger", "anchor"] {
            let f = Fixture::new(10);
            let path = match name {
                "data" => f.data.join("metadata.redb"),
                "ledger" => f.storage.ledger_dir.join("deletions.redb"),
                _ => f.storage.anchor_dir.join("head.json"),
            };
            fs::remove_file(&path).unwrap();
            assert!(Engine::open(&f.data, Limits::default(), &f.storage).is_err());
            assert!(!path.exists());
        }
    }
    #[test]
    fn permanent_identity_reservations_bound_future_deletion_capacity() {
        let f = Fixture::new(1);
        let e = f.open();
        e.create_session(session(1)).unwrap();
        assert!(matches!(
            e.create_session(session(2)),
            Err(StoreError::Quota)
        ));
        e.erase(&scope(), &session(1).id, 10).unwrap();
        assert!(matches!(
            e.create_session(session(2)),
            Err(StoreError::Quota)
        ));
        drop(e);
        absent(&f.open());
    }
    #[test]
    fn explicit_migration_preserves_legacy_tombstones() {
        let f = Fixture::new(10);
        {
            let e = f.open();
            e.create_session(session(1)).unwrap();
            e.erase(&scope(), &session(1).id, 10).unwrap();
            let tx = e.db.begin_write().unwrap();
            {
                let mut t = tx.open_table(ROWS).unwrap();
                t.remove("_deletion_head").unwrap();
            }
            tx.commit().unwrap();
        }
        fs::remove_dir_all(&f.storage.ledger_dir).unwrap();
        fs::remove_dir_all(&f.storage.anchor_dir).unwrap();
        assert!(Engine::open(&f.data, Limits::default(), &f.storage).is_err());
        Engine::migrate(&f.data, Limits::default(), &f.storage).unwrap();
        absent(&f.open());
        assert!(Engine::migrate(&f.data, Limits::default(), &f.storage).is_err());
    }
    #[test]
    fn migration_of_old_legacy_snapshot_replays_preexisting_current_ledger() {
        let f = Fixture::new(10);
        {
            let e = f.open();
            e.create_session(session(1)).unwrap();
            let tx = e.db.begin_write().unwrap();
            {
                let mut t = tx.open_table(ROWS).unwrap();
                t.remove("_deletion_head").unwrap();
            }
            tx.commit().unwrap();
        }
        let legacy = f.backup("legacy.redb");
        // Restore a valid checkpoint temporarily to produce a deletion newer than the legacy backup.
        {
            let e = Engine::open_raw(&f.data, Limits::default(), false).unwrap();
            let ledger = Ledger::open(&f.storage, false).unwrap();
            e.checkpoint(&ledger.head).unwrap();
        }
        {
            let e = f.open();
            e.erase(&scope(), &session(1).id, 10).unwrap();
        }
        fs::copy(legacy, f.data.join("metadata.redb")).unwrap();
        Engine::migrate(&f.data, Limits::default(), &f.storage).unwrap();
        absent(&f.open());
    }
    #[test]
    fn reads_share_gate_and_deletion_wins_concurrent_resume() {
        let f = Fixture::new(10);
        let e = Arc::new(f.open());
        e.create_session(session(1)).unwrap();
        let guard = e.gate().unwrap();
        let (send, recv) = std::sync::mpsc::channel();
        let reader = e.clone();
        let handle = std::thread::spawn(move || {
            send.send(
                reader
                    .get_session(&scope(), &session(1).id, 10)
                    .unwrap()
                    .is_some(),
            )
            .unwrap()
        });
        assert!(
            recv.recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
        );
        drop(guard);
        handle.join().unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let mut handles = Vec::new();
        for erase in [true, false] {
            let e = e.clone();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                if erase {
                    e.erase(&scope(), &session(1).id, 10)
                } else {
                    e.create_or_resume_session(session(1), 10).map(|_| ())
                }
            }));
        }
        barrier.wait();
        for h in handles {
            let _ = h.join().unwrap();
        }
        absent(&e);
    }
    #[cfg(unix)]
    #[test]
    fn witness_links_permissions_and_overlapping_directories_rejected() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        for hard in [false, true] {
            let f = Fixture::new(10);
            let anchor = f.storage.anchor_dir.join("head.json");
            let original = f._dir.path().join("original");
            fs::rename(&anchor, &original).unwrap();
            if hard {
                fs::hard_link(&original, &anchor).unwrap()
            } else {
                symlink(&original, &anchor).unwrap()
            };
            assert!(Engine::open(&f.data, Limits::default(), &f.storage).is_err());
        }
        let f = Fixture::new(10);
        fs::set_permissions(
            f.storage.ledger_dir.join("deletions.redb"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(Engine::open(&f.data, Limits::default(), &f.storage).is_err());
        let f = Fixture::new(10);
        let nested = Storage {
            ledger_dir: f.data.join("ledger"),
            ..f.storage.clone()
        };
        assert!(Engine::initialize(&f.data, Limits::default(), &nested).is_err());
    }
}
