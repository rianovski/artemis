use std::{
    fs::Metadata,
    io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use tokio::{
    fs::File,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, BufReader, SeekFrom},
};

const ANCHOR_BYTES: usize = 64;
const ROTATION_SCAN_LIMIT: usize = 1024;

#[cfg(unix)]
type FileId = (u64, u64);
#[cfg(not(unix))]
type FileId = Option<std::time::SystemTime>;

fn file_id(metadata: &Metadata) -> FileId {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (metadata.dev(), metadata.ino())
    }
    #[cfg(not(unix))]
    metadata.created().ok()
}

#[cfg(unix)]
fn open_scoped(path: &Path, root: &Path) -> io::Result<std::fs::File> {
    use rustix::fs::{Mode, OFlags, open, openat};
    use std::path::Component;

    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid scoped log path");
    let mut parts = path
        .strip_prefix(root)
        .map_err(|_| invalid())?
        .components()
        .peekable();
    let directory = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut fd = open(root, directory, Mode::empty())?;
    while let Some(Component::Normal(part)) = parts.next() {
        if parts.peek().is_none() {
            let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            return Ok(std::fs::File::from(openat(fd, part, flags, Mode::empty())?));
        }
        fd = openat(fd, part, directory, Mode::empty())?;
    }
    Err(invalid())
}

async fn open_file(path: PathBuf, scope: Option<&Path>) -> io::Result<File> {
    let scope = scope.map(Path::to_owned);
    let file = tokio::task::spawn_blocking(move || {
        #[cfg(not(unix))]
        if scope.is_none() && !std::fs::symlink_metadata(&path)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "log source is not a file",
            ));
        }
        #[cfg(unix)]
        let file = {
            use rustix::fs::{Mode, OFlags};
            if let Some(root) = scope {
                open_scoped(&path, &root)?
            } else {
                std::fs::File::from(rustix::fs::open(
                    &path,
                    OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )?)
            }
        };
        #[cfg(not(unix))]
        let file = std::fs::File::open(&path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "log source is not a file",
            ));
        }
        Ok::<_, io::Error>(file)
    })
    .await??;
    Ok(File::from_std(file))
}

struct Reader {
    file: BufReader<File>,
    id: FileId,
    offset: u64,
    partial: Vec<u8>,
    discarding: bool,
    anchor: Option<Vec<u8>>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Position {
    id: FileId,
    offset: u64,
    partial: Vec<u8>,
    discarding: bool,
    anchor: Vec<u8>,
}

#[derive(Clone, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cursor {
    initialized: bool,
    position: Option<Position>,
}

impl Cursor {
    pub fn within_limit(&self, limit: usize) -> bool {
        self.position.as_ref().is_none_or(|position| {
            self.initialized
                && position.anchor.len() as u64 == position.offset.min(ANCHOR_BYTES as u64)
                && position.partial.len() <= limit
                && position.partial.len() as u64 <= position.offset
                && (!position.discarding || position.partial.is_empty())
        })
    }
}

enum Line {
    Complete(Vec<u8>),
    Discarded,
    Eof,
    Budget,
}

impl Reader {
    async fn open(mut file: File, from_end: bool, durable: bool) -> io::Result<Self> {
        let id = file_id(&file.metadata().await?);
        let mut anchor = durable.then(Vec::new);
        let (offset, discarding) = if from_end {
            let offset = file.seek(SeekFrom::End(0)).await?;
            if offset == 0 {
                (0, false)
            } else if let Some(anchor) = &mut anchor {
                *anchor = read_anchor(&mut file, offset).await?;
                (offset, anchor.last() != Some(&b'\n'))
            } else {
                file.seek(SeekFrom::Start(offset - 1)).await?;
                let last = file.read_u8().await?;
                (offset, last != b'\n')
            }
        } else {
            if durable {
                file.seek(SeekFrom::Start(0)).await?;
            }
            (0, false)
        };
        Ok(Self {
            file: BufReader::new(file),
            id,
            offset,
            partial: Vec::new(),
            discarding,
            anchor,
        })
    }

