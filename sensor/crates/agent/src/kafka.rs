//! Kafka protocol framing: requests and responses are size-prefixed and
//! matched by correlation id (a broker answers in order). A Produce with
//! acks=0 gets no response and is not counted. Produce and Fetch carry
//! their first topic for spans.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::frames::{be16, be32, Frame, Frames, Layout};
use crate::http1::{Completed, Error, What};
use std::collections::VecDeque;

const PIPELINE_LIMIT: usize = 1024;
const MESSAGE_LIMIT: u32 = 1 << 30;
const MAX_API_KEY: u16 = 74;
const MAX_VERSION: u16 = 20;
/// Enough of a request for its header, client id and Produce acks.
const REQUEST_PREFIX: usize = 1024;

fn size(h: &[u8]) -> Option<u64> {
    let n = be32(h)?;
    (n < MESSAGE_LIMIT).then_some(n as u64)
}

const LAYOUT: Layout = Layout {
    header: 4,
    body: size,
};

fn client_starts(d: &[u8]) -> bool {
    let (Some(n), Some(key), Some(version), Some(id)) = (
        be32(d),
        be16(&d[4.min(d.len())..]),
        be16(&d[6.min(d.len())..]),
        be32(&d[8.min(d.len())..]),
    ) else {
        return false;
    };
    (8..MESSAGE_LIMIT).contains(&n) && key <= MAX_API_KEY && version <= MAX_VERSION && id >> 31 == 0
}

