use std::collections::{BTreeMap, VecDeque};

use artemis_config::{TailSampling, TraceConfig};
use artemis_protocol::otlp_traces::TraceId;

use super::model::{Candidate, Facts, Frame, Prepared};

#[derive(Default)]
pub(super) struct Pending {
    pub(super) facts: Facts,
    pub(super) frames: Vec<Frame>,
}

#[derive(Default)]
pub(super) struct Buffer {
    pub(super) pending: BTreeMap<TraceId, Pending>,
    pub(super) deadlines: VecDeque<(u64, TraceId)>,
    pub(super) decisions: BTreeMap<TraceId, bool>,
    pub(super) expirations: VecDeque<(u64, TraceId)>,
    pub(super) ready: VecDeque<Frame>,
    pub(super) bytes: usize,
    pub(super) items: usize,
}

enum Route {
    Ready,
    Pending,
    Drop,
}

pub(super) struct Accepted {
    pub(super) spans: usize,
    pub(super) sampled_out: usize,
}

impl Buffer {
    fn route(&self, candidate: &Candidate) -> Route {
        match candidate
            .trace
            .as_ref()
            .map(|(id, _)| self.decisions.get(id))
        {
            None | Some(Some(true)) => Route::Ready,
            Some(Some(false)) => Route::Drop,
            Some(None) => Route::Pending,
        }
    }

    pub(super) fn expire(&mut self, now: u64) {
        while let Some(&(at, id)) = self.expirations.front() {
            if at > now {
                break;
            }
            self.expirations.pop_front();
            self.decisions.remove(&id);
        }
    }

    pub(super) fn decision_due(&self, now: u64, drain: bool) -> bool {
        self.deadlines
            .front()
            .is_some_and(|(at, _)| *at <= now || drain)
    }

    pub(super) fn decide(&mut self, now: u64, policy: &TailSampling, drain: bool) -> usize {
        self.expire(now);
        let mut sampled_out = 0;
        while let Some(&(at, id)) = self.deadlines.front() {
            if at > now && !drain {
                break;
            }
            self.deadlines.pop_front();
            let Some(pending) = self.pending.remove(&id) else {
                continue;
            };
            let keep = pending.facts.keep(id, policy);
            self.decisions.insert(id, keep);
            self.expirations
                .push_back((now.saturating_add(policy.decision_ttl_ms), id));
            for frame in pending.frames {
                if keep {
                    self.ready.push_back(frame);
                } else {
                    self.release(frame.body.len());
                    sampled_out += frame.spans;
                }
            }
        }
        sampled_out
    }

    pub(super) fn check(
        &self,
        prepared: &mut Prepared,
        config: &TraceConfig,
        completed_items: usize,
        completed_bytes: usize,
    ) -> bool {
        let mut bytes = 0;
        let mut new_traces = 0;
        prepared.candidates.retain(|candidate| {
            if matches!(self.route(candidate), Route::Drop) {
                prepared.sampled_out += candidate.frame.spans;
                return false;
            }
            bytes += candidate.frame.body.len();
            if let Some((id, _)) = &candidate.trace
                && !self.pending.contains_key(id)
                && !self.decisions.contains_key(id)
            {
                new_traces += 1;
            }
            true
        });
        self.items - completed_items + prepared.candidates.len() <= config.limits.queue_items
            && self.bytes - completed_bytes + bytes <= config.limits.queue_bytes
            && config.tail.as_ref().is_none_or(|policy| {
                self.pending.len() + self.decisions.len() + new_traces <= policy.max_traces
            })
    }

    pub(super) fn insert(
        &mut self,
        now: u64,
        prepared: Prepared,
        config: &TraceConfig,
    ) -> Accepted {
        let mut accepted = Accepted {
            spans: 0,
            sampled_out: prepared.sampled_out,
        };
        for candidate in prepared.candidates {
            let spans = candidate.frame.spans;
            self.items += 1;
            self.bytes += candidate.frame.body.len();
            match self.route(&candidate) {
                Route::Ready => self.ready.push_back(candidate.frame),
                Route::Drop => unreachable!("discarded candidates are removed before insert"),
                Route::Pending => {
                    let (id, facts) = candidate.trace.expect("pending candidate has a trace ID");
                    let pending = self.pending.entry(id).or_insert_with(|| {
                        let wait = config
                            .tail
                            .as_ref()
                            .expect("pending candidate needs tail sampling")
                            .decision_wait_ms;
                        self.deadlines.push_back((now.saturating_add(wait), id));
                        Pending::default()
                    });
                    pending.facts.merge(facts);
                    pending.frames.push(candidate.frame);
                }
            }
            accepted.spans += spans;
        }
        accepted
    }

    pub(super) fn front(&self, completed: usize) -> Option<Frame> {
        self.ready.get(completed).cloned()
    }

    pub(super) fn finish(&mut self) {
        let frame = self.ready.pop_front().expect("ready frame exists");
        self.release(frame.body.len());
    }

    pub(super) fn next_event(&self) -> Option<u64> {
        [self.deadlines.front(), self.expirations.front()]
            .into_iter()
            .flatten()
            .map(|(at, _)| *at)
            .min()
    }

    fn release(&mut self, bytes: usize) {
        self.items -= 1;
        self.bytes -= bytes;
    }

    pub(super) fn pending_traces(&self) -> usize {
        self.pending.len()
    }

    pub(super) fn tracked_traces(&self) -> usize {
        self.pending.len() + self.decisions.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared(ids: &[TraceId]) -> Prepared {
        Prepared {
            filtered: 0,
            sampled_out: 0,
            candidates: ids
                .iter()
                .map(|id| Candidate {
                    trace: Some((*id, Facts::default())),
                    frame: Frame {
                        body: bytes::Bytes::from_static(b"fixture"),
                        spans: 1,
                    },
                })
                .collect(),
        }
    }

    #[test]
    fn expired_decision_reopens_capacity_and_export_keeps_its_reservation() {
        let config = artemis_config::AgentConfig::parse(
            r#"
            [traces]
            exporter_url = "http://127.0.0.1:4318/v1/traces"
            [traces.limits]
            queue_items = 1
            [traces.tail]
            max_traces = 1
            decision_wait_ms = 50
            decision_ttl_ms = 100
            fallback_sample_ppm = 1000000
            "#,
        )
        .unwrap()
        .traces
        .unwrap();
        let policy = config.tail.as_ref().unwrap();
        let first = [1; 16];
        let second = [2; 16];
        let mut buffer = Buffer::default();
        let insert = |buffer: &mut Buffer, now, ids: &[TraceId]| {
            let mut batch = prepared(ids);
            let accepted = buffer.check(&mut batch, &config, 0, 0);
            if accepted {
                buffer.insert(now, batch, &config);
            }
            accepted
        };
        assert!(!insert(&mut buffer, 1, &[first, second]));
        assert_eq!(buffer.tracked_traces(), 0);
        assert!(insert(&mut buffer, 1, &[first]));
        assert_eq!(buffer.decide(51, policy, false), 0);
        let exporting = buffer.front(0).unwrap();
        assert_eq!(buffer.bytes, exporting.body.len());
        assert!(!insert(&mut buffer, 52, &[first]));
        buffer.finish();
        assert!(!insert(&mut buffer, 52, &[second]));
        buffer.expire(151);
        assert!(insert(&mut buffer, 151, &[second]));
    }
}
