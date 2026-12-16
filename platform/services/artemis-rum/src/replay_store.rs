use super::*;
use crate::{model::Platform, replay::*};
use std::{
    io::{Read, Write},
    path::PathBuf,
};

pub(super) struct Blobs {
    path: PathBuf,
}

fn private_file(metadata: &fs::Metadata) -> Result<()> {
    if !metadata.is_file() {
        return Err(StoreError::Storage);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.permissions().mode() & 0o077 != 0
            || metadata.uid() != rustix::process::geteuid().as_raw()
            || metadata.nlink() != 1
        {
            return Err(StoreError::Storage);
        }
    }
    Ok(())
}

impl Blobs {
    pub(super) fn open(path: &Path) -> Result<Self> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(path) {
            Ok(()) => File::open(path.parent().ok_or(StoreError::Storage)?)
                .and_then(|f| f.sync_all())
                .map_err(storage)?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(storage(e)),
        }
        let meta = fs::symlink_metadata(path).map_err(storage)?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(StoreError::Storage);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if meta.permissions().mode() & 0o077 != 0
                || meta.uid() != rustix::process::geteuid().as_raw()
            {
                return Err(StoreError::Storage);
            }
        }
        Ok(Self {
            path: path.to_owned(),
        })
    }

    pub(super) fn sync(&self) -> Result<()> {
        File::open(&self.path)
            .and_then(|f| f.sync_all())
            .map_err(storage)
    }

    fn file(&self, id: &str, extension: &str) -> Result<PathBuf> {
        if !crate::model::valid_id(id) {
            return Err(StoreError::Storage);
        }
        Ok(self.path.join(format!("{id}.{extension}")))
    }

    fn publish(&self, id: &str, bytes: &[u8]) -> Result<()> {
        let temporary = self.file(id, "tmp")?;
        let final_path = self.file(id, "gz")?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary).map_err(storage)?;
        file.write_all(bytes).map_err(storage)?;
        file.sync_all().map_err(storage)?;
        // link publishes without replacing another immutable blob on an ID collision.
        fs::hard_link(&temporary, &final_path).map_err(storage)?;
        fs::remove_file(&temporary).map_err(storage)?;
        self.sync()
    }

    fn read(&self, chunk: &Chunk) -> Result<Vec<u8>> {
        if chunk.compressed_bytes == 0
            || chunk.compressed_bytes > MAX_COMPRESSED_BYTES
            || chunk.decoded_bytes == 0
            || chunk.decoded_bytes > MAX_DECODED_BYTES
        {
            return Err(StoreError::Storage);
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
            );
        }
        let file = options
            .open(self.file(&chunk.blob_id, "gz")?)
            .map_err(storage)?;
        let metadata = file.metadata().map_err(storage)?;
        private_file(&metadata)?;
        if metadata.len() != chunk.compressed_bytes as u64 {
            return Err(StoreError::Storage);
        }
        let mut bytes = Vec::with_capacity(chunk.compressed_bytes);
        file.take((MAX_COMPRESSED_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(storage)?;
        if bytes.len() != chunk.compressed_bytes || sha256(&bytes) != chunk.compressed_sha256 {
            return Err(StoreError::Storage);
        }
        Ok(bytes)
    }

    pub(super) fn remove(&self, id: &str) -> Result<()> {
        match fs::remove_file(self.file(id, "gz")?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(storage(e)),
        }
    }
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn random_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(storage)?;
    let value: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    if !crate::model::valid_id(&value) {
        return Err(StoreError::Storage);
    }
    Ok(value)
}

#[derive(Serialize, Deserialize)]
struct ReplayState {
    next: u64,
    checkpoint: u64,
    codec: Codec,
    privacy_policy_version: u16,
}

#[derive(Serialize, Deserialize)]
struct ReplayDedup {
    digest: String,
    cursor: String,
}

