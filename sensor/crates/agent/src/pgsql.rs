//! PostgreSQL wire protocol framing, counted as Pixie's stitcher counts:
//! one request per Query, Parse, Bind, Describe or Execute message, each
//! ended by its own reply (CommandComplete/EmptyQueryResponse for a Query or
//! Execute, ParseComplete, BindComplete, RowDescription/NoData) or by an
//! ErrorResponse, after which the server skips everything up to the next
//! Sync. Like Pixie, a portal Describe and a Bind to a named statement whose
//! Parse was not seen on this connection are framed but not counted.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::frames::{be32, Frame, Frames, Layout};
use crate::http1::{Completed, Error, What};
use std::collections::VecDeque;

const PIPELINE_LIMIT: usize = 1024;
const MESSAGE_LIMIT: u32 = 1 << 30;
const SSL_REQUEST: u32 = 80877103;
const GSS_REQUEST: u32 = 80877104;
const CANCEL_REQUEST: u32 = 80877102;
const PROTOCOL_3: u32 = 0x0003_0000;

const CLIENT_TYPES: &[u8] = b"QPBDESCFHXpdcf";
const SERVER_TYPES: &[u8] = b"RSKZTDCEINAtn123sVGHWcdv";

fn typed(h: &[u8]) -> Option<u64> {
    let len = be32(&h[1..])?;
    (4..MESSAGE_LIMIT).contains(&len).then_some(len as u64 - 4)
}

fn untyped(h: &[u8]) -> Option<u64> {
    let len = be32(h)?;
    (8..=10_000).contains(&len).then_some(len as u64 - 4)
}

const TYPED: Layout = Layout {
    header: 5,
    body: typed,
};
const STARTUP: Layout = Layout {
    header: 4,
    body: untyped,
};

/// A startup, SSL, GSS or cancel request: no type byte.
fn is_startup(d: &[u8]) -> bool {
    let (Some(len), Some(code)) = (be32(d), d.get(4..).and_then(be32)) else {
        return false;
    };
    (8..=10_000).contains(&len)
        && (code == PROTOCOL_3
            || code == SSL_REQUEST
            || code == GSS_REQUEST
            || code == CANCEL_REQUEST)
}

fn starts(d: &[u8], types: &[u8]) -> bool {
    let plausible = |d: &[u8]| {
        d.first().is_some_and(|t| types.contains(t))
            && be32(&d[1.min(d.len())..]).is_some_and(|l| (4..MESSAGE_LIMIT).contains(&l))
    };
    if !plausible(d) {
        return false;
    }
    // A second message in the same event must be plausible too.
    let next = be32(&d[1..]).unwrap_or(0) as usize + 1;
    next >= d.len() || plausible(&d[next..])
}

struct Pending {
    kind: u8,
    counted: bool,
    at: u64,
    what: Option<What>,
}

const STATEMENT_LIMIT: usize = 4096;
/// Enough of a Bind for its portal and statement names.
const REQUEST_PREFIX: usize = 256;

/// The first NUL-terminated string of a message body, hashed.
fn name(body: &[u8]) -> Option<(u64, usize)> {
    use std::hash::{Hash, Hasher};
    let end = body.iter().position(|&b| b == 0)?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    body[..end].hash(&mut h);
    Some((if end == 0 { 0 } else { h.finish() | 1 }, end + 1))
}

pub struct Connection {
    request: Frames,
    response: Frames,
    pending: VecDeque<Pending>,
    /// The client asked for SSL/GSS encryption and the one-byte answer is due.
    answer_due: bool,
    /// Named statements parsed on this connection (hashed; 0 is unnamed),
    /// with what a span says about them.
    statements: std::collections::HashMap<u64, Option<What>>,
    /// The unnamed statement, and the statement the last Bind chose.
    unnamed: Option<What>,
    bound: Option<What>,
    /// Messages dropped, by reason (`http1::SKIP_REASONS`).
    pub skipped: [u64; 5],
    frames: Vec<Frame>,
}

impl Default for Connection {
    fn default() -> Self {
        Self {
            request: Frames::new(TYPED, REQUEST_PREFIX),
            response: Frames::new(TYPED, 0),
            pending: VecDeque::new(),
            answer_due: false,
            statements: Default::default(),
            unnamed: None,
            bound: None,
            skipped: [0; 5],
            frames: Vec::new(),
        }
    }
}

