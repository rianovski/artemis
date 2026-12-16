use std::{collections::BTreeSet, path::PathBuf};

use artemis_config::TraceConfig;
use artemis_protocol::otlp_traces::TraceId;
use artemis_storage::{Journal, Options, SnapshotBlock, Source, StorageError};
use bytes::Bytes;
use prost::Message;
use reqwest::header::HeaderValue;
use sha2::{Digest, Sha256};

use super::{
    buffer::{Accepted, Buffer, Pending},
    model::{Candidate, Facts, Frame, Prepared},
};

const MAX_TIMESTAMP_MS: u64 = (1 << 48) - 1;
const MAX_COMPLETED: usize = 8;
const COMPLETION_WAIT_MS: u64 = 2;

#[derive(Default)]
pub(super) struct Queue {
    pub(super) buffer: Buffer,
    pub(super) last_at: u64,
    pub(super) syncs: u64,
    journal: Option<Journal>,
    completed: usize,
    completed_bytes: usize,
    completion_deadline: Option<u64>,
}

impl Queue {
    pub(super) fn open(
        path: PathBuf,
        config: &TraceConfig,
        authorization: Option<&HeaderValue>,
    ) -> Result<Self, StorageError> {
        let mut queue = Self::default();
        let max_record_bytes = config.limits.queue_bytes + config.limits.queue_items * 96 + 64;
        let max_decisions = config.tail.as_ref().map_or(0, |tail| tail.max_traces);
        let options = Options {
            max_record_bytes,
            max_wal_bytes: (16 << 20).max(max_record_bytes as u64 + 1024),
            max_segment_bytes: max_record_bytes + max_decisions * 40 + 1024,
            max_segments: 1,
            ..Options::default()
        };
        let journal = Journal::open(path, &identity(config, authorization), options, |row| {
            match row.source {
                Source::Snapshot { partition: 0, .. } => {
                    let snapshot = Snapshot::decode(row.payload).map_err(|_| corrupt())?;
                    queue.last_at = snapshot.at;
                    queue.buffer = snapshot.restore(config)?;
                }
                Source::Snapshot { .. } => return Err(corrupt()),
                Source::Wal { .. } => queue.replay(row.payload, config)?,
            }
            Ok(())
        })?;
        queue.journal = Some(journal);
        Ok(queue)
    }

    pub(super) fn submit(
        &mut self,
        now: u64,
        mut prepared: Prepared,
        config: &TraceConfig,
    ) -> Result<Option<Accepted>, StorageError> {
        if !self
            .buffer
            .check(&mut prepared, config, self.completed, self.completed_bytes)
        {
            return Ok(None);
        }
        if self.journal.is_some() && !prepared.candidates.is_empty() {
            let admission = Admission {
                candidates: prepared
                    .candidates
                    .iter()
                    .map(SavedCandidate::from)
                    .collect(),
            };
            self.append(now, Some(Operation::Admit(admission)))?;
        }
        Ok(Some(self.buffer.insert(now, prepared, config)))
    }

    pub(super) fn advance(
        &mut self,
        now: u64,
        config: &TraceConfig,
        drain: bool,
    ) -> Result<usize, StorageError> {
        let Some(tail) = &config.tail else {
            return Ok(0);
        };
        if !self.buffer.decision_due(now, drain) {
            self.buffer.expire(now);
            return Ok(0);
        }
        if self.journal.is_some() {
            self.append(now, Some(Operation::Decide(drain)))?;
        }
        Ok(self.buffer.decide(now, tail, drain))
    }

    pub(super) fn front(&self) -> Option<Frame> {
        self.buffer.front(self.completed)
    }

    pub(super) fn complete(&mut self, now: u64) {
        if self.journal.is_none() {
            self.buffer.finish();
            return;
        }
        // Keep the completed prefix in the queue until its WAL records sync,
        // so a checkpoint taken before the write still contains those frames.
        let frame = &self.buffer.ready[self.completed];
        self.completed += 1;
        self.completed_bytes += frame.body.len();
        self.completion_deadline
            .get_or_insert(now.saturating_add(COMPLETION_WAIT_MS));
    }

    pub(super) fn completion_deadline(&self) -> Option<u64> {
        self.completion_deadline
    }