/// An unsigned varint and the bytes it took.
fn uvarint(b: &[u8]) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for (i, &byte) in b.iter().enumerate().take(10) {
        v |= ((byte & 0x7f) as u64) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

/// Produce request versions with a flexible (tagged fields) header.
const PRODUCE_FLEXIBLE: u16 = 9;

/// Whether a Produce request asks for no response (acks=0). `body` starts
/// after the size.
fn unanswered_produce(body: &[u8]) -> Option<bool> {
    let version = be16(body.get(2..)?)?;
    let client_id = be16(body.get(8..)?)? as i16;
    let mut at = 10 + client_id.max(0) as usize;
    if version >= PRODUCE_FLEXIBLE {
        // Header tagged fields.
        let (count, n) = uvarint(body.get(at..)?)?;
        at += n;
        for _ in 0..count {
            let (_, n) = uvarint(body.get(at..)?)?;
            at += n;
            let (len, n) = uvarint(body.get(at..)?)?;
            at += n + len as usize;
        }
    }
    if version >= PRODUCE_FLEXIBLE {
        let (len, n) = uvarint(body.get(at..)?)?;
        at += n + len.saturating_sub(1) as usize;
    } else if version >= 3 {
        let len = be16(body.get(at..)?)? as i16;
        at += 2 + len.max(0) as usize;
    }
    Some(be16(body.get(at..)?)? == 0)
}

struct Pending {
    id: u32,
    at: u64,
    what: Option<What>,
}

/// Header versions with tagged fields, per API key (Produce, Fetch).
fn flexible(key: u16, version: u16) -> bool {
    match key {
        0 => version >= PRODUCE_FLEXIBLE,
        1 => version >= 12,
        _ => false,
    }
}

/// A string (int16 length) or, in flexible versions, a compact string
/// (uvarint length + 1). `None` length -1 or 0 is no string.
fn string(b: &[u8], compact: bool) -> Option<(Option<&[u8]>, usize)> {
    if compact {
        let (len, n) = uvarint(b)?;
        if len == 0 {
            return Some((None, n));
        }
        let end = n + (len - 1) as usize;
        Some((Some(b.get(n..end)?), end))
    } else {
        let len = be16(b)? as i16;
        if len < 0 {
            return Some((None, 2));
        }
        let end = 2 + len as usize;
        Some((Some(b.get(2..end)?), end))
    }
}

/// Where a request's body starts, past its header. `body` starts after the size.
fn past_header(body: &[u8], flex: bool) -> Option<usize> {
    let client_id = be16(body.get(8..)?)? as i16;
    let mut at = 10 + client_id.max(0) as usize;
    if flex {
        let (count, n) = uvarint(body.get(at..)?)?;
        at += n;
        for _ in 0..count {
            let (_, n) = uvarint(body.get(at..)?)?;
            at += n;
            let (len, n) = uvarint(body.get(at..)?)?;
            at += n + len as usize;
        }
    }
    Some(at)
}

/// What a Produce or Fetch request is about: `publish`/`process` and its first
/// topic. Fetch v13+ names topics by id only, so it has no name.
fn topic(body: &[u8]) -> Option<What> {
    let key = be16(body)?;
    let version = be16(body.get(2..)?)?;
    let flex = flexible(key, version);
    let mut at = past_header(body, flex)?;
    let op = match key {
        0 => {
            if version >= 3 {
                at += string(body.get(at..)?, flex)?.1;
            }
            at += 6; // acks, timeout
            "publish"
        }
        1 if version < 13 => {
            // replica_id, max_wait_ms, min_bytes, then by version max_bytes,
            // isolation_level, session_id and session_epoch.
            at += 12;
            if version >= 3 {
                at += 4;
            }
            if version >= 4 {
                at += 1;
            }
            if version >= 7 {
                at += 8;
            }
            "process"
        }
        _ => return None,
    };
    // The topics array's length, then the first topic's name.
    let count = if flex {
        let (n, used) = uvarint(body.get(at..)?)?;
        at += used;
        n.checked_sub(1)?
    } else {
        let n = be32(body.get(at..)?)?;
        at += 4;
        n as u64
    };
    if count == 0 {
        return None;
    }
    let (name, _) = string(body.get(at..)?, flex)?;
    let name = std::str::from_utf8(name?).ok()?;
    let valid = !name.is_empty()
        && name.len() <= 249
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-');
    valid.then(|| What {
        op: op.into(),
        target: name.to_string(),
        ..What::default()
    })
}

pub struct Connection {
    request: Frames,
    response: Frames,
    pending: VecDeque<Pending>,
    pub skipped: [u64; 5],
    frames: Vec<Frame>,
}

impl Default for Connection {
    fn default() -> Self {
        Self {
            request: Frames::new(LAYOUT, REQUEST_PREFIX),
            response: Frames::new(LAYOUT, 4),
            pending: VecDeque::new(),
            skipped: [0; 5],
            frames: Vec::new(),
        }
    }
}

impl Connection {
    pub fn desync(&mut self) {
        self.skipped[1] += self.pending.len() as u64;
        self.pending.clear();
        self.request.desync();
        self.response.desync();
    }

    pub fn push_capture(
        &mut self,
        request: bool,
        data: &[u8],
        missing: u64,
        at: u64,
    ) -> Result<Vec<Completed>, Error> {
        let mut frames = std::mem::take(&mut self.frames);
        frames.clear();
        if request {
            self.request
                .push(data, missing, at, client_starts, &mut frames);
        } else {
            // A response can only resume where its correlation id is awaited.
            let pending = &self.pending;
            let starts = |d: &[u8]| {
                size(d).is_some()
                    && d.get(4..)
                        .and_then(be32)
                        .is_some_and(|id| pending.iter().any(|p| p.id == id))
            };
            self.response.push(data, missing, at, starts, &mut frames);
        }
        self.skipped[0] +=
            std::mem::take(&mut self.request.cut) + std::mem::take(&mut self.response.cut);
        self.skipped[2] +=
            std::mem::take(&mut self.request.invalid) + std::mem::take(&mut self.response.invalid);
        let mut done = Vec::new();
        for f in &frames {
            let body = f.body(4);
            if request {
                let (Some(key), Some(id)) = (be16(body), body.get(4..).and_then(be32)) else {
                    self.skipped[2] += 1;
                    continue;
                };
                if key == 0 && unanswered_produce(body) == Some(true) {
                    continue;
                }
                if self.pending.len() == PIPELINE_LIMIT {
                    return Err(Error::Limit);
                }
                self.pending.push_back(Pending {
                    id,
                    at: f.at,
                    what: topic(body),
                });
            } else {
                let Some(id) = be32(body) else {
                    self.skipped[2] += 1;
                    continue;
                };
                let Some(i) = self.pending.iter().position(|p| p.id == id) else {
                    self.skipped[3] += 1;
                    continue;
                };
                // Responses come in order: earlier requests were never answered.
                self.skipped[4] += i as u64;
                let p = self
                    .pending
                    .drain(..=i)
                    .next_back()
                    .expect("position is in range");
                if let Some(latency_ns) = f.at.checked_sub(p.at) {
                    done.push(Completed {
                        status: 0,
                        latency_ns,
                        what: p.what,
                    });
                }
            }
        }
        self.frames = frames;
        Ok(done)
    }

    /// Body bytes still to come whose place in the stream is already known.
    pub fn known_body(&self, request: bool) -> Option<u64> {
        if request {
            self.request.known_body()
        } else {
            self.response.known_body()
        }
    }

    pub fn close(&mut self, _at: u64) -> Vec<Completed> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(key: u16, version: u16, id: u32, rest: &[u8]) -> Vec<u8> {
        let mut body = [key.to_be_bytes(), version.to_be_bytes()].concat();
        body.extend_from_slice(&id.to_be_bytes());
        body.extend_from_slice(&3u16.to_be_bytes());
        body.extend_from_slice(b"app");
        body.extend_from_slice(rest);
        [(body.len() as u32).to_be_bytes().to_vec(), body].concat()
    }

    fn response(id: u32, rest: &[u8]) -> Vec<u8> {
        let body = [id.to_be_bytes().to_vec(), rest.to_vec()].concat();
        [(body.len() as u32).to_be_bytes().to_vec(), body].concat()
    }

    fn latencies(v: Vec<Completed>) -> Vec<u64> {
        v.into_iter().map(|c| c.latency_ns).collect()
    }

    #[test]
    fn responses_match_by_correlation_id_and_acks_zero_is_not_counted() {
        let mut c = Connection::default();
        c.push_capture(true, &request(1, 12, 7, &[0; 20]), 0, 10)
            .unwrap();
        // Produce v3 with a null transactional id and acks=0.
        let acks0 = [0xffu8, 0xff, 0, 0, 0, 0, 0x75, 0x30];
        c.push_capture(true, &request(0, 3, 8, &acks0), 0, 11)
            .unwrap();
        // Produce v9 (flexible): no tagged fields, null transactional id, acks=1.
        c.push_capture(
            true,
            &request(0, 9, 9, &[0, 0, 0, 1, 0, 0, 0x75, 0x30]),
            0,
            12,
        )
        .unwrap();
        assert_eq!(c.pending.len(), 2);
        assert_eq!(
            latencies(
                c.push_capture(false, &response(7, &[0; 50]), 0, 20)
                    .unwrap()
            ),
            [10]
        );
        assert_eq!(
            latencies(c.push_capture(false, &response(9, &[0; 5]), 0, 22).unwrap()),
            [10]
        );
        assert_eq!(c.skipped, [0; 5]);
    }

    fn what(v: &[Completed]) -> Vec<Option<(String, String)>> {
        v.iter()
            .map(|c| c.what.as_ref().map(|w| (w.op.clone(), w.target.clone())))
            .collect()
    }

    #[test]
    fn produce_and_fetch_name_their_first_topic() {
        let mut c = Connection::default();
        // Produce v3: null transactional id, acks=1, timeout, one topic "orders".
        let mut produce = vec![0xff, 0xff, 0, 1, 0, 0, 0x75, 0x30, 0, 0, 0, 1, 0, 6];
        produce.extend_from_slice(b"orders");
        c.push_capture(true, &request(0, 3, 1, &produce), 0, 10)
            .unwrap();
        // Produce v9 (flexible): no tagged fields, null compact transactional
        // id, acks=-1, timeout, compact array of one, compact "pay.v1".
        let mut flex = vec![0, 0, 0xff, 0xff, 0, 0, 0x75, 0x30, 2, 7];
        flex.extend_from_slice(b"pay.v1");
        c.push_capture(true, &request(0, 9, 2, &flex), 0, 11)
            .unwrap();
        // Fetch v11: replica, max_wait, min_bytes, max_bytes, isolation,
        // session id and epoch, one topic "events".
        let mut fetch = vec![0xff, 0xff, 0xff, 0xff];
        fetch.extend_from_slice(&[0; 8 + 4 + 1 + 8]);
        fetch.extend_from_slice(&[0, 0, 0, 1, 0, 6]);
        fetch.extend_from_slice(b"events");
        c.push_capture(true, &request(1, 11, 3, &fetch), 0, 12)
            .unwrap();
        // Metadata says nothing a span is named by.
        c.push_capture(true, &request(3, 1, 4, &[0, 0, 0, 0]), 0, 13)
            .unwrap();
        let mut done = Vec::new();
        for id in 1..=4 {
            done.extend(
                c.push_capture(false, &response(id, &[0; 8]), 0, 20)
                    .unwrap(),
            );
        }
        assert_eq!(
            what(&done),
            [
                Some(("publish".into(), "orders".into())),
                Some(("publish".into(), "pay.v1".into())),
                Some(("process".into(), "events".into())),
                None
            ]
        );
    }

    #[test]
    fn a_topic_that_is_not_one_names_nothing() {
        // Bytes past the capture, or not a topic name.
        let mut produce = vec![0xff, 0xff, 0, 1, 0, 0, 0x75, 0x30, 0, 0, 0, 1, 0, 6];
        produce.extend_from_slice(b"or\x00ers");
        let body = &request(0, 3, 1, &produce)[4..];
        assert!(topic(body).is_none());
        assert!(topic(&body[..12]).is_none());
    }

    #[test]
    fn a_large_fetch_response_past_the_capture_keeps_framing() {
        let mut c = Connection::default();
        c.push_capture(true, &request(1, 12, 1, &[0; 20]), 0, 10)
            .unwrap();
        c.push_capture(true, &request(1, 12, 2, &[0; 20]), 0, 11)
            .unwrap();
        let big = response(1, &vec![0; 1 << 20]);
        c.push_capture(false, &big[..4096], (big.len() - 4096) as u64, 20)
            .unwrap();
        assert_eq!(
            latencies(c.push_capture(false, &response(2, &[0; 8]), 0, 30).unwrap()),
            [19]
        );
    }

    #[test]
    fn after_a_gap_a_response_resumes_only_at_an_awaited_id() {
        let mut c = Connection::default();
        c.desync();
        c.push_capture(false, &response(5, &[0; 8]), 0, 1).unwrap();
        c.push_capture(true, &request(3, 1, 6, &[]), 0, 2).unwrap();
        assert_eq!(
            latencies(c.push_capture(false, &response(6, &[0; 8]), 0, 4).unwrap()),
            [2]
        );
    }
}