impl Connection {
    pub fn desync(&mut self) {
        self.skipped[1] += self.counted();
        self.pending.clear();
        self.request.desync();
        self.response.desync();
        self.answer_due = false;
    }

    fn counted(&self) -> u64 {
        self.pending.iter().filter(|p| p.counted).count() as u64
    }

    pub fn push_capture(
        &mut self,
        request: bool,
        mut data: &[u8],
        missing: u64,
        at: u64,
    ) -> Result<Vec<Completed>, Error> {
        let mut frames = std::mem::take(&mut self.frames);
        frames.clear();
        if request {
            if self.request.idle() && is_startup(data) || self.request.lost && is_startup(data) {
                self.request.lost = false;
                self.request.layout = STARTUP;
            }
            self.request.push(
                data,
                missing,
                at,
                |d| starts(d, CLIENT_TYPES) || is_startup(d),
                &mut frames,
            );
        } else {
            if self.answer_due && !data.is_empty() {
                self.answer_due = false;
                if data[0] != b'N' {
                    return Err(Error::Unsupported);
                }
                data = &data[1..];
            }
            self.response
                .push(data, missing, at, |d| starts(d, SERVER_TYPES), &mut frames);
        }
        self.skipped[0] +=
            std::mem::take(&mut self.request.cut) + std::mem::take(&mut self.response.cut);
        self.skipped[2] +=
            std::mem::take(&mut self.request.invalid) + std::mem::take(&mut self.response.invalid);
        let mut done = Vec::new();
        for f in &frames {
            if request {
                self.client(f)?;
            } else {
                self.server(f, &mut done);
            }
        }
        self.frames = frames;
        Ok(done)
    }

    fn client(&mut self, f: &Frame) -> Result<(), Error> {
        if self.request.layout.header == STARTUP.header {
            // Only the first message has no type byte.
            self.request.layout = TYPED;
            let code = be32(&f.bytes[4..]).unwrap_or(0);
            self.answer_due = code == SSL_REQUEST || code == GSS_REQUEST;
            return Ok(());
        }
        let kind = f.bytes[0];
        let body = f.body(5);
        // Parse, Bind and Execute each count; only what runs gets a span.
        let mut what = None;
        let counted = match kind {
            b'Q' => {
                what = crate::spans::summarize(body);
                true
            }
            b'E' => {
                what = Some(self.bound.clone().unwrap_or_else(|| What {
                    op: "EXECUTE".into(),
                    target: String::new(),
                    ..What::default()
                }));
                true
            }
            b'P' => {
                if let Some((statement, at)) = name(body) {
                    let summary = crate::spans::summarize(&body[at..]);
                    if statement == 0 {
                        self.unnamed = summary;
                    } else if self.statements.len() < STATEMENT_LIMIT {
                        self.statements.insert(statement, summary);
                    }
                }
                true
            }
            // Portal name, then statement name.
            b'B' => match name(body).and_then(|(_, at)| name(&body[at..])) {
                Some((0, _)) => {
                    self.bound = self.unnamed.clone();
                    true
                }
                Some((statement, _)) => match self.statements.get(&statement) {
                    Some(summary) => {
                        self.bound = summary.clone();
                        true
                    }
                    None => {
                        self.bound = None;
                        false
                    }
                },
                None => false,
            },
            b'D' => body.first() == Some(&b'S'),
            b'S' | b'C' | b'F' => false,
            _ => return Ok(()),
        };
        if self.pending.len() == PIPELINE_LIMIT {
            return Err(Error::Limit);
        }
        self.pending.push_back(Pending {
            kind,
            counted,
            at: f.at,
            what,
        });
        Ok(())
    }