    pub(super) fn flush_completed(&mut self, now: u64, force: bool) -> Result<(), StorageError> {
        if self
            .completion_deadline
            .is_some_and(|at| at <= now || force)
            || self.completed >= MAX_COMPLETED
        {
            self.append(self.last_at, None)?;
        }
        Ok(())
    }

    fn append(&mut self, at: u64, operation: Option<Operation>) -> Result<(), StorageError> {
        let journal = self.journal.as_mut().expect("durable queue has a journal");
        let completion_records = self.buffer.ready.iter().take(self.completed).map(|frame| {
            Record {
                at: self.last_at,
                operation: Some(Operation::Finish(Receipt::from(frame))),
            }
            .encode_to_vec()
        });
        let admission_or_decision = operation.map(|operation| {
            Record {
                at,
                operation: Some(operation),
            }
            .encode_to_vec()
        });
        let records: Vec<_> = completion_records.chain(admission_or_decision).collect();
        let mut payloads = [&[][..]; MAX_COMPLETED + 1];
        for (slot, record) in payloads.iter_mut().zip(&records) {
            *slot = record;
        }
        let payloads = &payloads[..records.len()];
        if journal.needs_checkpoint_batch(payloads) {
            journal.checkpoint(&[SnapshotBlock {
                partition: 0,
                payload: Snapshot::capture(self.last_at, &self.buffer).encode_to_vec(),
            }])?;
        }
        journal.append_batch(payloads)?;
        self.syncs += 1;
        for _ in 0..self.completed {
            self.buffer.finish();
        }
        self.completed = 0;
        self.completed_bytes = 0;
        self.completion_deadline = None;
        self.last_at = at;
        Ok(())
    }

    fn replay(&mut self, bytes: &[u8], config: &TraceConfig) -> Result<(), StorageError> {
        let Record { at, operation } = Record::decode(bytes).map_err(|_| corrupt())?;
        if !(1..=MAX_TIMESTAMP_MS).contains(&at) || at < self.last_at {
            return Err(corrupt());
        }
        match operation.ok_or_else(corrupt)? {
            Operation::Admit(admission) => {
                self.buffer.expire(at);
                if self.buffer.decision_due(at, false)
                    || admission.candidates.is_empty()
                    || admission.candidates.len() > config.limits.queue_items
                    || (config.tail.is_none() && admission.candidates.len() != 1)
                {
                    return Err(corrupt());
                }
                let mut ids = BTreeSet::new();
                let mut prepared = Prepared {
                    candidates: Vec::with_capacity(admission.candidates.len()),
                    filtered: 0,
                    sampled_out: 0,
                };
                for candidate in admission.candidates {
                    let candidate = candidate.restore(config)?;
                    if candidate
                        .trace
                        .as_ref()
                        .is_some_and(|(id, _)| !ids.insert(*id))
                    {
                        return Err(corrupt());
                    }
                    prepared.candidates.push(candidate);
                }
                if !self.buffer.check(&mut prepared, config, 0, 0) || prepared.sampled_out != 0 {
                    return Err(corrupt());
                }
                self.buffer.insert(at, prepared, config);
            }
            Operation::Decide(drain) => {
                let tail = config.tail.as_ref().ok_or_else(corrupt)?;
                if !self.buffer.decision_due(at, drain) {
                    return Err(corrupt());
                }
                self.buffer.decide(at, tail, drain);
            }
            Operation::Finish(receipt) => {
                if !self
                    .buffer
                    .ready
                    .front()
                    .is_some_and(|frame| receipt.matches(frame))
                {
                    return Err(corrupt());
                }
                self.buffer.finish();
            }
        }
        self.last_at = at;
        Ok(())
    }
}

