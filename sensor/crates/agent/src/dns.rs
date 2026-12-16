//! DNS over UDP: every event is one datagram. Queries and responses are
//! told apart by the QR bit and matched by id, so a resolver's parallel A and
//! AAAA queries count as two requests, as Pixie counts them.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::http1::{Completed, Error};
use std::collections::VecDeque;

const PENDING_LIMIT: usize = 256;
const HEADER: usize = 12;
/// A query unanswered this long counts as timed out (the resolver default
/// is 5 s).
const TIMEOUT_NS: u64 = 5_000_000_000;
/// `Completed.status` of a query that never got a response. An rcode is four
/// bits, so no answer can carry it.
pub const TIMED_OUT: u16 = 0x100;

fn timed_out() -> Completed {
    Completed {
        status: TIMED_OUT,
        latency_ns: 0,
        what: None,
    }
}

#[derive(Default)]
pub struct Connection {
    pending: VecDeque<(u16, u64)>,
    pub skipped: [u64; 5],
}

impl Connection {
    /// Datagrams frame themselves: a lost one leaves the others intact.
    pub fn desync(&mut self) {}

    pub fn push_capture(
        &mut self,
        _request: bool,
        data: &[u8],
        _missing: u64,
        at: u64,
    ) -> Result<Vec<Completed>, Error> {
        // Queries nobody answered in time are timeouts, found whenever the
        // socket next speaks.
        let mut done = Vec::new();
        while let Some(&(_, sent)) = self.pending.front() {
            if at.saturating_sub(sent) <= TIMEOUT_NS {
                break;
            }
            self.pending.pop_front();
            done.push(timed_out());
        }
        if data.len() < HEADER {
            self.skipped[2] += 1;
            return Ok(done);
        }
        let id = u16::from_be_bytes([data[0], data[1]]);
        if data[2] & 0x80 == 0 {
            if self.pending.len() == PENDING_LIMIT {
                self.pending.pop_front();
                self.skipped[3] += 1;
                done.push(timed_out());
            }
            self.pending.push_back((id, at));
            return Ok(done);
        }
        let Some(i) = self.pending.iter().position(|(q, _)| *q == id) else {
            self.skipped[3] += 1;
            return Ok(done);
        };
        let (_, sent) = self.pending.remove(i).expect("position is in range");
        done.extend(at.checked_sub(sent).map(|latency_ns| Completed {
            // The response code: the low four bits of the second flags byte.
            status: u16::from(data[3] & 0x0f),
            latency_ns,
            what: None,
        }));
        Ok(done)
    }

    /// The socket is gone (closed, or idle too long): what is still waiting
    /// never got its response.
    pub fn close(&mut self, _at: u64) -> Vec<Completed> {
        self.pending.drain(..).map(|_| timed_out()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: u16, response: bool) -> Vec<u8> {
        rcode_message(id, response, 0)
    }

    fn rcode_message(id: u16, response: bool, rcode: u8) -> Vec<u8> {
        let mut m = id.to_be_bytes().to_vec();
        m.extend_from_slice(&[
            if response { 0x81 } else { 0x01 },
            0x80 | rcode,
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            0,
        ]);
        m.extend_from_slice(b"\x07example\x03com\x00\x00\x01\x00\x01");
        m
    }

    #[test]
    fn parallel_queries_match_their_responses_by_id() {
        let mut c = Connection::default();
        c.push_capture(true, &message(1, false), 0, 10).unwrap();
        c.push_capture(true, &message(2, false), 0, 11).unwrap();
        let second = c.push_capture(false, &message(2, true), 0, 15).unwrap();
        let first = c.push_capture(false, &message(1, true), 0, 20).unwrap();
        assert_eq!((second[0].latency_ns, first[0].latency_ns), (4, 10));
        c.push_capture(false, &message(9, true), 0, 21).unwrap();
        assert_eq!(c.skipped[3], 1);
    }

    #[test]
    fn the_response_code_is_the_status() {
        let mut c = Connection::default();
        for (id, rcode) in [(1, 0), (2, 2), (3, 3), (4, 5), (5, 11)] {
            c.push_capture(true, &message(id, false), 0, 10).unwrap();
            let done = c
                .push_capture(false, &rcode_message(id, true, rcode), 0, 20)
                .unwrap();
            assert_eq!(done[0].status, u16::from(rcode));
        }
        // The flags' other bits (RA, AD) do not leak into it.
        c.push_capture(true, &message(6, false), 0, 10).unwrap();
        let mut m = rcode_message(6, true, 3);
        m[3] |= 0xf0;
        assert_eq!(c.push_capture(false, &m, 0, 20).unwrap()[0].status, 3);
    }

    #[test]
    fn unanswered_queries_time_out_by_age_cap_and_close() {
        let mut c = Connection::default();
        c.push_capture(true, &message(1, false), 0, 0).unwrap();
        // Within the window: still waiting.
        assert!(c
            .push_capture(true, &message(2, false), 0, TIMEOUT_NS)
            .unwrap()
            .is_empty());
        // Past it: the first is a timeout when the socket next speaks.
        let done = c
            .push_capture(true, &message(3, false), 0, TIMEOUT_NS + 1)
            .unwrap();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].status, TIMED_OUT);
        // The response to a timed-out query matches nothing.
        let late = c
            .push_capture(false, &message(1, true), 0, TIMEOUT_NS + 2)
            .unwrap();
        assert!(late.is_empty());
        // Closing times out whatever is left (queries 2 and 3).
        let closed = c.close(TIMEOUT_NS + 3);
        assert_eq!(closed.len(), 2);
        assert!(closed.iter().all(|d| d.status == TIMED_OUT));
        assert!(c.close(0).is_empty());

        // The cap evicts the oldest as a timeout.
        let mut c = Connection::default();
        let mut timeouts = 0;
        for id in 0..=PENDING_LIMIT as u16 {
            timeouts += c
                .push_capture(true, &message(id, false), 0, 1)
                .unwrap()
                .len();
        }
        assert_eq!(timeouts, 1);
        assert_eq!(c.pending.len(), PENDING_LIMIT);
    }
}
