use std::{collections::BTreeSet, path::PathBuf};

use artemis_config::{LogFormat, LogsConfig};
use artemis_storage::{Journal, Options, SnapshotBlock, Source, StorageError};
use bytes::Bytes;
use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{log_cri::Cri, log_journal, log_kubernetes::Target, log_tail};

const HEADER_BYTES: usize = 7;
const MAX_STATE_BYTES: usize = 1 << 20;
const MAX_BODY_BYTES: usize = 1 << 20;
const MAX_RECORD_BYTES: usize = HEADER_BYTES + MAX_STATE_BYTES + MAX_BODY_BYTES;

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Position {
    File {
        cursor: log_tail::Cursor,
        cri: Cri,
    },
    Journal(Option<log_journal::Position>),
    Kubernetes {
        target: Target,
        cursor: log_tail::Cursor,
        cri: Cri,
    },
    Ebpf,
}

#[derive(Clone)]
pub(crate) struct Pending {
    pub count: u64,
    pub body: Bytes,
}

pub(crate) struct Saved {
    pub position: Position,
    pub pending: Option<Pending>,
}

pub(crate) struct LogSpool {
    journal: Journal,
    sources: Vec<Option<Saved>>,
}

impl LogSpool {
    pub fn open(
        dir: PathBuf,
        config: &LogsConfig,
        authorization: Option<&HeaderValue>,
        node_name: Option<&str>,
    ) -> Result<Self, StorageError> {
        let mut sources: Vec<_> = (0..config.source_slots()).map(|_| None).collect();
        let options = Options {
            max_record_bytes: MAX_RECORD_BYTES,
            max_wal_bytes: 16 << 20,
            max_segment_bytes: MAX_RECORD_BYTES,
            max_segments: sources.len(),
            ..Options::default()
        };
        let journal = Journal::open(
            dir,
            &identity(config, authorization, node_name),
            options,
            |row| {
                let (index, entry) = decode(row.payload, config)?;
                if let Source::Snapshot { partition, .. } = row.source
                    && (partition != index as i64 || sources[index].is_some())
                {
                    return Err(StorageError::Corrupt(
                        "invalid log spool snapshot partition",
                    ));
                }
                sources[index] = Some(entry);
                Ok(())
            },
        )?;
        let mut targets = BTreeSet::new();
        for entry in sources.iter().flatten() {
            if let Position::Kubernetes { target, .. } = &entry.position
                && !targets.insert(target)
            {
                return Err(StorageError::Corrupt(
                    "duplicate Kubernetes log spool target",
                ));
            }
        }
        Ok(Self { journal, sources })
    }

    pub fn get(&self, index: usize) -> Option<&Saved> {
        self.sources[index].as_ref()
    }

    fn commit(&mut self, index: usize, entry: Saved) -> Result<(), StorageError> {
        let bytes = encode(index, &entry)?;
        if self.journal.needs_checkpoint(bytes.len()) {
            let blocks = self
                .sources
                .iter()
                .enumerate()
                .filter_map(|(index, entry)| entry.as_ref().map(|entry| (index, entry)))
                .map(|(index, entry)| {
                    Ok(SnapshotBlock {
                        partition: index as i64,
                        payload: encode(index, entry)?,
                    })
                })
                .collect::<Result<Vec<_>, StorageError>>()?;
            self.journal.checkpoint(&blocks)?;
        }
        self.journal.append(&bytes)?;
        self.sources[index] = Some(entry);
        Ok(())
    }

    pub async fn save(
        slot: &mut Option<Self>,
        index: usize,
        position: Position,
        pending: Option<Pending>,
    ) -> Result<(), StorageError> {
        let Some(mut spool) = slot.take() else {
            return Ok(());
        };
        if pending.is_none()
            && spool
                .get(index)
                .is_some_and(|entry| entry.pending.is_none() && entry.position == position)
        {
            *slot = Some(spool);
            return Ok(());
        }
        let (spool, result) = tokio::task::spawn_blocking(move || {
            let result = spool.commit(index, Saved { position, pending });
            (spool, result)
        })
        .await
        .map_err(|_| StorageError::Poisoned)?;
        *slot = Some(spool);
        result
    }
}