    async fn resume(file: &mut File, position: &Position) -> io::Result<bool> {
        let metadata = file.metadata().await?;
        Ok(file_id(&metadata) == position.id
            && metadata.len() >= position.offset
            && read_anchor(file, position.offset).await? == position.anchor)
    }

    fn from_position(file: File, position: Position) -> Self {
        Self {
            file: BufReader::new(file),
            id: position.id,
            offset: position.offset,
            partial: position.partial,
            discarding: position.discarding,
            anchor: Some(position.anchor),
        }
    }

    fn position(&self) -> Option<Position> {
        Some(Position {
            id: self.id,
            offset: self.offset,
            partial: self.partial.clone(),
            discarding: self.discarding,
            anchor: self.anchor.clone()?,
        })
    }

    async fn line(&mut self, budget: &mut usize, limit: usize) -> io::Result<Line> {
        while *budget > 0 {
            let bytes = self.file.fill_buf().await?;
            if bytes.is_empty() {
                return Ok(Line::Eof);
            }
            let available = bytes.len().min(*budget);
            let end = bytes[..available].iter().position(|byte| *byte == b'\n');
            let content = end.unwrap_or(available);
            if !self.discarding {
                if self.partial.len() + content > limit {
                    self.partial.clear();
                    self.discarding = true;
                } else {
                    self.partial.extend_from_slice(&bytes[..content]);
                }
            }
            let consumed = content + usize::from(end.is_some());
            if let Some(anchor) = &mut self.anchor {
                let tail = &bytes[consumed.saturating_sub(ANCHOR_BYTES)..consumed];
                let trim = (anchor.len() + tail.len()).saturating_sub(ANCHOR_BYTES);
                anchor.drain(..trim);
                anchor.extend_from_slice(tail);
            }
            self.file.consume(consumed);
            self.offset += consumed as u64;
            *budget -= consumed;
            if end.is_some() {
                return Ok(if std::mem::take(&mut self.discarding) {
                    Line::Discarded
                } else {
                    Line::Complete(std::mem::take(&mut self.partial))
                });
            }
        }
        Ok(Line::Budget)
    }
}

async fn read_anchor(file: &mut File, offset: u64) -> io::Result<Vec<u8>> {
    let count = offset.min(ANCHOR_BYTES as u64);
    let mut bytes = vec![0; count as usize];
    file.seek(SeekFrom::Start(offset - count)).await?;
    file.read_exact(&mut bytes).await?;
    Ok(bytes)
}