fn identity(config: &TraceConfig, authorization: Option<&HeaderValue>) -> String {
    let mut hash = Sha256::new();
    hash.update(b"artemis-agent-trace-spool-v1\0");
    let mut add = |bytes: &[u8]| {
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    add(config.exporter_url.as_str().as_bytes());
    add(authorization.map_or(&[], HeaderValue::as_bytes));
    for value in [
        config.limits.queue_items,
        config.limits.queue_bytes,
        config.limits.max_request_bytes,
    ] {
        add(&(value as u64).to_le_bytes());
    }
    if let Some(tail) = &config.tail {
        for value in [
            tail.decision_wait_ms,
            tail.decision_ttl_ms,
            tail.max_traces as u64,
            u64::from(tail.sample_errors),
            tail.min_duration_ms.unwrap_or(0),
            u64::from(tail.fallback_sample_ppm),
        ] {
            add(&value.to_le_bytes());
        }
    }
    format!("{:x}", hash.finalize())
}

fn corrupt() -> StorageError {
    StorageError::Corrupt("invalid trace spool record")
}

fn trace_id(bytes: &[u8]) -> Result<TraceId, StorageError> {
    let id: TraceId = bytes.try_into().map_err(|_| corrupt())?;
    if id == [0; 16] {
        return Err(corrupt());
    }
    Ok(id)
}

#[derive(Message)]
struct Record {
    #[prost(uint64, tag = "1")]
    at: u64,
    #[prost(oneof = "Operation", tags = "2, 3, 4")]
    operation: Option<Operation>,
}

#[derive(prost::Oneof)]
enum Operation {
    #[prost(message, tag = "2")]
    Admit(Admission),
    #[prost(bool, tag = "3")]
    Decide(bool),
    #[prost(message, tag = "4")]
    Finish(Receipt),
}

#[derive(Message)]
struct Admission {
    #[prost(message, repeated, tag = "1")]
    candidates: Vec<SavedCandidate>,
}

#[derive(Message)]
struct SavedCandidate {
    #[prost(message, optional, tag = "1")]
    frame: Option<SavedFrame>,
    #[prost(bytes = "vec", tag = "2")]
    trace_id: Vec<u8>,
    #[prost(message, optional, tag = "3")]
    facts: Option<Facts>,
}

impl From<&Candidate> for SavedCandidate {
    fn from(candidate: &Candidate) -> Self {
        let (trace_id, facts) = candidate.trace.as_ref().map_or_else(
            || (Vec::new(), None),
            |(id, facts)| (id.to_vec(), Some(facts.clone())),
        );
        Self {
            frame: Some(SavedFrame::from(&candidate.frame)),
            trace_id,
            facts,
        }
    }
}

impl SavedCandidate {
    fn restore(self, config: &TraceConfig) -> Result<Candidate, StorageError> {
        let trace = match self.facts {
            Some(facts) if config.tail.is_some() && facts.valid() => {
                Some((trace_id(&self.trace_id)?, facts))
            }
            None if config.tail.is_none() && self.trace_id.is_empty() => None,
            _ => return Err(corrupt()),
        };
        Ok(Candidate {
            frame: self.frame.ok_or_else(corrupt)?.restore(config)?,
            trace,
        })
    }
}

#[derive(Message)]
struct SavedFrame {
    #[prost(bytes = "bytes", tag = "1")]
    body: Bytes,
    #[prost(uint32, tag = "2")]
    spans: u32,
}

impl From<&Frame> for SavedFrame {
    fn from(frame: &Frame) -> Self {
        Self {
            body: frame.body.clone(),
            spans: frame.spans as u32,
        }
    }
}

impl SavedFrame {
    fn restore(self, config: &TraceConfig) -> Result<Frame, StorageError> {
        if !(1..=4096).contains(&self.spans)
            || self.body.is_empty()
            || self.body.len() > config.limits.max_request_bytes
        {
            return Err(corrupt());
        }
        Ok(Frame {
            body: self.body,
            spans: self.spans as usize,
        })
    }
}

#[derive(Message)]
struct Receipt {
    #[prost(uint32, tag = "1")]
    spans: u32,
    #[prost(uint32, tag = "2")]
    bytes: u32,
}

impl From<&Frame> for Receipt {
    fn from(frame: &Frame) -> Self {
        Self {
            spans: frame.spans as u32,
            bytes: frame.body.len() as u32,
        }
    }
}

impl Receipt {
    fn matches(&self, frame: &Frame) -> bool {
        self.spans as usize == frame.spans && self.bytes as usize == frame.body.len()
    }
}

#[derive(Message)]
struct Snapshot {
    #[prost(uint64, tag = "1")]
    at: u64,
    #[prost(message, repeated, tag = "2")]
    ready: Vec<SavedFrame>,
    #[prost(message, repeated, tag = "3")]
    pending: Vec<SavedPending>,
    #[prost(message, repeated, tag = "4")]
    decisions: Vec<SavedDecision>,
}

#[derive(Message)]
struct SavedPending {
    #[prost(bytes = "vec", tag = "1")]
    id: Vec<u8>,
    #[prost(uint64, tag = "2")]
    deadline: u64,
    #[prost(message, optional, tag = "3")]
    facts: Option<Facts>,
    #[prost(message, repeated, tag = "4")]
    frames: Vec<SavedFrame>,
}

#[derive(Message)]
struct SavedDecision {
    #[prost(bytes = "vec", tag = "1")]
    id: Vec<u8>,
    #[prost(uint64, tag = "2")]
    expires: u64,
    #[prost(bool, tag = "3")]
    keep: bool,
}

impl Snapshot {
    fn capture(at: u64, buffer: &Buffer) -> Self {
        Self {
            at,
            ready: buffer.ready.iter().map(SavedFrame::from).collect(),
            pending: buffer
                .deadlines
                .iter()
                .map(|&(deadline, id)| {
                    let pending = &buffer.pending[&id];
                    SavedPending {
                        id: id.to_vec(),
                        deadline,
                        facts: Some(pending.facts.clone()),
                        frames: pending.frames.iter().map(SavedFrame::from).collect(),
                    }
                })
                .collect(),
            decisions: buffer
                .expirations
                .iter()
                .map(|&(expires, id)| SavedDecision {
                    id: id.to_vec(),
                    expires,
                    keep: buffer.decisions[&id],
                })
                .collect(),
        }
    }

    fn restore(self, config: &TraceConfig) -> Result<Buffer, StorageError> {
        let mut buffer = Buffer::default();
        let max_traces = config.tail.as_ref().map_or(0, |tail| tail.max_traces);
        if !(1..=MAX_TIMESTAMP_MS).contains(&self.at)
            || self.pending.len() + self.decisions.len() > max_traces
        {
            return Err(corrupt());
        }
        for entry in self.ready {
            let frame = restore_frame(entry, &mut buffer, config)?;
            buffer.ready.push_back(frame);
        }
        for pending in self.pending {
            let id = trace_id(&pending.id)?;
            let wait = config.tail.as_ref().ok_or_else(corrupt)?.decision_wait_ms;
            if pending.deadline == 0
                || pending.deadline > self.at.saturating_add(wait)
                || buffer
                    .deadlines
                    .back()
                    .is_some_and(|(at, _)| *at > pending.deadline)
                || pending.frames.is_empty()
                || buffer.pending.contains_key(&id)
            {
                return Err(corrupt());
            }
            let facts = pending.facts.filter(Facts::valid).ok_or_else(corrupt)?;
            let frames = pending
                .frames
                .into_iter()
                .map(|frame| restore_frame(frame, &mut buffer, config))
                .collect::<Result<_, _>>()?;
            buffer.pending.insert(id, Pending { facts, frames });
            buffer.deadlines.push_back((pending.deadline, id));
        }
        for decision in self.decisions {
            let id = trace_id(&decision.id)?;
            let ttl = config.tail.as_ref().ok_or_else(corrupt)?.decision_ttl_ms;
            if decision.expires == 0
                || decision.expires > self.at.saturating_add(ttl)
                || buffer
                    .expirations
                    .back()
                    .is_some_and(|(at, _)| *at > decision.expires)
                || buffer.pending.contains_key(&id)
                || buffer.decisions.insert(id, decision.keep).is_some()
            {
                return Err(corrupt());
            }
            buffer.expirations.push_back((decision.expires, id));
        }
        Ok(buffer)
    }
}

fn restore_frame(
    saved: SavedFrame,
    buffer: &mut Buffer,
    config: &TraceConfig,
) -> Result<Frame, StorageError> {
    let frame = saved.restore(config)?;
    buffer.items += 1;
    buffer.bytes += frame.body.len();
    if buffer.items > config.limits.queue_items || buffer.bytes > config.limits.queue_bytes {
        return Err(corrupt());
    }
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared(id: TraceId, body: Bytes) -> Prepared {
        let mut facts = Facts::default();
        facts.add(1, 2, false);
        Prepared {
            candidates: vec![Candidate {
                trace: Some((id, facts)),
                frame: Frame { body, spans: 1 },
            }],
            filtered: 0,
            sampled_out: 0,
        }
    }

    #[test]
    fn checkpoint_retains_pending_ready_and_cached_decisions() {
        let root = std::env::temp_dir().join(format!(
            "artemis-trace-spool-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        let config = artemis_config::AgentConfig::parse(
            r#"
            [traces]
            exporter_url = "http://127.0.0.1:4318/v1/traces"
            [traces.limits]
            max_request_bytes = 1048576
            [traces.tail]
            decision_wait_ms = 50
            fallback_sample_ppm = 1000000
            "#,
        )
        .unwrap()
        .traces
        .unwrap();
        let selected = [1; 16];
        let pending = [2; 16];
        let large = Bytes::from(vec![0x51; config.limits.max_request_bytes]);
        let mut queue = Queue::open(root.clone(), &config, None).unwrap();
        queue
            .submit(
                1000,
                prepared(selected, Bytes::from_static(b"old")),
                &config,
            )
            .unwrap()
            .unwrap();
        queue.advance(1050, &config, false).unwrap();
        queue
            .submit(
                1050,
                prepared(pending, Bytes::from_static(b"waiting")),
                &config,
            )
            .unwrap()
            .unwrap();
        for _ in 0..18 {
            queue
                .submit(1050, prepared(selected, large.clone()), &config)
                .unwrap()
                .unwrap();
            queue.complete(1050);
        }
        queue
            .submit(
                1050,
                prepared(selected, Bytes::from_static(b"new")),
                &config,
            )
            .unwrap()
            .unwrap();
        assert_eq!(queue.journal.as_ref().unwrap().segment_count(), 1);
        drop(queue);

        let mut queue = Queue::open(root.clone(), &config, None).unwrap();
        assert_eq!(queue.last_at, 1050);
        assert_eq!(queue.buffer.pending_traces(), 1);
        assert_eq!(queue.buffer.decisions.get(&selected), Some(&true));
        assert_eq!(queue.buffer.items, 3);
        assert_eq!(queue.front().unwrap().body, large);
        queue.complete(1050);
        queue.advance(1051, &config, true).unwrap();
        assert_eq!(queue.front().unwrap().body, b"new"[..]);
        queue.complete(1051);
        queue.flush_completed(1053, false).unwrap();
        drop(queue);

        let queue = Queue::open(root.clone(), &config, None).unwrap();
        assert_eq!(queue.buffer.pending_traces(), 0);
        assert_eq!(queue.buffer.decisions.get(&pending), Some(&true));
        assert_eq!(queue.buffer.items, 1);
        assert_eq!(queue.front().unwrap().body, b"waiting"[..]);
        drop(queue);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn completed_prefix_replays_until_synced_with_next_admission() {
        let root = std::env::temp_dir().join(format!(
            "artemis-trace-completions-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        let config = artemis_config::AgentConfig::parse(
            r#"
            [traces]
            exporter_url = "http://127.0.0.1:4318/v1/traces"
            [traces.limits]
            queue_items = 2
            "#,
        )
        .unwrap()
        .traces
        .unwrap();
        let head = |body| {
            let mut batch = prepared([1; 16], Bytes::from_static(body));
            batch.candidates[0].trace = None;
            batch
        };
        let mut queue = Queue::open(root.clone(), &config, None).unwrap();
        queue
            .submit(1000, head(b"first"), &config)
            .unwrap()
            .unwrap();
        queue
            .submit(1000, head(b"second"), &config)
            .unwrap()
            .unwrap();
        queue.complete(1001);
        assert_eq!(queue.buffer.items, 2);
        assert_eq!(queue.front().unwrap().body, b"second"[..]);
        assert_eq!(queue.completion_deadline(), Some(1003));
        queue.flush_completed(1002, false).unwrap();
        assert_eq!(queue.syncs, 2);
        drop(queue);

        let mut queue = Queue::open(root.clone(), &config, None).unwrap();
        assert_eq!(queue.front().unwrap().body, b"first"[..]);
        queue.complete(1002);
        queue.complete(1002);
        assert!(queue.front().is_none());
        assert_eq!(queue.buffer.items, 2);
        queue
            .submit(1003, head(b"third"), &config)
            .unwrap()
            .unwrap();
        assert_eq!(queue.syncs, 1);
        assert_eq!(queue.journal.as_ref().unwrap().sequence(), 5);
        drop(queue);

        let queue = Queue::open(root.clone(), &config, None).unwrap();
        assert_eq!(queue.buffer.items, 1);
        assert_eq!(queue.front().unwrap().body, b"third"[..]);
        drop(queue);
        std::fs::remove_dir_all(root).unwrap();
    }
}