fn require_session(
    table: &impl ReadableTable<&'static str, &'static [u8]>,
    scope: &Scope,
    id: &str,
) -> Result<Session> {
    let key = session_key(scope, id);
    if table
        .get(format!("t:{key}").as_str())
        .map_err(storage)?
        .is_some()
    {
        return Err(StoreError::NotFound);
    }
    let session: Session = decode(
        table
            .get(format!("s:{key}").as_str())
            .map_err(storage)?
            .ok_or(StoreError::NotFound)?
            .value(),
    )?;
    session.validate().map_err(StoreError::Invalid)?;
    if session.scope != *scope || session.id != id {
        return Err(StoreError::Storage);
    }
    Ok(session)
}

impl Engine {
    pub fn append_replay(
        &self,
        scope: &Scope,
        id: &str,
        batch: &ReplayBatch,
        now_ms: u64,
    ) -> Result<ReplayReceipt> {
        let _guard = self.write_gate()?;
        validate_scope(scope)?;
        if !crate::model::valid_id(id) {
            return Err(StoreError::Invalid("session ID"));
        }
        batch.validate().map_err(StoreError::Invalid)?;
        let raw = encode(batch)?;
        let digest = sha256(&raw);
        let key = session_key(scope, id);
        let stream = format!("{key}{}:{:020}", batch.stream_id, batch.epoch);
        let dk = format!("v:{stream}:{}", batch.batch_id);
        let nk = format!("x:{stream}");
        let tx = self.db.begin_write().map_err(storage)?;
        let receipt;
        {
            let mut table = tx.open_table(ROWS).map_err(storage)?;
            let session = require_session(&table, scope, id)?;
            if now_ms >= session.expires_at_ms {
                return Err(StoreError::NotFound);
            }
            if !session.start.consent.replay || session.start.platform != Platform::Web {
                return Err(StoreError::Invalid("web replay consent required"));
            }
            if let Some(value) = table.get(dk.as_str()).map_err(storage)? {
                let previous: ReplayDedup = decode(value.value())?;
                if previous.digest != digest {
                    return Err(StoreError::Conflict);
                }
                let chunk: Chunk = decode(
                    table
                        .get(format!("r:{key}{}", previous.cursor).as_str())
                        .map_err(storage)?
                        .ok_or(StoreError::Storage)?
                        .value(),
                )?;
                self.blobs.read(&chunk)?;
                return Ok(ReplayReceipt {
                    chunk,
                    duplicate: true,
                });
            }
            let old_state = table
                .get(nk.as_str())
                .map_err(storage)?
                .map(|v| v.value().to_vec());
            let state: Option<ReplayState> = old_state.as_ref().map(|v| decode(v)).transpose()?;
            let expected = state.as_ref().map_or(0, |s| s.next);
            if batch.first_sequence < expected {
                return Err(StoreError::Conflict);
            }
            let gap = batch.first_sequence > expected;
            if state.is_none()
                && (!batch.checkpoint || batch.first_sequence != 0 || batch.gap_reason.is_some())
            {
                return Err(StoreError::Invalid(
                    "new replay epoch requires checkpoint at zero",
                ));
            }
            if gap && (!batch.checkpoint || batch.gap_reason.is_none()) {
                return Err(StoreError::Gap {
                    expected,
                    received: batch.first_sequence,
                });
            }
            if !gap && batch.gap_reason.is_some() {
                return Err(StoreError::Invalid("gap reason without gap"));
            }
            if let Some(state) = state
                && (state.codec != batch.codec
                    || state.privacy_policy_version != batch.privacy_policy_version
                    || (!batch.checkpoint && state.checkpoint != batch.checkpoint_sequence))
            {
                return Err(StoreError::Conflict);
            }
            let next = batch.first_sequence + batch.events.len() as u64;
            let state = ReplayState {
                next,
                checkpoint: batch.checkpoint_sequence,
                codec: batch.codec,
                privacy_policy_version: batch.privacy_policy_version,
            };
            let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            gzip.write_all(&raw).map_err(storage)?;
            let compressed = gzip.finish().map_err(storage)?;
            if compressed.len() > MAX_COMPRESSED_BYTES {
                return Err(StoreError::Invalid("compressed replay byte limit"));
            }
            let chunk = Chunk {
                blob_id: random_id()?,
                batch_id: batch.batch_id.clone(),
                stream_id: batch.stream_id.clone(),
                epoch: batch.epoch,
                codec: batch.codec,
                privacy_policy_version: batch.privacy_policy_version,
                first_sequence: batch.first_sequence,
                last_sequence: next - 1,
                checkpoint: batch.checkpoint,
                checkpoint_sequence: batch.checkpoint_sequence,
                gap_from_sequence: gap.then_some(expected),
                gap_reason: batch.gap_reason,
                received_at_ms: now_ms,
                compressed_bytes: compressed.len(),
                decoded_bytes: raw.len(),
                sha256: digest.clone(),
                compressed_sha256: sha256(&compressed),
            };
            let cursor = chunk.cursor();
            let ck = format!("r:{key}{cursor}");
            let ok = format!("o:{}", chunk.blob_id);
            if table.get(ok.as_str()).map_err(storage)?.is_some() {
                return Err(StoreError::Storage);
            }
            let rows = [
                (ck.clone(), encode(&chunk)?),
                (ok, encode(&ck)?),
                (dk, encode(&ReplayDedup { digest, cursor })?),
                (nk.clone(), encode(&state)?),
            ];
            let charge = rows
                .iter()
                .map(|(k, v)| (k.len() + v.len()) as u64)
                .sum::<u64>()
                + compressed.len() as u64
                - old_state
                    .as_ref()
                    .map_or(0, |v| (nk.len() + v.len()) as u64);
            let uk = format!("u:{key}");
            let bk = format!("b:{}", project(scope));
            let mut usage: Usage = decode(
                table
                    .get(uk.as_str())
                    .map_err(storage)?
                    .ok_or(StoreError::Storage)?
                    .value(),
            )?;
            let mut budget: Budget = decode(
                table
                    .get(bk.as_str())
                    .map_err(storage)?
                    .ok_or(StoreError::Storage)?
                    .value(),
            )?;
            if usage.replay_chunks >= MAX_CHUNKS_PER_SESSION
                || charge > self.limits.max_project_bytes.saturating_sub(budget.bytes)
            {
                return Err(StoreError::Quota);
            }
            usage.replay_chunks += 1;
            usage.bytes += charge;
            budget.bytes += charge;
            for (k, v) in rows {
                table.insert(k.as_str(), v.as_slice()).map_err(storage)?;
            }
            table
                .insert(uk.as_str(), encode(&usage)?.as_slice())
                .map_err(storage)?;
            table
                .insert(bk.as_str(), encode(&budget)?.as_slice())
                .map_err(storage)?;
            // No receipt or readable metadata exists before the blob and its directory are synced.
            if let Err(error) = self.blobs.publish(&chunk.blob_id, &compressed) {
                self.healthy.store(false, Ordering::Release);
                return Err(error);
            }
            receipt = ReplayReceipt {
                chunk,
                duplicate: false,
            };
        }
        if tx.commit().is_err() {
            // The commit may have reached disk. Keep the blob and require recovery before retry.
            self.healthy.store(false, Ordering::Release);
            return Err(StoreError::Storage);
        }
        Ok(receipt)
    }