async fn rotated_file(
    path: &Path,
    scope: Option<&Path>,
    position: &Position,
) -> io::Result<Option<File>> {
    let Some(parent) = path.parent() else {
        return Ok(None);
    };
    let mut entries = match tokio::fs::read_dir(parent).await {
        Ok(entries) => entries,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    for _ in 0..ROTATION_SCAN_LIMIT {
        let Some(entry) = entries.next_entry().await? else {
            break;
        };
        let Ok(metadata) = entry.metadata().await else {
            continue;
        };
        if !metadata.is_file() || file_id(&metadata) != position.id || entry.path() == path {
            continue;
        }
        let Ok(mut file) = open_file(entry.path(), scope).await else {
            continue;
        };
        if Reader::resume(&mut file, position).await? {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

#[derive(Default)]
pub(crate) struct Tail {
    reader: Option<Reader>,
    initialized: bool,
    durable: bool,
    resume: Option<Position>,
}

#[derive(Default)]
pub(crate) struct Batch {
    pub lines: Vec<FileLine>,
    pub read_error: bool,
    pub recovery_gap: bool,
}

pub(crate) enum FileLine {
    Data(Vec<u8>),
    Discarded,
    Truncated,
}

impl Tail {
    pub fn durable(cursor: Cursor) -> Self {
        Self {
            reader: None,
            initialized: cursor.initialized,
            durable: true,
            resume: cursor.position,
        }
    }

    pub fn cursor(&self) -> Cursor {
        Cursor {
            initialized: self.initialized,
            position: self
                .reader
                .as_ref()
                .and_then(Reader::position)
                .or_else(|| self.resume.clone()),
        }
    }

    pub fn has_open_file(&self) -> bool {
        self.reader.is_some()
    }

    async fn open(
        &mut self,
        path: &Path,
        scope: Option<&Path>,
        from_beginning: bool,
    ) -> io::Result<bool> {
        let mut current = open_file(path.to_owned(), scope).await;
        let mut gap = false;
        if let Some(position) = &self.resume {
            if let Ok(file) = &mut current
                && Reader::resume(file, position).await?
            {
                self.reader = Some(Reader::from_position(current?, self.resume.take().unwrap()));
                return Ok(false);
            }
            if let Some(file) = rotated_file(path, scope, position).await? {
                self.reader = Some(Reader::from_position(file, self.resume.take().unwrap()));
                return Ok(false);
            }
            gap = true;
        }
        self.reader =
            Some(Reader::open(current?, !self.initialized && !from_beginning, self.durable).await?);
        self.initialized = true;
        self.resume = None;
        Ok(gap)
    }

    pub async fn read(
        &mut self,
        path: &Path,
        scope: Option<&Path>,
        from_beginning: bool,
        max_line_bytes: usize,
        max_records: usize,
    ) -> io::Result<Batch> {
        let mut batch = Batch::default();
        if self.reader.is_none() && self.open(path, scope, from_beginning).await? {
            batch.recovery_gap = true;
            batch.lines.push(FileLine::Truncated);
        }
        let Some(reader) = self.reader.as_mut() else {
            unreachable!();
        };
        let lookup = tokio::fs::symlink_metadata(path).await;
        let metadata = match lookup {
            Ok(metadata) if metadata.is_file() => Some(metadata),
            Ok(_) => None,
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let same_file = metadata
            .as_ref()
            .is_some_and(|metadata| file_id(metadata) == reader.id);
        if same_file
            && metadata
                .as_ref()
                .is_some_and(|metadata| metadata.len() < reader.offset)
        {
            reader.file.seek(SeekFrom::Start(0)).await?;
            if reader.discarding || !reader.partial.is_empty() {
                batch.lines.push(FileLine::Discarded);
            }
            batch.lines.push(FileLine::Truncated);
            reader.offset = 0;
            reader.partial.clear();
            reader.discarding = false;
            if let Some(anchor) = &mut reader.anchor {
                anchor.clear();
            }
        }
        let mut budget = max_records * (max_line_bytes + 1);
        for _ in 0..max_records {
            match reader.line(&mut budget, max_line_bytes).await {
                Ok(Line::Complete(line)) => batch.lines.push(FileLine::Data(line)),
                Ok(Line::Discarded) => batch.lines.push(FileLine::Discarded),
                Ok(Line::Eof) => {
                    if !same_file {
                        if reader.discarding || !reader.partial.is_empty() {
                            batch.lines.push(FileLine::Discarded);
                        }
                        if scope.is_some() && metadata.is_none() {
                            reader.partial.clear();
                            reader.discarding = false;
                            self.resume = reader.position();
                        }
                        self.reader = None;
                    }
                    break;
                }
                Ok(Line::Budget) => break,
                Err(_) => {
                    batch.read_error = true;
                    break;
                }
            }
        }
        Ok(batch)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    struct Directory(PathBuf);

    impl Directory {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("artemis-log-tail-{:016x}", fastrand::u64(..)));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn data(batch: Batch) -> Vec<Vec<u8>> {
        assert!(!batch.read_error);
        assert!(!batch.recovery_gap);
        batch
            .lines
            .into_iter()
            .map(|line| match line {
                FileLine::Data(bytes) => bytes,
                _ => panic!("unexpected incomplete line"),
            })
            .collect()
    }

    #[tokio::test]
    async fn unscoped_opens_reject_symlinks_and_non_regular_files_without_blocking() {
        let directory = Directory::new();
        let regular = directory.0.join("regular.log");
        let link = directory.0.join("linked.log");
        let fifo = directory.0.join("fifo.log");
        std::fs::write(&regular, b"expected\n").unwrap();
        std::os::unix::fs::symlink(&regular, &link).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg("-m")
                .arg("600")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );

        for path in [&link, &fifo, &directory.0] {
            assert!(
                tokio::time::timeout(
                    std::time::Duration::from_secs(1),
                    open_file(path.clone(), None),
                )
                .await
                .expect("unsafe source must not block opening")
                .is_err()
            );
        }
        let mut file = open_file(regular, None).await.unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, b"expected\n");
    }

    #[tokio::test]
    async fn unscoped_rotation_drains_old_file_and_rejects_symlink_replacement() {
        let directory = Directory::new();
        let path = directory.0.join("current.log");
        let outside = directory.0.join("protected.txt");
        std::fs::write(&path, b"first\nlast-old\n").unwrap();
        std::fs::write(&outside, b"must-not-export\n").unwrap();
        let mut tail = Tail::default();
        assert_eq!(
            data(tail.read(&path, None, true, 64, 1).await.unwrap()),
            [b"first".to_vec()]
        );

        std::fs::rename(&path, directory.0.join("current.log.1")).unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        assert_eq!(
            data(tail.read(&path, None, true, 64, 8).await.unwrap()),
            [b"last-old".to_vec()]
        );
        assert!(!tail.has_open_file());
        assert!(tail.read(&path, None, true, 64, 8).await.is_err());

        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"new\n").unwrap();
        assert_eq!(
            data(tail.read(&path, None, true, 64, 8).await.unwrap()),
            [b"new".to_vec()]
        );
    }

    #[tokio::test]
    async fn durable_unscoped_cursor_resumes_rotated_file_then_reads_replacement() {
        let directory = Directory::new();
        let path = directory.0.join("current.log");
        std::fs::write(&path, b"first\nlast-old\n").unwrap();
        let mut tail = Tail::durable(Cursor::default());
        assert_eq!(
            data(tail.read(&path, None, true, 64, 1).await.unwrap()),
            [b"first".to_vec()]
        );
        let cursor = tail.cursor();
        drop(tail);

        std::fs::rename(&path, directory.0.join("current.log.1")).unwrap();
        std::fs::write(&path, b"new\n").unwrap();
        let mut tail = Tail::durable(cursor);
        assert_eq!(
            data(tail.read(&path, None, true, 64, 8).await.unwrap()),
            [b"last-old".to_vec()]
        );
        assert!(!tail.has_open_file());
        assert_eq!(
            data(tail.read(&path, None, true, 64, 8).await.unwrap()),
            [b"new".to_vec()]
        );
    }

    #[test]
    fn scoped_opens_reject_symlink_files_and_directories() {
        let root =
            std::env::temp_dir().join(format!("artemis-scoped-logs-{:016x}", fastrand::u64(..)));
        let inside = root.join("inside");
        let outside = root.join("outside");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("0.log"), "protected").unwrap();
        std::fs::write(inside.join("valid.log"), "expected").unwrap();
        std::os::unix::fs::symlink(&outside, inside.join("linked-parent")).unwrap();
        std::os::unix::fs::symlink(outside.join("0.log"), inside.join("linked.log")).unwrap();
        assert!(open_scoped(&inside.join("valid.log"), &inside).is_ok());
        assert!(open_scoped(&inside.join("linked.log"), &inside).is_err());
        assert!(open_scoped(&inside.join("linked-parent/0.log"), &inside).is_err());
        assert!(open_scoped(&inside.join("../outside/0.log"), &inside).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
