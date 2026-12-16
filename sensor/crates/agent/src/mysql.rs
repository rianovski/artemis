//! MySQL client/server protocol framing, counted as Pixie's stitcher counts:
//! one request per command packet (sequence 0), ended by its OK, ERR or the
//! end of its result set. Commands the server does not answer (QUIT,
//! STMT_CLOSE, STMT_SEND_LONG_DATA) count with no wait; those Pixie does not
//! implement (FIELD_LIST, STMT_FETCH, STATISTICS, PROCESS_INFO, CHANGE_USER,
//! the binlog and table dumps) are framed but not counted. The handshake is never seen: the probe starts capturing at the
//! first command.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::frames::{le16, Frame, Frames, Layout};
use crate::http1::{Completed, Error, What};
use std::collections::VecDeque;

const PIPELINE_LIMIT: usize = 128;
const MAX_PACKET: u64 = 0xFF_FFFF;
const MORE_RESULTS: u16 = 0x0008;

const COM_QUIT: u8 = 0x01;
const COM_QUERY: u8 = 0x03;
const COM_FIELD_LIST: u8 = 0x04;
const COM_STMT_PREPARE: u8 = 0x16;
const COM_STMT_EXECUTE: u8 = 0x17;
const COM_STMT_SEND_LONG_DATA: u8 = 0x18;
const COM_STMT_CLOSE: u8 = 0x19;
const COM_STMT_FETCH: u8 = 0x1c;
/// Commands the probe recognises a connection by; any other command byte at
/// sequence 0 is still framed.
const COMMANDS: &[u8] = &[
    0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0c, 0x0d, 0x0e, 0x11, 0x16, 0x17,
    0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1f,
];

fn le24(h: &[u8]) -> Option<u64> {
    Some(u32::from_le_bytes([*h.first()?, *h.get(1)?, *h.get(2)?, 0]) as u64)
}

const LAYOUT: Layout = Layout {
    header: 4,
    body: le24,
};

fn client_starts(d: &[u8]) -> bool {
    d.len() > 4
        && d[3] == 0
        && COMMANDS.contains(&d[4])
        && le24(d).is_some_and(|n| n >= 1 && n + 4 <= d.len() as u64)
}

/// A reply's first packet carries sequence 1.
fn server_starts(d: &[u8]) -> bool {
    d.len() > 4 && d[3] == 1 && le24(d).is_some_and(|n| n >= 1)
}

/// A length-encoded integer and the bytes it took.
fn lenenc(b: &[u8]) -> Option<(u64, usize)> {
    match *b.first()? {
        n @ 0..=0xfa => Some((n as u64, 1)),
        0xfc => Some((le16(&b[1..])? as u64, 3)),
        0xfd => Some((le24(&b[1..])?, 4)),
        0xfe => Some((u64::from_le_bytes(b.get(1..9)?.try_into().ok()?), 9)),
        _ => None,
    }
}

/// Status flags of an OK packet (after its two length-encoded integers).
fn ok_status(p: &[u8]) -> u16 {
    let parse = || {
        let (_, a) = lenenc(p.get(1..)?)?;
        let (_, b) = lenenc(p.get(1 + a..)?)?;
        le16(p.get(1 + a + b..)?)
    };
    parse().unwrap_or(0)
}

/// Where a reply stands.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Reply {
    First,
    /// Column definitions still to come.
    Columns(u64),
    /// Columns are done: a classic EOF or the first row is next.
    AfterColumns,
    Rows,
    /// Parameter and column definitions of a prepared statement.
    Definitions(u64),
    /// LOCAL INFILE: the client sends the file, then the server answers.
    Infile,
}

/// Commands Pixie's stitcher does not record.
const UNCOUNTED: &[u8] = &[0x04, 0x09, 0x0a, 0x11, 0x12, 0x13, 0x1c, 0x1e];

struct Pending {
    command: u8,
    counted: bool,
    at: u64,
    reply: Reply,
    what: Option<What>,
}

pub struct Connection {
    request: Frames,
    response: Frames,
    pending: VecDeque<Pending>,
    /// The last server packet was 16 MiB - 1: the next continues it.
    continued: bool,
    pub skipped: [u64; 5],
    frames: Vec<Frame>,
}

impl Default for Connection {
    fn default() -> Self {
        Self {
            // A command keeps enough of its statement for a span.
            request: Frames::new(LAYOUT, 1 + crate::spans::TARGET_LIMIT),
            response: Frames::new(LAYOUT, 32),
            pending: VecDeque::new(),
            continued: false,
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
        self.continued = false;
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
            self.response
                .push(data, missing, at, server_starts, &mut frames);
        }
        self.skipped[0] +=
            std::mem::take(&mut self.request.cut) + std::mem::take(&mut self.response.cut);
        self.skipped[2] +=
            std::mem::take(&mut self.request.invalid) + std::mem::take(&mut self.response.invalid);
        let mut done = Vec::new();
        let mut i = 0;
        while i < frames.len() {
            if request {
                self.client(&frames[i], &mut done)?;
            } else {
                let next = frames.get(i + 1);
                if self.server(&frames[i], next, &mut done) {
                    i += 1;
                }
            }
            i += 1;
        }
        self.frames = frames;
        Ok(done)
    }

