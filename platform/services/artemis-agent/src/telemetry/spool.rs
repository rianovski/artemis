use std::{collections::BTreeMap, path::PathBuf};

use artemis_config::PipelineLimits;
use artemis_storage::{Journal, Options, SnapshotBlock, Source, StorageError};
use bytes::Bytes;

const HEADER: usize = 12;
const MAX_BODY_BYTES: usize = 1_048_576;
const MAX_QUEUE_BYTES: usize = 67_108_864;
const MAX_QUEUE_ITEMS: usize = 1024;

pub(super) struct Spool {
    journal: Journal,
    pending: BTreeMap<u64, (usize, Bytes)>,
}

impl Spool {
    pub(super) fn open(
        root: PathBuf,
        identity: &str,
        limits: &PipelineLimits,
    ) -> Result<Self, StorageError> {
        let mut pending = BTreeMap::<u64, (usize, Bytes)>::new();
        let mut bytes = 0;
        let options = Options {
            max_record_bytes: MAX_BODY_BYTES + HEADER,
            max_wal_bytes: 16_777_216,
            max_segment_bytes: MAX_BODY_BYTES + HEADER,
            max_segments: MAX_QUEUE_ITEMS,
            ..Options::default()
        };
        let journal = Journal::open(root, identity, options, |record| {
            let (id, rest) = record
                .payload
                .split_at_checked(8)
                .ok_or(StorageError::Corrupt("invalid metrics spool record"))?;
            let id = u64::from_le_bytes(id.try_into().expect("eight-byte record ID"));
            if rest.is_empty() {
                let Source::Wal { sequence } = record.source else {
                    return Err(StorageError::Corrupt(
                        "invalid metrics spool snapshot acknowledgement",
                    ));
                };
                let Some((head, (_, body))) = pending.first_key_value() else {
                    return Err(StorageError::Corrupt(
                        "metrics spool acknowledgement with empty queue",
                    ));
                };
                if *head != id || id >= sequence {
                    return Err(StorageError::Corrupt(
                        "metrics spool acknowledgement out of order",
                    ));
                }
                bytes -= body.len();
                pending.pop_first();
                return Ok(());
            }
            let (count, body) = rest
                .split_at_checked(4)
                .ok_or(StorageError::Corrupt("invalid metrics spool record length"))?;
            let samples =
                u32::from_le_bytes(count.try_into().expect("four-byte sample count")) as usize;
            let valid_id = match record.source {
                Source::Wal { sequence } => id == sequence,
                Source::Snapshot {
                    through_sequence,
                    partition,
                } => id <= through_sequence && partition == 0,
            };
            if !valid_id
                || id == 0
                || pending
                    .last_key_value()
                    .is_some_and(|(previous, _)| id <= *previous)
                || !(1..=10_000).contains(&samples)
                || !(1..=MAX_BODY_BYTES).contains(&body.len())
            {
                return Err(StorageError::Corrupt("invalid metrics spool batch"));
            }
            if pending.len() == MAX_QUEUE_ITEMS || bytes + body.len() > MAX_QUEUE_BYTES {
                return Err(StorageError::Limit(
                    "metrics spool recovery budget exceeded",
                ));
            }
            bytes += body.len();
            pending.insert(id, (samples, Bytes::copy_from_slice(body)));
            Ok(())
        })?;
        if bytes > limits.queue_bytes
            || pending.len() > limits.queue_items
            || pending.values().any(|(samples, body)| {
                *samples > limits.batch_samples || body.len() > limits.batch_bytes
            })
        {
            return Err(StorageError::Limit(
                "configured limits cannot hold recovered metrics",
            ));
        }
        Ok(Self { journal, pending })
    }

    pub(super) fn replay(&self) -> impl Iterator<Item = (u64, usize, Bytes)> + '_ {
        self.pending
            .iter()
            .map(|(&id, (samples, body))| (id, *samples, body.clone()))
    }

    pub(super) fn push(&mut self, samples: usize, body: Bytes) -> Result<u64, StorageError> {
        let id = self
            .journal
            .sequence()
            .checked_add(1)
            .ok_or(StorageError::Limit("metrics spool sequence exhausted"))?;
        self.append(&encode(id, samples, &body))?;
        self.pending.insert(id, (samples, body));
        Ok(id)
    }

    pub(super) fn acknowledge(&mut self, id: u64) -> Result<(), StorageError> {
        if self.pending.first_key_value().map(|(&head, _)| head) != Some(id) {
            return Err(StorageError::Corrupt(
                "metrics spool acknowledgement out of order",
            ));
        }
        self.append(&id.to_le_bytes())?;
        self.pending.pop_first();
        Ok(())
    }

    fn append(&mut self, record: &[u8]) -> Result<(), StorageError> {
        if self.journal.needs_checkpoint(record.len()) {
            let blocks: Vec<_> = self
                .pending
                .iter()
                .map(|(&id, (samples, body))| SnapshotBlock {
                    partition: 0,
                    payload: encode(id, *samples, body),
                })
                .collect();
            self.journal.checkpoint(&blocks)?;
        }
        self.journal.append(record)?;
        Ok(())
    }
}

fn encode(id: u64, samples: usize, body: &[u8]) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(HEADER + body.len());
    encoded.extend_from_slice(&id.to_le_bytes());
    encoded.extend_from_slice(&(samples as u32).to_le_bytes());
    encoded.extend_from_slice(body);
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_preserves_pending_order_and_acknowledgements() {
        let root = std::env::temp_dir().join(format!(
            "artemis-metrics-spool-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        let limits = PipelineLimits {
            batch_bytes: MAX_BODY_BYTES,
            ..PipelineLimits::default()
        };
        let body = Bytes::from(vec![0x5a; MAX_BODY_BYTES]);
        let identity = "metrics-spool-checkpoint-test";
        let mut spool = Spool::open(root.clone(), identity, &limits).unwrap();
        for _ in 0..14 {
            let id = spool.push(1, body.clone()).unwrap();
            spool.acknowledge(id).unwrap();
        }
        let head = spool.push(2, body.clone()).unwrap();
        let tail = spool.push(3, body.clone()).unwrap();
        assert_eq!(spool.journal.segment_count(), 1);
        drop(spool);

        let mut recovered = Spool::open(root.clone(), identity, &limits).unwrap();
        assert_eq!(
            recovered.replay().collect::<Vec<_>>(),
            [(head, 2, body.clone()), (tail, 3, body.clone())]
        );
        assert!(recovered.acknowledge(tail).is_err());
        recovered.acknowledge(head).unwrap();
        drop(recovered);

        let recovered = Spool::open(root.clone(), identity, &limits).unwrap();
        assert_eq!(recovered.replay().collect::<Vec<_>>(), [(tail, 3, body)]);
        drop(recovered);
        std::fs::remove_dir_all(root).unwrap();
    }
}