fn encode(index: usize, entry: &Saved) -> Result<Vec<u8>, StorageError> {
    let position = serde_json::to_vec(&entry.position)
        .map_err(|_| StorageError::Corrupt("cannot encode log spool position"))?;
    let (count, body) = entry.pending.as_ref().map_or((0, &[][..]), |pending| {
        (pending.count, pending.body.as_ref())
    });
    if position.len() > MAX_STATE_BYTES || body.len() > MAX_BODY_BYTES {
        return Err(StorageError::Limit("log spool entry exceeds byte budget"));
    }
    let mut bytes = Vec::with_capacity(HEADER_BYTES + position.len() + body.len());
    bytes.push(index as u8);
    bytes.extend_from_slice(&(count as u16).to_le_bytes());
    bytes.extend_from_slice(&(position.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&position);
    bytes.extend_from_slice(body);
    Ok(bytes)
}

fn decode(bytes: &[u8], config: &LogsConfig) -> Result<(usize, Saved), StorageError> {
    let invalid = || StorageError::Corrupt("invalid log spool record");
    let (header, bytes) = bytes.split_at_checked(HEADER_BYTES).ok_or_else(invalid)?;
    let index = usize::from(header[0]);
    let count = u16::from_le_bytes(header[1..3].try_into().expect("two-byte count"));
    let length = u32::from_le_bytes(header[3..7].try_into().expect("four-byte length")) as usize;
    let (state, body) = bytes.split_at_checked(length).ok_or_else(invalid)?;
    let fixed_sources = config.file.len() + config.journal.len();
    let ebpf_start = config.ebpf_start_slot();
    let max_records = if index < ebpf_start {
        config.limits.batch_records
    } else {
        artemis_protocol::MAX_EBPF_CAPTURE_ROWS + 1
    };
    if index >= config.source_slots()
        || usize::from(count) > max_records
        || (count == 0) != body.is_empty()
        || length > MAX_STATE_BYTES
        || body.len() > MAX_BODY_BYTES
    {
        return Err(invalid());
    }
    let position = serde_json::from_slice(state).map_err(|_| invalid())?;
    let valid = match &position {
        Position::File { cursor, cri } => {
            index < config.file.len()
                && cursor.within_limit(config.limits.max_line_bytes)
                && cri.within_limit(config.limits.max_line_bytes)
        }
        Position::Journal(position) => {
            (config.file.len()..fixed_sources).contains(&index)
                && position.as_ref().is_none_or(log_journal::Position::valid)
        }
        Position::Kubernetes {
            target,
            cursor,
            cri,
        } => {
            (fixed_sources..ebpf_start).contains(&index)
                && config
                    .kubernetes
                    .as_ref()
                    .is_some_and(|source| target.valid(source))
                && cursor.within_limit(config.limits.max_line_bytes)
                && cri.within_limit(config.limits.max_line_bytes)
        }
        Position::Ebpf => index >= ebpf_start,
    };
    if !valid {
        return Err(invalid());
    }
    let pending = (count != 0).then(|| Pending {
        count: u64::from(count),
        body: Bytes::copy_from_slice(body),
    });
    Ok((index, Saved { position, pending }))
}

fn identity(
    config: &LogsConfig,
    authorization: Option<&HeaderValue>,
    node_name: Option<&str>,
) -> String {
    let mut hash = Sha256::new();
    hash.update(b"artemis-agent-log-spool-v1\0");
    let mut add = |bytes: &[u8]| {
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    add(config.exporter_url.as_str().as_bytes());
    add(authorization.map_or(&[][..], HeaderValue::as_bytes));
    add(&(config.limits.max_line_bytes as u64).to_le_bytes());
    add(&(config.limits.batch_records as u64).to_le_bytes());
    for source in &config.file {
        add(&[
            b'f',
            match source.format {
                LogFormat::Text => 0,
                LogFormat::Json => 1,
                LogFormat::Cri => 2,
            },
        ]);
        add(source.name.as_bytes());
        add(source.path.as_os_str().as_encoded_bytes());
    }
    for source in &config.journal {
        add(b"j");
        add(source.name.as_bytes());
        add(source.unit.as_bytes());
    }
    if let Some(source) = &config.kubernetes {
        add(b"k");
        add(source.root.as_os_str().as_encoded_bytes());
        add(&(source.max_files as u64).to_le_bytes());
        add(node_name.unwrap_or("").as_bytes());
        for namespace in &source.namespaces {
            add(namespace.as_bytes());
        }
    }
    for source in &config.ebpf {
        add(b"e");
        add(source.service_name.as_bytes());
        add(source.socket.as_os_str().as_encoded_bytes());
        add(source.kind.wire_name().as_bytes());
    }
    format!("{:x}", hash.finalize())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_recovers_pending_batches_and_idle_source_positions() {
        let config = artemis_config::AgentConfig::parse(
            r#"
[logs]
exporter_url = "http://127.0.0.1:4318/v1/logs"
[[logs.file]]
path = "/first.log"
name = "first"
[[logs.file]]
path = "/second.log"
name = "second"
"#,
        )
        .unwrap()
        .logs
        .unwrap();
        let root = std::env::temp_dir().join(format!(
            "artemis-log-spool-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        let mut spool = LogSpool::open(root.clone(), &config, None, None).unwrap();
        let position = Position::File {
            cursor: log_tail::Cursor::default(),
            cri: Cri::default(),
        };
        spool
            .commit(
                1,
                Saved {
                    position: position.clone(),
                    pending: None,
                },
            )
            .unwrap();
        let body = Bytes::from(vec![0x5a; MAX_BODY_BYTES]);
        for _ in 0..17 {
            spool
                .commit(
                    0,
                    Saved {
                        position: position.clone(),
                        pending: Some(Pending {
                            count: 2,
                            body: body.clone(),
                        }),
                    },
                )
                .unwrap();
        }
        assert_eq!(spool.journal.segment_count(), 2);
        drop(spool);

        let mut spool = LogSpool::open(root.clone(), &config, None, None).unwrap();
        let pending = spool.get(0).unwrap().pending.as_ref().unwrap();
        assert_eq!(pending.count, 2);
        assert_eq!(pending.body, body);
        let idle = spool.get(1).unwrap();
        assert!(idle.position == position && idle.pending.is_none());
        spool
            .commit(
                0,
                Saved {
                    position,
                    pending: None,
                },
            )
            .unwrap();
        drop(spool);

        let spool = LogSpool::open(root.clone(), &config, None, None).unwrap();
        assert!(spool.get(0).unwrap().pending.is_none());
        drop(spool);
        std::fs::remove_dir_all(root).unwrap();
    }
}
