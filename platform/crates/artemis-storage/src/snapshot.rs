//! Online snapshots: a consistent copy of a store's data directory taken
//! while it keeps writing, as VictoriaMetrics' `/snapshot/create` does.
//!
//! A snapshot lives in `<data_dir>/snapshots/<name>` on the same filesystem.
//! While the store holds its write lock it only hard-links the immutable
//! files (journal segments, sealed blocks), writes the small mutable ones
//! (manifests) from memory, and opens the files still growing (WALs),
//! noting how far they were written. After the lock is released, the WALs
//! are copied up to that point through the handles opened under the lock,
//! so a WAL rotated or a segment deleted meanwhile leaves the snapshot
//! intact; then every file is hashed into `snapshot.json` and the directory
//! is renamed into place. An operator copies the directory off the volume
//! and deletes it, since hard links keep deleted data on the disk.
//!
//! The directory is a data directory: `scripts/artemis_backup.py` verifies
//! it against `snapshot.json` and restores it to a fresh one.

use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::StorageError;

pub const DIRECTORY: &str = "snapshots";
pub const MANIFEST: &str = "snapshot.json";
const PARTIAL: &str = ".partial";

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub version: u32,
    /// `metrics`, `logs`, `traces` or `profiles`.
    pub kind: String,
    pub name: String,
    /// Unix seconds when the store's state was captured.
    pub created: u64,
    pub files: Vec<Entry>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// Relative to the snapshot (and to a restored data directory).
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

/// A snapshot being taken: [`Snapshot::link`], [`Snapshot::write`] and
/// [`Snapshot::grow`] under the store's lock, then [`Snapshot::finish`]
/// without it.
pub struct Snapshot {
    kind: String,
    name: String,
    created: u64,
    partial: PathBuf,
    target: PathBuf,
    files: Vec<String>,
    growing: Vec<(String, File, u64)>,
}

/// A name a snapshot can have: what [`Snapshot::begin`] gives, or what an
/// operator passes back to delete one.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn relative(path: &str) -> Result<(), StorageError> {
    if path.is_empty()
        || path.starts_with('/')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(StorageError::Corrupt("snapshot path must be relative"));
    }
    Ok(())
}

fn private_dir(path: &Path) -> Result<(), StorageError> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    Ok(())
}

fn sync_dir(path: &Path) -> Result<(), StorageError> {
    File::open(path)?.sync_all()?;
    Ok(())
}

impl Snapshot {
    /// Starts a snapshot of the `kind` store whose data directory is
    /// `data_dir`, named by the time (and a counter if that name is taken).
    pub fn begin(data_dir: &Path, kind: &str) -> Result<Self, StorageError> {
        let root = data_dir.join(DIRECTORY);
        private_dir(&root)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let stamp = civil(now);
        for attempt in 0..1000 {
            let name = if attempt == 0 {
                stamp.clone()
            } else {
                format!("{stamp}-{attempt}")
            };
            let target = root.join(&name);
            let partial = root.join(format!("{name}{PARTIAL}"));
            if target.try_exists()? || partial.try_exists()? {
                continue;
            }
            private_dir(&partial)?;
            return Ok(Self {
                kind: kind.to_owned(),
                name,
                created: now,
                partial,
                target,
                files: Vec::new(),
                growing: Vec::new(),
            });
        }
        Err(StorageError::Limit("too many snapshots with the same name"))
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    fn place(&self, path: &str) -> Result<PathBuf, StorageError> {
        relative(path)?;
        let destination = self.partial.join(path);
        if let Some(parent) = destination.parent() {
            private_dir(parent)?;
        }
        Ok(destination)
    }

    /// An immutable file, hard-linked: it costs no copy and survives the
    /// store deleting it.
    pub fn link(&mut self, source: &Path, path: &str) -> Result<(), StorageError> {
        fs::hard_link(source, self.place(path)?)?;
        self.files.push(path.to_owned());
        Ok(())
    }

    /// A small file taken from the store's memory (a manifest, a state).
    pub fn write(&mut self, path: &str, bytes: &[u8]) -> Result<(), StorageError> {
        let mut file = File::create(self.place(path)?)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        self.files.push(path.to_owned());
        Ok(())
    }

    /// A file still being appended to: copied up to `length` by
    /// [`Snapshot::finish`], through `file` opened now.
    pub fn grow(&mut self, source: &Path, length: u64, path: &str) -> Result<(), StorageError> {
        let file = File::open(source)?;
        self.place(path)?;
        self.growing.push((path.to_owned(), file, length));
        Ok(())
    }

    /// Copies the growing files, hashes everything, writes `snapshot.json`
    /// and puts the snapshot in place. Runs without the store's lock.
    pub fn finish(mut self) -> Result<Manifest, StorageError> {
        let result = self.complete();
        if result.is_err() {
            let _ = fs::remove_dir_all(&self.partial);
        }
        result
    }

    fn complete(&mut self) -> Result<Manifest, StorageError> {
        for (path, file, length) in std::mem::take(&mut self.growing) {
            let mut output = File::create(self.partial.join(&path))?;
            let copied = std::io::copy(&mut file.take(length), &mut output)?;
            if copied != length {
                return Err(StorageError::Corrupt(
                    "a growing file was shorter than noted",
                ));
            }
            output.sync_all()?;
            self.files.push(path);
        }
        self.files.sort();
        let mut entries = Vec::with_capacity(self.files.len());
        for path in &self.files {
            let (bytes, sha256) = hash(&self.partial.join(path))?;
            entries.push(Entry {
                path: path.clone(),
                bytes,
                sha256,
            });
        }
        let manifest = Manifest {
            version: 1,
            kind: self.kind.clone(),
            name: self.name.clone(),
            created: self.created,
            files: entries,
        };
        let bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|_| StorageError::Corrupt("could not encode snapshot manifest"))?;
        let mut file = File::create(self.partial.join(MANIFEST))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        sync_tree(&self.partial)?;
        fs::rename(&self.partial, &self.target)?;
        sync_dir(self.target.parent().unwrap_or(Path::new(".")))?;
        Ok(manifest)
    }
}

