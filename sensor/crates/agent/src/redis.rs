//! Redis (RESP2/RESP3) framing: each client command array gets exactly one
//! reply, in order. As in Pixie, a published message (a RESP3 push, or any
//! value nobody asked for once the connection subscribed) is a request of
//! its own. A connection that monitors is no longer followed.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::http1::{Completed, Error, What};
use std::collections::VecDeque;

const PIPELINE_LIMIT: usize = 4096;
const LINE_LIMIT: usize = 64 * 1024;
const DEPTH_LIMIT: usize = 64;
const NAME_LIMIT: usize = 16;

/// One top-level value's end: its type byte, its first bulk string (a
/// command's name) and when its last byte was seen.
struct Value {
    kind: u8,
    name: Vec<u8>,
    at: u64,
}

#[derive(Default)]
struct Stream {
    line: Vec<u8>,
    /// Bulk bytes (with their CRLF) still to come.
    bulk: Option<u64>,
    /// Elements left in each open aggregate.
    stack: Vec<u64>,
    kind: u8,
    name: Vec<u8>,
    /// The bulk being read is the first element of the top-level array.
    naming: bool,
    lost: bool,
}

fn starts(d: &[u8], request: bool) -> bool {
    let types: &[u8] = if request { b"*" } else { b"+-:$*_,#!=(%~>|" };
    d.first().is_some_and(|t| types.contains(t)) && d.windows(2).any(|w| w == b"\r\n")
}

/// A command's name for a span; its arguments never are.
fn command(name: &[u8]) -> Option<What> {
    (!name.is_empty() && name.len() <= 32 && name.iter().all(u8::is_ascii_alphabetic)).then(|| {
        What {
            op: String::from_utf8_lossy(name).into_owned(),
            target: String::new(),
            ..What::default()
        }
    })
}

fn number(line: &[u8]) -> Option<i64> {
    std::str::from_utf8(line).ok()?.parse().ok()
}

impl Stream {
    fn desync(&mut self) {
        self.line.clear();
        self.bulk = None;
        self.stack.clear();
        self.name.clear();
        self.naming = false;
        self.lost = true;
    }

    fn push(
        &mut self,
        mut data: &[u8],
        missing: u64,
        at: u64,
        request: bool,
        out: &mut Vec<Value>,
    ) -> Result<(), ()> {
        if self.lost {
            if data.is_empty() || !starts(data, request) {
                return Ok(());
            }
            self.lost = false;
        }
        while !data.is_empty() {
            if let Some(n) = self.bulk {
                let take = n.min(data.len() as u64) as usize;
                if self.naming {
                    let room = NAME_LIMIT.saturating_sub(self.name.len());
                    let body = (take as u64).min(n.saturating_sub(2)) as usize;
                    self.name.extend_from_slice(&data[..body.min(room)]);
                }
                data = &data[take..];
                if n == take as u64 {
                    self.bulk = None;
                    self.naming = false;
                    self.value(at, out);
                } else {
                    self.bulk = Some(n - take as u64);
                }
                continue;
            }
            let Some(end) = data.iter().position(|&b| b == b'\n') else {
                self.line.extend_from_slice(data);
                if self.line.len() > LINE_LIMIT {
                    return Err(());
                }
                break;
            };
            self.line.extend_from_slice(&data[..end]);
            data = &data[end + 1..];
            let line = std::mem::take(&mut self.line);
            let line = line.strip_suffix(b"\r").ok_or(())?;
            let (&kind, rest) = line.split_first().ok_or(())?;
            if self.stack.is_empty() {
                self.kind = kind;
                self.name.clear();
            }
            match kind {
                b'+' | b'-' | b':' | b',' | b'_' | b'#' | b'(' => self.value(at, out),
                b'$' | b'!' | b'=' => match number(rest).ok_or(())? {
                    -1 => self.value(at, out),
                    n if n >= 0 => {
                        self.naming = request
                            && self.stack.len() == 1
                            && self.kind == b'*'
                            && self.name.is_empty();
                        self.bulk = Some(n as u64 + 2);
                    }
                    _ => return Err(()),
                },
                b'*' | b'~' | b'>' | b'%' | b'|' => {
                    let n = number(rest).ok_or(())?;
                    let n = match kind {
                        b'%' => n.saturating_mul(2),
                        // An attribute map precedes the value it describes.
                        b'|' => n.saturating_mul(2).saturating_add(1),
                        _ => n,
                    };
                    if n <= 0 {
                        self.value(at, out);
                    } else if self.stack.len() == DEPTH_LIMIT {
                        return Err(());
                    } else {
                        self.stack.push(n as u64);
                    }
                }
                // Inline commands are not followed.
                _ => return Err(()),
            }
        }
        if missing > 0 {
            match self.bulk {
                Some(n) if missing <= n => {
                    self.naming = false;
                    if missing == n {
                        self.bulk = None;
                        self.value(at, out);
                    } else {
                        self.bulk = Some(n - missing);
                    }
                }
                _ => return Err(()),
            }
        }
        Ok(())
    }

    /// A value is complete; close the aggregates it completes.
    fn value(&mut self, at: u64, out: &mut Vec<Value>) {
        while let Some(top) = self.stack.last_mut() {
            *top -= 1;
            if *top > 0 {
                return;
            }
            self.stack.pop();
        }
        out.push(Value {
            kind: self.kind,
            name: std::mem::take(&mut self.name),
            at,
        });
    }
}

