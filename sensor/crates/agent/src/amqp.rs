//! AMQP 0-9-1 framing, counted as Pixie's stitcher counts. A synchronous
//! method the client sends (queue.declare, basic.qos, …) waits for the
//! server's next synchronous method on the same channel, which ends it; a
//! server's synchronous method nobody waits for is not counted. Every other
//! frame (asynchronous methods such as basic.publish/deliver/ack, content
//! headers and bodies, heartbeats) is a request of its own, with nothing to
//! wait for.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::frames::{be16, be32, Frame, Frames, Layout};
use crate::http1::{Completed, Error};

const PENDING_LIMIT: usize = 1024;
const FRAME_LIMIT: u32 = 1 << 28;
const METHOD: u8 = 1;
const PROTOCOL_HEADER: &[u8] = b"AMQP";

fn size(h: &[u8]) -> Option<u64> {
    let n = be32(&h[3..])?;
    (matches!(h[0], 1 | 2 | 3 | 8) && n < FRAME_LIMIT).then_some(n as u64 + 1)
}

const LAYOUT: Layout = Layout {
    header: 7,
    body: size,
};

fn starts(d: &[u8]) -> bool {
    d.starts_with(PROTOCOL_HEADER)
        || (d.len() >= 7
            && size(d).is_some_and(|n| n + 7 <= d.len() as u64 && d[n as usize + 6] == 0xce))
}

/// Methods Pixie's decoder marks synchronous.
fn synchronous(class: u16, method: u16) -> bool {
    match class {
        10 | 50 | 90 => true,
        20 => method != 21,
        40 => matches!(method, 10 | 11 | 20 | 21),
        60 => matches!(method, 10 | 11 | 20 | 21 | 30 | 31 | 70 | 71 | 72 | 111),
        _ => false,
    }
}

struct Pending {
    channel: u16,
    at: u64,
}

pub struct Connection {
    request: Frames,
    response: Frames,
    pending: Vec<Pending>,
    pub skipped: [u64; 5],
    frames: Vec<Frame>,
}

impl Default for Connection {
    fn default() -> Self {
        Self {
            request: Frames::new(LAYOUT, 4),
            response: Frames::new(LAYOUT, 4),
            pending: Vec::new(),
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
        mut data: &[u8],
        missing: u64,
        at: u64,
    ) -> Result<Vec<Completed>, Error> {
        let stream = if request {
            &mut self.request
        } else {
            &mut self.response
        };
        if data.starts_with(PROTOCOL_HEADER) && (stream.idle() || stream.lost) {
            data = &data[data.len().min(8)..];
            stream.lost = false;
        }
        let mut frames = std::mem::take(&mut self.frames);
        frames.clear();
        stream.push(data, missing, at, starts, &mut frames);
        self.skipped[0] += std::mem::take(&mut stream.cut);
        self.skipped[2] += std::mem::take(&mut stream.invalid);
        let mut done = Vec::new();
        for f in &frames {
            if f.bytes.last() != Some(&0xce) && f.bytes.len() as u64 == f.len + 7 {
                self.skipped[2] += 1;
                continue;
            }
            let alone = Completed {
                status: 0,
                latency_ns: 0,
                what: None,
            };
            if f.bytes[0] != METHOD {
                done.push(alone);
                continue;
            }
            let channel = be16(&f.bytes[1..]).unwrap_or(0);
            let (Some(class), Some(method)) =
                (be16(&f.bytes[7..]), f.bytes.get(9..).and_then(be16))
            else {
                self.skipped[2] += 1;
                continue;
            };
            if !synchronous(class, method) {
                done.push(alone);
            } else if request {
                if self.pending.len() == PENDING_LIMIT {
                    return Err(Error::Limit);
                }
                self.pending.push(Pending { channel, at: f.at });
            } else if let Some(i) = self.pending.iter().position(|p| p.channel == channel) {
                let p = self.pending.remove(i);
                if let Some(latency_ns) = f.at.checked_sub(p.at) {
                    done.push(Completed {
                        status: 0,
                        latency_ns,
                        what: None,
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

    fn method(channel: u16, class: u16, method: u16, args: &[u8]) -> Vec<u8> {
        let mut payload = [class.to_be_bytes(), method.to_be_bytes()].concat();
        payload.extend_from_slice(args);
        let mut f = vec![METHOD];
        f.extend_from_slice(&channel.to_be_bytes());
        f.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        f.extend(payload);
        f.push(0xce);
        f
    }

    fn content(channel: u16, kind: u8, len: usize) -> Vec<u8> {
        let mut f = vec![kind];
        f.extend_from_slice(&channel.to_be_bytes());
        f.extend_from_slice(&(len as u32).to_be_bytes());
        f.extend(vec![0; len]);
        f.push(0xce);
        f
    }

    fn latencies(v: Vec<Completed>) -> Vec<u64> {
        v.into_iter().map(|c| c.latency_ns).collect()
    }

    #[test]
    fn client_synchronous_methods_wait_and_every_other_frame_counts_alone() {
        let mut c = Connection::default();
        c.push_capture(true, b"AMQP\x00\x00\x09\x01", 0, 1).unwrap();
        // The server opens the handshake; nothing waits for connection.start.
        assert!(c
            .push_capture(false, &method(0, 10, 10, &[0, 9]), 0, 2)
            .unwrap()
            .is_empty());
        c.push_capture(true, &method(0, 10, 11, &[]), 0, 5).unwrap();
        assert_eq!(
            latencies(
                c.push_capture(false, &method(0, 10, 30, &[]), 0, 7)
                    .unwrap()
            ),
            [2]
        );
        c.push_capture(true, &method(1, 50, 10, b"q"), 0, 10)
            .unwrap();
        assert_eq!(
            latencies(
                c.push_capture(false, &method(1, 50, 11, b"q"), 0, 14)
                    .unwrap()
            ),
            [4]
        );
        let publish = [
            method(1, 60, 40, b"x"),
            content(1, 2, 14),
            content(1, 3, 100_000),
        ]
        .concat();
        let n = publish.len();
        let done = c
            .push_capture(true, &publish[..4096], (n - 4096) as u64, 20)
            .unwrap();
        assert_eq!(latencies(done), [0, 0, 0]);
        assert_eq!(
            latencies(c.push_capture(false, &content(0, 8, 0), 0, 30).unwrap()),
            [0]
        );
        assert!(c.pending.is_empty());
        assert_eq!(c.skipped, [0; 5]);
    }
}
