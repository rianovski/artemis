//! Independent deletion witness. Parent directories and their backup policy are operator owned.
use crate::engine::{Result, StoreError};
use redb::{Database, ReadableDatabase, TableDefinition};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};
const ROWS: TableDefinition<&str, &[u8]> = TableDefinition::new("deletions_v1");
#[derive(Clone, Debug)]
pub struct Storage {
    pub ledger_dir: PathBuf,
    pub anchor_dir: PathBuf,
    pub max_entries: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Head {
    pub identity: String,
    pub sequence: u64,
    pub hash: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub key: String,
    pub at_ms: u64,
    pub head: Head,
}
pub(crate) struct Ledger {
    db: Database,
    anchor: PathBuf,
    pub head: Head,
    max_entries: u64,
}
fn err<E>(_: E) -> StoreError {
    StoreError::Storage
}
pub(crate) fn directory(path: &Path, create: bool) -> Result<()> {
    if create {
        let mut b = fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(path).map_err(err)?;
    }
    let m = fs::symlink_metadata(path).map_err(err)?;
    if !m.is_dir() || m.file_type().is_symlink() {
        return Err(StoreError::Invalid("storage directory type"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if m.permissions().mode() & 0o077 != 0 || m.uid() != rustix::process::geteuid().as_raw() {
            return Err(StoreError::Invalid("storage directory permissions"));
        }
    }
    Ok(())
}
pub(crate) fn file(path: &Path, create: bool) -> Result<File> {
    let mut o = OpenOptions::new();
    o.read(true).write(true).create_new(create);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600).custom_flags(
            (rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::NONBLOCK
                | rustix::fs::OFlags::CLOEXEC)
                .bits() as i32,
        );
    }
    let f = o.open(path).map_err(err)?;
    let m = f.metadata().map_err(err)?;
    if !m.is_file() {
        return Err(StoreError::Invalid("storage file type"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if m.nlink() != 1
            || m.permissions().mode() & 0o077 != 0
            || m.uid() != rustix::process::geteuid().as_raw()
        {
            return Err(StoreError::Invalid("storage file permissions"));
        }
    }
    Ok(f)
}
fn bytes<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(err)
}
fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    if bytes.len() > 4096 {
        return Err(StoreError::Storage);
    }
    serde_json::from_slice(bytes).map_err(err)
}
fn hash(previous: &Head, key: &str, at_ms: u64) -> Result<String> {
    let v = bytes(&(previous, key, at_ms))?;
    Ok(Sha256::digest(v)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}
fn valid_key(key: &str) -> bool {
    let mut parts = key.split(':');
    for _ in 0..3 {
        let Some(part) = parts.next() else {
            return false;
        };
        if part.is_empty()
            || part.len() > 512
            || part.len() % 2 != 0
            || !part
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return false;
        }
    }
    parts.next() == Some("") && parts.next().is_none()
}
impl Storage {
    pub(crate) fn validate(&self, data: &Path, create: bool) -> Result<()> {
        if self.max_entries == 0
            || self.max_entries > 100_000
            || self.ledger_dir.as_os_str().is_empty()
            || self.anchor_dir.as_os_str().is_empty()
        {
            return Err(StoreError::Invalid("deletion storage configuration"));
        }
        for p in [data, self.ledger_dir.as_path(), self.anchor_dir.as_path()] {
            directory(p, create)?;
        }
        let p = [
            data.canonicalize().map_err(err)?,
            self.ledger_dir.canonicalize().map_err(err)?,
            self.anchor_dir.canonicalize().map_err(err)?,
        ];
        for i in 0..3 {
            for j in i + 1..3 {
                if p[i].starts_with(&p[j]) || p[j].starts_with(&p[i]) {
                    return Err(StoreError::Invalid("storage directories overlap"));
                }
            }
        }
        Ok(())
    }
}
impl Ledger {
    pub fn open(storage: &Storage, initialize: bool) -> Result<Self> {
        let f = file(&storage.ledger_dir.join("deletions.redb"), initialize)?;
        let db = Database::builder()
            .set_cache_size(1024 * 1024)
            .create_with_backend(redb::backends::FileBackend::new(f).map_err(err)?)
            .map_err(err)?;
        let anchor = storage.anchor_dir.join("head.json");
        if initialize {
            let mut random = [0u8; 32];
            getrandom::fill(&mut random).map_err(err)?;
            let head = Head {
                identity: random.iter().map(|b| format!("{b:02x}")).collect(),
                sequence: 0,
                hash: "0".repeat(64),
            };
            let tx = db.begin_write().map_err(err)?;
            {
                let mut t = tx.open_table(ROWS).map_err(err)?;
                t.insert("head", bytes(&head)?.as_slice()).map_err(err)?;
            }
            tx.commit().map_err(err)?;
            let mut f = file(&anchor, true)?;
            f.write_all(&bytes(&head)?).map_err(err)?;
            f.sync_all().map_err(err)?;
            File::open(&storage.ledger_dir)
                .and_then(|f| f.sync_all())
                .map_err(err)?;
            File::open(&storage.anchor_dir)
                .and_then(|f| f.sync_all())
                .map_err(err)?;
        }
        let tx = db.begin_read().map_err(err)?;
        let t = tx.open_table(ROWS).map_err(err)?;
        let head: Head = decode(
            t.get("head")
                .map_err(err)?
                .ok_or(StoreError::Storage)?
                .value(),
        )?;
        if head.sequence > storage.max_entries {
            return Err(StoreError::Quota);
        }
        let mut previous = Head {
            identity: head.identity.clone(),
            sequence: 0,
            hash: "0".repeat(64),
        };
        let mut count = 0u64;
        for row in t.range("e:".."e;").map_err(err)? {
            if count >= storage.max_entries {
                return Err(StoreError::Quota);
            }
            let (k, v) = row.map_err(err)?;
            let e: Entry = decode(v.value())?;
            if !valid_key(&e.key)
                || t.get(format!("i:{}", e.key).as_str())
                    .map_err(err)?
                    .map(|v| decode::<u64>(v.value()))
                    .transpose()?
                    != Some(e.head.sequence)
                || e.head.identity != previous.identity
                || e.head.sequence != previous.sequence + 1
                || e.head.hash != hash(&previous, &e.key, e.at_ms)?
                || k.value() != format!("e:{:020}", e.head.sequence)
            {
                return Err(StoreError::Storage);
            }
            previous = e.head.clone();
            count += 1;
        }
        if previous != head {
            return Err(StoreError::Storage);
        }
        let mut indexes = 0u64;
        for row in t.range("i:".."i;").map_err(err)? {
            if indexes >= storage.max_entries {
                return Err(StoreError::Quota);
            }
            let (key, value) = row.map_err(err)?;
            let sequence: u64 = decode(value.value())?;
            let entry: Entry = decode(
                t.get(format!("e:{sequence:020}").as_str())
                    .map_err(err)?
                    .ok_or(StoreError::Storage)?
                    .value(),
            )?;
            if key.value() != format!("i:{}", entry.key) {
                return Err(StoreError::Storage);
            }
            indexes += 1;
        }
        if indexes != count {
            return Err(StoreError::Storage);
        }
        let mut data = Vec::new();
        file(&anchor, false)?
            .take(4097)
            .read_to_end(&mut data)
            .map_err(err)?;
        let anchored: Head = decode(&data)?;
        drop(t);
        drop(tx);
        let ledger = Self {
            db,
            anchor,
            head,
            max_entries: storage.max_entries,
        };
        if !ledger.accepts(&anchored)? {
            return Err(StoreError::Storage);
        }
        if anchored != ledger.head {
            ledger.anchor()?;
        }
        Ok(ledger)
    }
    pub fn contains(&self, key: &str) -> Result<bool> {
        let tx = self.db.begin_read().map_err(err)?;
        let table = tx.open_table(ROWS).map_err(err)?;
        Ok(table
            .get(format!("i:{key}").as_str())
            .map_err(err)?
            .is_some())
    }
    pub fn entry(&self, sequence: u64) -> Result<Entry> {
        if sequence == 0 || sequence > self.head.sequence {
            return Err(StoreError::Storage);
        }
        let tx = self.db.begin_read().map_err(err)?;
        let table = tx.open_table(ROWS).map_err(err)?;
        decode(
            table
                .get(format!("e:{sequence:020}").as_str())
                .map_err(err)?
                .ok_or(StoreError::Storage)?
                .value(),
        )
    }
    pub fn accepts(&self, head: &Head) -> Result<bool> {
        if head.identity != self.head.identity || head.sequence > self.head.sequence {
            return Ok(false);
        }
        Ok(if head.sequence == 0 {
            head.hash == "0".repeat(64)
        } else {
            self.entry(head.sequence)?.head == *head
        })
    }
    pub fn append(&mut self, key: &str, at_ms: u64) -> Result<()> {
        if !valid_key(key) {
            return Err(StoreError::Invalid("deletion identity encoding"));
        }
        if self.contains(key)? {
            return Ok(());
        }
        if self.head.sequence >= self.max_entries {
            return Err(StoreError::Quota);
        }
        let head = Head {
            identity: self.head.identity.clone(),
            sequence: self.head.sequence + 1,
            hash: hash(&self.head, key, at_ms)?,
        };
        let entry = Entry {
            key: key.into(),
            at_ms,
            head: head.clone(),
        };
        let tx = self.db.begin_write().map_err(err)?;
        {
            let mut t = tx.open_table(ROWS).map_err(err)?;
            t.insert(
                format!("e:{:020}", head.sequence).as_str(),
                bytes(&entry)?.as_slice(),
            )
            .map_err(err)?;
            t.insert(
                format!("i:{key}").as_str(),
                bytes(&head.sequence)?.as_slice(),
            )
            .map_err(err)?;
            t.insert("head", bytes(&head)?.as_slice()).map_err(err)?;
        }
        tx.commit().map_err(err)?;
        self.head = head;
        self.anchor()
    }
    fn anchor(&self) -> Result<()> {
        // One replacement slot bounds leftovers across repeated crashes. Only a
        // private regular file from this storage owner may be discarded.
        let path = self.anchor.with_file_name("head.next");
        if fs::symlink_metadata(&path).is_ok() {
            drop(file(&path, false)?);
            fs::remove_file(&path).map_err(err)?;
        }
        let mut f = file(&path, true)?;
        f.write_all(&bytes(&self.head)?).map_err(err)?;
        f.sync_all().map_err(err)?;
        // Reject substituted anchor files before replacing their directory entry.
        drop(file(&self.anchor, false)?);
        fs::rename(path, &self.anchor).map_err(err)?;
        File::open(self.anchor.parent().ok_or(StoreError::Storage)?)
            .and_then(|f| f.sync_all())
            .map_err(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn corrupt_identity_index_chain_and_oversized_records_are_rejected() {
        for corrupt in 0..3 {
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().join("data");
            let storage = Storage {
                ledger_dir: dir.path().join("ledger"),
                anchor_dir: dir.path().join("anchor"),
                max_entries: 2,
            };
            storage.validate(&data, true).unwrap();
            {
                let mut ledger = Ledger::open(&storage, true).unwrap();
                ledger.append("61:62:63:", 1).unwrap();
                let tx = ledger.db.begin_write().unwrap();
                {
                    let mut table = tx.open_table(ROWS).unwrap();
                    match corrupt {
                        0 => {
                            table.insert("i:61:62:63:", b"2".as_slice()).unwrap();
                        }
                        1 => {
                            table.remove("e:00000000000000000001").unwrap();
                        }
                        _ => {
                            table
                                .insert("e:00000000000000000001", vec![b' '; 4097].as_slice())
                                .unwrap();
                        }
                    }
                }
                tx.commit().unwrap();
            }
            assert!(Ledger::open(&storage, false).is_err());
        }
    }
}