    fn server(&mut self, f: &Frame, done: &mut Vec<Completed>) {
        let kind = f.bytes[0];
        let Some(head) = self.pending.front().map(|p| p.kind) else {
            return;
        };
        let answers = match kind {
            b'1' => head == b'P',
            b'2' => head == b'B',
            b'T' | b'n' => head == b'D',
            b'C' | b'I' => head == b'E' || head == b'Q',
            b's' => head == b'E',
            b'3' => head == b'C',
            b'V' => head == b'F',
            b'Z' => {
                // Everything up to and including the Sync is over.
                if self.pending.iter().any(|p| p.kind == b'S') {
                    while let Some(p) = self.pending.pop_front() {
                        if p.kind == b'S' {
                            break;
                        }
                        if p.counted {
                            self.skipped[3] += 1;
                        }
                    }
                }
                return;
            }
            b'E' if head != b'S' => {
                if let Some(p) = self.pending.pop_front() {
                    complete(&p, f.at, done);
                }
                // The server ignores the rest until Sync.
                while head != b'Q' && self.pending.front().is_some_and(|p| p.kind != b'S') {
                    self.pending.pop_front();
                }
                return;
            }
            _ => false,
        };
        if answers {
            if let Some(p) = self.pending.pop_front() {
                complete(&p, f.at, done);
            }
        }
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

fn complete(p: &Pending, end: u64, done: &mut Vec<Completed>) {
    if p.counted {
        if let Some(latency_ns) = end.checked_sub(p.at) {
            done.push(Completed {
                status: 0,
                latency_ns,
                what: p.what.clone(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut m = vec![kind];
        m.extend_from_slice(&(body.len() as u32 + 4).to_be_bytes());
        m.extend_from_slice(body);
        m
    }

    fn startup() -> Vec<u8> {
        let mut m = 16u32.to_be_bytes().to_vec();
        m.extend_from_slice(&PROTOCOL_3.to_be_bytes());
        m.extend_from_slice(b"user\0x\0\0");
        m
    }

    fn latencies(v: Vec<Completed>) -> Vec<u64> {
        v.into_iter().map(|c| c.latency_ns).collect()
    }

    #[test]
    fn startup_then_simple_query_ends_at_command_complete() {
        let mut c = Connection::default();
        c.push_capture(true, &startup(), 0, 1).unwrap();
        let mut auth = msg(b'R', &[0, 0, 0, 0]);
        auth.extend(msg(b'Z', b"I"));
        assert!(c.push_capture(false, &auth, 0, 2).unwrap().is_empty());
        c.push_capture(true, &msg(b'Q', b"select 1\0"), 0, 10)
            .unwrap();
        let mut reply = msg(b'T', &[0, 0]);
        reply.extend(msg(b'D', &[0, 0]));
        reply.extend(msg(b'C', b"SELECT 1\0"));
        assert_eq!(
            latencies(c.push_capture(false, &reply, 0, 20).unwrap()),
            [10]
        );
        assert!(c
            .push_capture(false, &msg(b'Z', b"I"), 0, 25)
            .unwrap()
            .is_empty());
        assert!(c.pending.is_empty());
    }

    #[test]
    fn extended_protocol_counts_each_message_and_an_error_skips_to_sync() {
        let mut c = Connection::default();
        let mut batch = msg(b'P', b"\0select $1\0\0\0");
        batch.extend(msg(b'B', &[0; 8]));
        batch.extend(msg(b'D', b"P\0"));
        batch.extend(msg(b'E', &[0; 5]));
        batch.extend(msg(b'S', b""));
        c.push_capture(true, &batch, 0, 10).unwrap();
        let mut reply = msg(b'1', b"");
        reply.extend(msg(b'2', b""));
        reply.extend(msg(b'T', &[0, 0]));
        reply.extend(msg(b'D', &[0, 0]));
        reply.extend(msg(b'C', b"SELECT 1\0"));
        reply.extend(msg(b'Z', b"I"));
        // The portal Describe is framed but, as in Pixie, not counted.
        assert_eq!(
            latencies(c.push_capture(false, &reply, 0, 30).unwrap()),
            [20, 20, 20]
        );

        // A Bind counts only for a statement whose Parse was seen.
        let batch = [
            msg(b'P', b"s1\0select 1\0\0\0"),
            msg(b'B', b"\0s1\0\0\0\0\0\0\0"),
            msg(b'B', b"\0s2\0\0\0\0\0\0\0"),
            msg(b'S', b""),
        ]
        .concat();
        c.push_capture(true, &batch, 0, 31).unwrap();
        let reply = [
            msg(b'1', b""),
            msg(b'2', b""),
            msg(b'2', b""),
            msg(b'Z', b"I"),
        ]
        .concat();
        assert_eq!(
            latencies(c.push_capture(false, &reply, 0, 32).unwrap()),
            [1, 1]
        );

        c.push_capture(
            true,
            &[
                msg(b'P', b"\0bad\0\0\0"),
                msg(b'B', &[0; 8]),
                msg(b'S', b""),
            ]
            .concat(),
            0,
            40,
        )
        .unwrap();
        let reply = [msg(b'E', b"SERROR\0\0"), msg(b'Z', b"I")].concat();
        assert_eq!(
            latencies(c.push_capture(false, &reply, 0, 45).unwrap()),
            [5]
        );
        assert!(c.pending.is_empty());
        assert_eq!(c.skipped, [0; 5]);
    }

    #[test]
    fn ssl_refused_continues_and_ssl_accepted_is_unsupported() {
        let mut c = Connection::default();
        let ssl = [8u32.to_be_bytes(), SSL_REQUEST.to_be_bytes()].concat();
        c.push_capture(true, &ssl, 0, 1).unwrap();
        c.push_capture(false, b"N", 0, 2).unwrap();
        c.push_capture(true, &startup(), 0, 3).unwrap();
        c.push_capture(true, &msg(b'Q', b"x\0"), 0, 4).unwrap();
        assert_eq!(
            latencies(c.push_capture(false, &msg(b'I', b""), 0, 6).unwrap()),
            [2]
        );

        let mut c = Connection::default();
        c.push_capture(true, &ssl, 0, 1).unwrap();
        assert_eq!(c.push_capture(false, b"S", 0, 2), Err(Error::Unsupported));
    }

    #[test]
    fn a_large_result_past_the_capture_is_counted_off_without_losing_framing() {
        let mut c = Connection::default();
        c.push_capture(true, &msg(b'Q', b"select big\0"), 0, 10)
            .unwrap();
        let row = msg(b'D', &vec![7u8; 100_000]);
        let captured = &row[..4096];
        c.push_capture(false, captured, (row.len() - 4096) as u64, 20)
            .unwrap();
        let tail = [msg(b'C', b"SELECT 1\0"), msg(b'Z', b"I")].concat();
        assert_eq!(
            latencies(c.push_capture(false, &tail, 0, 30).unwrap()),
            [20]
        );
    }

    #[test]
    fn after_a_gap_the_stream_resumes_at_a_message_boundary() {
        let mut c = Connection::default();
        c.push_capture(true, &msg(b'Q', b"x\0"), 0, 1).unwrap();
        c.desync();
        assert_eq!(c.skipped[1], 1);
        c.push_capture(false, b"garbage that is no message", 0, 2)
            .unwrap();
        c.push_capture(true, &msg(b'Q', b"y\0"), 0, 3).unwrap();
        assert_eq!(
            latencies(
                c.push_capture(false, &msg(b'C', b"SELECT 1\0"), 0, 5)
                    .unwrap()
            ),
            [2]
        );
    }

    fn message(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut m = vec![kind];
        m.extend_from_slice(&(body.len() as u32 + 4).to_be_bytes());
        m.extend_from_slice(body);
        m
    }

    #[test]
    fn spans_name_a_query_and_an_execute_by_verb_and_table() {
        let mut c = Connection::default();
        c.request.layout = TYPED;
        c.push_capture(
            true,
            &message(b'Q', b"SELECT pw FROM users WHERE pw = 'hunter2'\0"),
            0,
            1,
        )
        .unwrap();
        let done = c
            .push_capture(false, &message(b'C', b"SELECT 1\0"), 0, 2)
            .unwrap();
        let what = done[0].what.clone().unwrap();
        assert_eq!(
            (what.op.as_str(), what.target.as_str()),
            ("SELECT", "users")
        );

        let mut flow = message(b'P', b"\0UPDATE t SET a = $1\0\0\0");
        flow.extend(message(b'B', b"\0\0\0\0\0\0\0\0"));
        flow.extend(message(b'E', b"\0\0\0\0\0"));
        flow.extend(message(b'S', b""));
        c.push_capture(true, &flow, 0, 3).unwrap();
        let mut reply = message(b'1', b"");
        reply.extend(message(b'2', b""));
        reply.extend(message(b'C', b"UPDATE 1\0"));
        reply.extend(message(b'Z', b"I"));
        let done = c.push_capture(false, &reply, 0, 4).unwrap();
        let named: Vec<_> = done.iter().filter_map(|d| d.what.clone()).collect();
        assert_eq!(named.len(), 1, "Parse and Bind are not spans");
        assert_eq!(
            (named[0].op.as_str(), named[0].target.as_str()),
            ("UPDATE", "t")
        );
    }
}