    pub fn replay_chunks(
        &self,
        scope: &Scope,
        id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<ReplayPage> {
        let _guard = self.gate()?;
        validate_scope(scope)?;
        if !crate::model::valid_id(id)
            || !(1..=100).contains(&limit)
            || after.is_some_and(|v| !valid_cursor(v))
        {
            return Err(StoreError::Invalid("replay page parameters"));
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        require_session(&table, scope, id)?;
        let prefix = format!("r:{}", session_key(scope, id));
        let start = format!("{prefix}{}", after.unwrap_or(""));
        let mut chunks = Vec::new();
        let mut more = false;
        for row in table
            .range(start.as_str()..end(&prefix).as_str())
            .map_err(storage)?
        {
            let (k, v) = row.map_err(storage)?;
            if after.is_some() && k.value() == start {
                continue;
            }
            if chunks.len() == limit {
                more = true;
                break;
            }
            let chunk: Chunk = decode(v.value())?;
            if k.value() != format!("{prefix}{}", chunk.cursor()) {
                return Err(StoreError::Storage);
            }
            chunks.push(chunk);
        }
        let next_cursor = if more {
            chunks.last().map(Chunk::cursor)
        } else {
            None
        };
        Ok(ReplayPage {
            chunks,
            next_cursor,
            complete: !more,
        })
    }

    pub fn replay_chunk(&self, scope: &Scope, id: &str, blob_id: &str) -> Result<Vec<u8>> {
        let _guard = self.gate()?;
        validate_scope(scope)?;
        if !crate::model::valid_id(id) || !crate::model::valid_id(blob_id) {
            return Err(StoreError::Invalid("replay identity"));
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        require_session(&table, scope, id)?;
        let key: String = decode(
            table
                .get(format!("o:{blob_id}").as_str())
                .map_err(storage)?
                .ok_or(StoreError::NotFound)?
                .value(),
        )?;
        if !key.starts_with(&format!("r:{}", session_key(scope, id))) {
            return Err(StoreError::NotFound);
        }
        let chunk: Chunk = decode(
            table
                .get(key.as_str())
                .map_err(storage)?
                .ok_or(StoreError::Storage)?
                .value(),
        )?;
        if chunk.blob_id != blob_id {
            return Err(StoreError::Storage);
        }
        let bytes = self.blobs.read(&chunk)?;
        let raw = artemis_protocol::decompress(&bytes, Some("gzip"), MAX_DECODED_BYTES)
            .map_err(storage)?;
        if raw.len() != chunk.decoded_bytes || sha256(&raw) != chunk.sha256 {
            return Err(StoreError::Storage);
        }
        Ok(raw)
    }

    pub(super) fn recover_replay(&self) -> Result<()> {
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        // Remove interrupted temporary publications before checking the final file's link count.
        for entry in fs::read_dir(&self.blobs.path).map_err(storage)? {
            let entry = entry.map_err(storage)?;
            let name = entry.file_name();
            let name = name.to_str().ok_or(StoreError::Storage)?;
            if let Some(id) = name.strip_suffix(".tmp") {
                if !crate::model::valid_id(id) {
                    return Err(StoreError::Storage);
                }
                fs::remove_file(entry.path()).map_err(storage)?;
            }
        }
        for entry in fs::read_dir(&self.blobs.path).map_err(storage)? {
            let entry = entry.map_err(storage)?;
            let name = entry.file_name();
            let id = name
                .to_str()
                .and_then(|n| n.strip_suffix(".gz"))
                .filter(|id| crate::model::valid_id(id))
                .ok_or(StoreError::Storage)?;
            if table
                .get(format!("o:{id}").as_str())
                .map_err(storage)?
                .is_none()
            {
                fs::remove_file(entry.path()).map_err(storage)?;
            }
        }
        self.blobs.sync()?;
        for row in table.range("r:".."r;").map_err(storage)? {
            let (k, v) = row.map_err(storage)?;
            let chunk: Chunk = decode(v.value())?;
            let owner: String = decode(
                table
                    .get(format!("o:{}", chunk.blob_id).as_str())
                    .map_err(storage)?
                    .ok_or(StoreError::Storage)?
                    .value(),
            )?;
            if owner != k.value() {
                return Err(StoreError::Storage);
            }
            self.blobs.read(&chunk)?;
        }
        for row in table.range("o:".."o;").map_err(storage)? {
            let (k, v) = row.map_err(storage)?;
            let owner: String = decode(v.value())?;
            let chunk: Chunk = decode(
                table
                    .get(owner.as_str())
                    .map_err(storage)?
                    .ok_or(StoreError::Storage)?
                    .value(),
            )?;
            if k.value() != format!("o:{}", chunk.blob_id) {
                return Err(StoreError::Storage);
            }
        }
        Ok(())
    }
}