    fn client(&mut self, f: &Frame, done: &mut Vec<Completed>) -> Result<(), Error> {
        let (Some(&seq), Some(&command)) = (f.bytes.get(3), f.bytes.get(4)) else {
            return Ok(());
        };
        if seq != 0 {
            // Authentication or LOCAL INFILE data.
            return Ok(());
        }
        if matches!(command, COM_QUIT | COM_STMT_CLOSE | COM_STMT_SEND_LONG_DATA) {
            done.push(Completed {
                status: 0,
                latency_ns: 0,
                what: None,
            });
            return Ok(());
        }
        if self.pending.len() == PIPELINE_LIMIT {
            return Err(Error::Limit);
        }
        let reply = if command == COM_STMT_FETCH {
            Reply::Rows
        } else {
            Reply::First
        };
        self.pending.push_back(Pending {
            command,
            counted: !UNCOUNTED.contains(&command),
            at: f.at,
            reply,
            what: match command {
                COM_QUERY => crate::spans::summarize(f.body(5)),
                COM_STMT_EXECUTE => Some(What {
                    op: "EXECUTE".into(),
                    target: String::new(),
                    ..What::default()
                }),
                _ => None,
            },
        });
        Ok(())
    }

    /// Reads one server packet; true when it also consumed `next`.
    fn server(&mut self, f: &Frame, next: Option<&Frame>, done: &mut Vec<Completed>) -> bool {
        let continued = std::mem::replace(&mut self.continued, f.len == MAX_PACKET);
        if continued {
            return false;
        }
        let p = f.body(4);
        let (Some(&first), Some(head)) = (p.first(), self.pending.front_mut()) else {
            if !p.is_empty() {
                self.skipped[3] += 1;
            }
            return false;
        };
        let len = f.len;
        let eof = first == 0xfe && len == 5;
        let terminator = first == 0xfe && len < MAX_PACKET;
        let mut finished = false;
        let mut consumed_next = false;
        match head.reply {
            Reply::First => match (head.command, first) {
                (_, 0xff) => finished = true,
                (COM_QUERY | COM_STMT_EXECUTE, 0x00) => {
                    finished = ok_status(p) & MORE_RESULTS == 0;
                }
                (COM_QUERY, 0xfb) => head.reply = Reply::Infile,
                (COM_QUERY | COM_STMT_EXECUTE, _) => match lenenc(p) {
                    Some((n, _)) if n > 0 => head.reply = Reply::Columns(n),
                    _ => finished = true,
                },
                (COM_STMT_PREPARE, 0x00) => {
                    let columns = p.get(5..).and_then(le16).unwrap_or(0) as u64;
                    let params = p.get(7..).and_then(le16).unwrap_or(0) as u64;
                    if columns + params == 0 {
                        finished = true;
                    } else {
                        head.reply = Reply::Definitions(columns + params);
                    }
                }
                (COM_FIELD_LIST, _) if !eof => head.reply = Reply::Definitions(u64::MAX),
                _ => finished = true,
            },
            Reply::Columns(n) => {
                head.reply = if n > 1 {
                    Reply::Columns(n - 1)
                } else {
                    Reply::AfterColumns
                }
            }
            Reply::AfterColumns | Reply::Rows if first == 0xff => finished = true,
            Reply::AfterColumns if eof => head.reply = Reply::Rows,
            Reply::AfterColumns | Reply::Rows if terminator => {
                let status = if eof {
                    p.get(3..).and_then(le16).unwrap_or(0)
                } else {
                    ok_status(p)
                };
                if status & MORE_RESULTS != 0 {
                    head.reply = Reply::First;
                } else {
                    finished = true;
                }
            }
            Reply::AfterColumns => head.reply = Reply::Rows,
            Reply::Rows => {}
            Reply::Definitions(_) if eof => {
                if head.command == COM_FIELD_LIST {
                    finished = true;
                }
            }
            Reply::Definitions(n) => {
                if n > 1 {
                    head.reply = Reply::Definitions(n - 1);
                } else {
                    // A classic trailing EOF comes in the same write.
                    consumed_next =
                        next.is_some_and(|n| n.len == 5 && n.body(4).first() == Some(&0xfe));
                    finished = true;
                }
            }
            Reply::Infile => finished = true,
        }
        if finished {
            let end = if consumed_next {
                next.map_or(f.at, |n| n.at)
            } else {
                f.at
            };
            if let Some(p) = self.pending.pop_front().filter(|p| p.counted) {
                if let Some(latency_ns) = end.checked_sub(p.at) {
                    done.push(Completed {
                        status: 0,
                        latency_ns,
                        what: p.what,
                    });
                }
            }
        }
        consumed_next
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

    fn packet(seq: u8, payload: &[u8]) -> Vec<u8> {
        let n = payload.len() as u32;
        let mut p = vec![n as u8, (n >> 8) as u8, (n >> 16) as u8, seq];
        p.extend_from_slice(payload);
        p
    }

    fn latencies(v: Vec<Completed>) -> Vec<u64> {
        v.into_iter().map(|c| c.latency_ns).collect()
    }

    fn column(seq: u8) -> Vec<u8> {
        packet(seq, b"\x03def\x00\x00\x00\x01a\x00\x0c\x3f\x00")
    }

    #[test]
    fn query_with_classic_eof_result_set() {
        let mut c = Connection::default();
        c.push_capture(true, &packet(0, b"\x03select a"), 0, 10)
            .unwrap();
        let reply = [
            packet(1, b"\x01"),
            column(2),
            packet(3, b"\xfe\x00\x00\x02\x00"),
            packet(4, b"\x01x"),
        ]
        .concat();
        assert!(c.push_capture(false, &reply, 0, 20).unwrap().is_empty());
        let end = packet(5, b"\xfe\x00\x00\x02\x00");
        assert_eq!(latencies(c.push_capture(false, &end, 0, 30).unwrap()), [20]);
    }

    #[test]
    fn query_with_deprecated_eof_ok_and_err_and_unanswered_commands() {
        let mut c = Connection::default();
        c.push_capture(true, &packet(0, b"\x03select a"), 0, 10)
            .unwrap();
        let reply = [
            packet(1, b"\x01"),
            column(2),
            packet(3, b"\x01x"),
            packet(4, b"\xfe\x00\x00\x02\x00\x00\x00"),
        ]
        .concat();
        assert_eq!(
            latencies(c.push_capture(false, &reply, 0, 15).unwrap()),
            [5]
        );
        // STMT_CLOSE has no reply and counts at once.
        assert_eq!(
            latencies(
                c.push_capture(true, &packet(0, b"\x19\x01\x00\x00\x00"), 0, 20)
                    .unwrap()
            ),
            [0]
        );
        c.push_capture(true, &packet(0, b"\x03update t"), 0, 30)
            .unwrap();
        let ok = packet(1, b"\x00\x01\x00\x02\x00\x00\x00");
        assert_eq!(latencies(c.push_capture(false, &ok, 0, 33).unwrap()), [3]);
        c.push_capture(true, &packet(0, b"\x03bad"), 0, 40).unwrap();
        let err = packet(1, b"\xff\x28\x04#42000oops");
        assert_eq!(latencies(c.push_capture(false, &err, 0, 41).unwrap()), [1]);
        assert!(c.pending.is_empty());
    }

    #[test]
    fn multiple_result_sets_and_prepare() {
        let mut c = Connection::default();
        c.push_capture(true, &packet(0, b"\x03call p()"), 0, 10)
            .unwrap();
        let more = [packet(1, b"\x00\x00\x00\x0a\x00\x00\x00")].concat();
        assert!(c.push_capture(false, &more, 0, 12).unwrap().is_empty());
        let last = packet(2, b"\x00\x00\x00\x02\x00\x00\x00");
        assert_eq!(latencies(c.push_capture(false, &last, 0, 14).unwrap()), [4]);

        c.push_capture(true, &packet(0, b"\x16select ?"), 0, 20)
            .unwrap();
        let prepare = [
            packet(1, b"\x00\x01\x00\x00\x00\x01\x00\x01\x00\x00\x00\x00"),
            column(2),
            packet(3, b"\xfe\x00\x00\x02\x00"),
            column(4),
            packet(5, b"\xfe\x00\x00\x02\x00"),
        ]
        .concat();
        assert_eq!(
            latencies(c.push_capture(false, &prepare, 0, 25).unwrap()),
            [5]
        );
        assert!(c.pending.is_empty());
        assert_eq!(c.skipped, [0; 5]);
    }

    #[test]
    fn rows_past_the_capture_keep_framing() {
        let mut c = Connection::default();
        c.push_capture(true, &packet(0, b"\x03select blob"), 0, 10)
            .unwrap();
        let row = packet(3, &vec![b'x'; 50_000]);
        let start = [packet(1, b"\x01"), column(2), row].concat();
        c.push_capture(false, &start[..4096], (start.len() - 4096) as u64, 20)
            .unwrap();
        let end = packet(4, b"\xfe\x00\x00\x02\x00\x00\x00");
        assert_eq!(latencies(c.push_capture(false, &end, 0, 30).unwrap()), [20]);
    }
}