fn sync_tree(dir: &Path) -> Result<(), StorageError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            sync_tree(&entry.path())?;
        }
    }
    sync_dir(dir)
}

fn hash(path: &Path) -> Result<(u64, String), StorageError> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    let mut bytes = 0;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
        bytes += read as u64;
    }
    let hex = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((bytes, hex))
}

/// The finished snapshots of `data_dir`, oldest first.
pub fn list(data_dir: &Path) -> Result<Vec<Manifest>, StorageError> {
    let root = data_dir.join(DIRECTORY);
    let mut out = Vec::new();
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !valid_name(&name) {
            continue;
        }
        let Ok(bytes) = fs::read(entry.path().join(MANIFEST)) else {
            continue;
        };
        if let Ok(manifest) = serde_json::from_slice::<Manifest>(&bytes) {
            out.push(manifest);
        }
    }
    out.sort_by(|left, right| (left.created, &left.name).cmp(&(right.created, &right.name)));
    Ok(out)
}

/// Deletes a finished snapshot. False when there is none by that name.
pub fn delete(data_dir: &Path, name: &str) -> Result<bool, StorageError> {
    if !valid_name(name) {
        return Ok(false);
    }
    let root = data_dir.join(DIRECTORY);
    let path = root.join(name);
    if !path.join(MANIFEST).try_exists()? {
        return Ok(false);
    }
    fs::remove_dir_all(&path)?;
    sync_dir(&root)?;
    Ok(true)
}

/// Removes snapshots a crash left half-written.
pub fn remove_partial(data_dir: &Path) -> Result<(), StorageError> {
    let root = data_dir.join(DIRECTORY);
    let Ok(entries) = fs::read_dir(&root) else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_string_lossy().ends_with(PARTIAL) {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

/// `YYYYMMDDTHHMMSSZ` for Unix seconds `secs`.
fn civil(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rest = secs % 86_400;
    // Howard Hinnant's days-to-civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_utc_timestamps() {
        assert_eq!(civil(0), "19700101T000000Z");
        assert_eq!(civil(1_795_634_056), "20261125T191416Z");
        assert!(valid_name("20261125T191416Z-2"));
        assert!(!valid_name("../x"));
        assert!(!valid_name("x.partial"));
    }

    #[test]
    fn a_snapshot_keeps_what_was_there_when_it_began() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        fs::write(data.join("segment"), b"immutable").unwrap();
        let mut wal = File::create(data.join("wal")).unwrap();
        wal.write_all(b"first|").unwrap();
        let mut snapshot = Snapshot::begin(data, "logs").unwrap();
        snapshot.link(&data.join("segment"), "segment").unwrap();
        snapshot.write("manifest.json", b"{}").unwrap();
        snapshot.grow(&data.join("wal"), 6, "wal").unwrap();
        // The store goes on: appends, rotates the WAL, deletes the segment.
        wal.write_all(b"second").unwrap();
        fs::rename(data.join("wal"), data.join("old-wal")).unwrap();
        fs::write(data.join("wal"), b"new").unwrap();
        fs::remove_file(data.join("segment")).unwrap();
        let manifest = snapshot.finish().unwrap();
        let taken = data.join(DIRECTORY).join(&manifest.name);
        assert_eq!(fs::read(taken.join("segment")).unwrap(), b"immutable");
        assert_eq!(fs::read(taken.join("wal")).unwrap(), b"first|");
        assert_eq!(
            manifest
                .files
                .iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            ["manifest.json", "segment", "wal"]
        );
        assert_eq!(list(data).unwrap(), [manifest]);
        let second = Snapshot::begin(data, "logs").unwrap();
        assert_ne!(second.name(), list(data).unwrap()[0].name);
        drop(second);
        remove_partial(data).unwrap();
        assert!(!delete(data, "nonexistent").unwrap());
        let name = list(data).unwrap()[0].name.clone();
        assert!(delete(data, &name).unwrap());
        assert!(list(data).unwrap().is_empty());
        assert!(fs::read_dir(data.join(DIRECTORY)).unwrap().next().is_none());
    }

    #[test]
    fn a_path_outside_the_snapshot_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut snapshot = Snapshot::begin(dir.path(), "logs").unwrap();
        assert!(snapshot.write("../escape", b"x").is_err());
        assert!(snapshot.write("/abs", b"x").is_err());
        assert!(snapshot.write("a//b", b"x").is_err());
    }
}