#[derive(Default)]
pub struct Connection {
    request: Stream,
    response: Stream,
    pending: VecDeque<(u64, Option<What>)>,
    subscribed: bool,
    pub skipped: [u64; 5],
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
        let mut values = Vec::new();
        let stream = if request {
            &mut self.request
        } else {
            &mut self.response
        };
        if stream
            .push(data, missing, at, request, &mut values)
            .is_err()
        {
            stream.desync();
            self.skipped[2] += 1;
            if !request {
                self.skipped[1] += self.pending.len() as u64;
                self.pending.clear();
            }
        }
        let mut done = Vec::new();
        for v in values {
            if request {
                let name = v.name.to_ascii_uppercase();
                if name == b"MONITOR" {
                    return Err(Error::Unsupported);
                }
                if matches!(
                    name.as_slice(),
                    b"SUBSCRIBE" | b"PSUBSCRIBE" | b"SSUBSCRIBE"
                ) {
                    self.subscribed = true;
                }
                if self.pending.len() == PIPELINE_LIMIT {
                    return Err(Error::Limit);
                }
                self.pending.push_back((v.at, command(&name)));
            } else if v.kind == b'>' || (self.subscribed && self.pending.is_empty()) {
                done.push(Completed {
                    status: 0,
                    latency_ns: 0,
                    what: None,
                });
            } else if let Some((sent, what)) = self.pending.pop_front() {
                if let Some(latency_ns) = v.at.checked_sub(sent) {
                    done.push(Completed {
                        status: 0,
                        latency_ns,
                        what,
                    });
                }
            } else {
                self.skipped[3] += 1;
            }
        }
        Ok(done)
    }

    /// Bulk bytes still to come whose place in the stream is already known.
    pub fn known_body(&self, request: bool) -> Option<u64> {
        let stream = if request {
            &self.request
        } else {
            &self.response
        };
        stream.bulk.filter(|_| !stream.lost)
    }

    pub fn close(&mut self, _at: u64) -> Vec<Completed> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn latencies(v: Vec<Completed>) -> Vec<u64> {
        v.into_iter().map(|c| c.latency_ns).collect()
    }

    #[test]
    fn pipelined_commands_get_replies_in_order_across_events() {
        let mut c = Connection::default();
        c.push_capture(true, b"*2\r\n$3\r\nGET\r\n$1\r\nk\r\n*1\r\n$4\r\nPI", 0, 10)
            .unwrap();
        c.push_capture(true, b"NG\r\n", 0, 11).unwrap();
        assert_eq!(c.pending.len(), 2);
        assert_eq!(
            latencies(c.push_capture(false, b"$5\r\nhel", 0, 15).unwrap()),
            Vec::<u64>::new()
        );
        assert_eq!(
            latencies(c.push_capture(false, b"lo\r\n+PONG\r\n", 0, 20).unwrap()),
            [10, 9]
        );
    }

    #[test]
    fn nested_and_resp3_replies_and_pushes() {
        let mut c = Connection::default();
        c.push_capture(true, b"*1\r\n$4\r\nSCAN\r\n*1\r\n$5\r\nHELLO\r\n", 0, 1)
            .unwrap();
        let reply =
            b"*2\r\n$1\r\n0\r\n*2\r\n$1\r\na\r\n$-1\r\n>2\r\n+x\r\n+y\r\n%1\r\n+k\r\n:1\r\n";
        assert_eq!(
            latencies(c.push_capture(false, reply, 0, 5).unwrap()),
            [4, 0, 4]
        );
        assert_eq!(c.skipped, [0; 5]);
    }

    #[test]
    fn a_large_value_past_the_capture_keeps_framing_and_published_messages_count() {
        let mut c = Connection::default();
        c.push_capture(true, b"*2\r\n$3\r\nGET\r\n$1\r\nk\r\n", 0, 1)
            .unwrap();
        let head = b"$100000\r\nxxxx";
        let missing = 100_000 - 4 + 2;
        assert!(c.push_capture(false, head, missing, 3).unwrap().len() == 1);
        c.push_capture(true, b"*2\r\n$9\r\nsubscribe\r\n$1\r\nc\r\n", 0, 4)
            .unwrap();
        let confirm = b"*3\r\n$9\r\nsubscribe\r\n$1\r\nc\r\n:1\r\n";
        assert_eq!(
            latencies(c.push_capture(false, confirm, 0, 6).unwrap()),
            [2]
        );
        let message = b"*3\r\n$7\r\nmessage\r\n$1\r\nc\r\n$2\r\nhi\r\n";
        assert_eq!(
            latencies(c.push_capture(false, message, 0, 9).unwrap()),
            [0]
        );
        assert_eq!(
            c.push_capture(true, b"*1\r\n$7\r\nMONITOR\r\n", 0, 10),
            Err(Error::Unsupported)
        );
    }

    #[test]
    fn a_command_is_named_without_its_arguments() {
        let mut c = Connection::default();
        c.push_capture(true, b"*2\r\n$3\r\nget\r\n$6\r\nsecret\r\n", 0, 5)
            .unwrap();
        let done = c.push_capture(false, b"$1\r\nx\r\n", 0, 9).unwrap();
        let what = done[0].what.clone().unwrap();
        assert_eq!(what.op.to_ascii_uppercase(), "GET");
        assert_eq!(what.target, "");
    }
}
