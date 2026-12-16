//! Splits one direction of a length-prefixed protocol (PostgreSQL, MySQL,
//! Kafka) into messages. Only a message's header and the first bytes of its
//! body are kept; the rest is counted off, so bytes the probe did not copy
//! cost nothing when they fall inside a body whose length is known.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

/// How a protocol frames its messages: the header size and the body length
/// a complete header announces (`None` when the header is not plausible).
#[derive(Clone, Copy)]
pub struct Layout {
    pub header: usize,
    pub body: fn(&[u8]) -> Option<u64>,
}

/// One message: its header and up to `prefix` bytes of body, and when its
/// last byte was seen.
#[derive(Debug)]
pub struct Frame {
    pub bytes: Vec<u8>,
    /// Body length as the header announced it.
    pub len: u64,
    pub at: u64,
}

impl Frame {
    pub fn body(&self, header: usize) -> &[u8] {
        &self.bytes[header.min(self.bytes.len())..]
    }
}

pub struct Frames {
    pub layout: Layout,
    prefix: usize,
    /// Body bytes to keep, by header, in place of `prefix`.
    pub keep: Option<fn(&[u8]) -> usize>,
    head: Vec<u8>,
    left: Option<u64>,
    len: u64,
    /// Framing lost: bytes are dropped until an event starts a message.
    pub lost: bool,
    /// Gaps that cut a header, so a message could not be framed.
    pub cut: u64,
    /// Headers that announced an implausible length.
    pub invalid: u64,
}

impl Frames {
    pub fn new(layout: Layout, prefix: usize) -> Self {
        Self {
            layout,
            prefix,
            keep: None,
            head: Vec::new(),
            left: None,
            len: 0,
            lost: false,
            cut: 0,
            invalid: 0,
        }
    }

    /// Between messages, with nothing of the next one read yet.
    pub fn idle(&self) -> bool {
        !self.lost && self.left.is_none() && self.head.is_empty()
    }

    /// Body bytes still to come of the message being read.
    pub fn known_body(&self) -> Option<u64> {
        self.left.filter(|_| !self.lost)
    }

    /// The header of the message whose body is being read.
    pub fn header(&self) -> Option<&[u8]> {
        self.left
            .filter(|_| !self.lost)
            .map(|_| &self.head[..self.layout.header])
    }

    pub fn desync(&mut self) {
        self.head.clear();
        self.left = None;
        self.lost = true;
    }

    /// Feeds one captured event: `data` then `missing` bytes the probe did
    /// not copy. `starts` decides whether an event can begin a message when
    /// framing was lost.
    pub fn push(
        &mut self,
        mut data: &[u8],
        missing: u64,
        at: u64,
        starts: impl Fn(&[u8]) -> bool,
        out: &mut Vec<Frame>,
    ) {
        if self.lost {
            if data.is_empty() || !starts(data) {
                return;
            }
            self.lost = false;
        }
        while !data.is_empty() {
            match self.left {
                None => {
                    let take = (self.layout.header - self.head.len()).min(data.len());
                    self.head.extend_from_slice(&data[..take]);
                    data = &data[take..];
                    if self.head.len() < self.layout.header {
                        break;
                    }
                    match (self.layout.body)(&self.head) {
                        Some(n) => {
                            self.left = Some(n);
                            self.len = n;
                        }
                        None => {
                            self.invalid += 1;
                            self.desync();
                            return;
                        }
                    }
                }
                Some(n) => {
                    let take = (n.min(data.len() as u64)) as usize;
                    let prefix = match self.keep {
                        Some(keep) => keep(&self.head[..self.layout.header]),
                        None => self.prefix,
                    };
                    let room = (self.layout.header + prefix).saturating_sub(self.head.len());
                    self.head.extend_from_slice(&data[..take.min(room)]);
                    data = &data[take..];
                    self.left = Some(n - take as u64);
                }
            }
            self.emit(at, out);
        }
        if missing > 0 {
            match self.left {
                Some(n) if missing <= n => {
                    self.left = Some(n - missing);
                    self.emit(at, out);
                }
                _ => {
                    self.cut += 1;
                    self.desync();
                }
            }
        }
    }

    fn emit(&mut self, at: u64, out: &mut Vec<Frame>) {
        if self.left == Some(0) {
            self.left = None;
            out.push(Frame {
                bytes: std::mem::take(&mut self.head),
                len: self.len,
                at,
            });
        }
    }
}

pub fn be16(b: &[u8]) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(..2)?.try_into().ok()?))
}

pub fn be32(b: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(..4)?.try_into().ok()?))
}

pub fn le16(b: &[u8]) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(..2)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> Layout {
        Layout {
            header: 2,
            body: |h| Some(h[1] as u64),
        }
    }

    #[test]
    fn messages_split_across_events_and_gaps_inside_bodies_are_counted_off() {
        let mut f = Frames::new(layout(), 2);
        let mut out = Vec::new();
        f.push(b"a", 0, 1, |_| true, &mut out);
        f.push(b"\x05xy", 0, 2, |_| true, &mut out);
        assert!(out.is_empty());
        f.push(b"z", 2, 3, |_| true, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].bytes, b"a\x05xy");
        assert_eq!((out[0].len, out[0].at), (5, 3));
        f.push(b"b\x00c\x01q", 0, 4, |_| true, &mut out);
        assert_eq!(out.len(), 3);
        assert!(f.idle());
    }

    #[test]
    fn a_gap_in_a_header_waits_for_an_event_that_starts_a_message() {
        let mut f = Frames::new(layout(), 0);
        let mut out = Vec::new();
        f.push(b"a", 3, 1, |_| true, &mut out);
        assert_eq!(f.cut, 1);
        f.push(b"junk", 0, 2, |d| d[0] == b'm', &mut out);
        assert!(out.is_empty());
        f.push(b"m\x00", 0, 3, |d| d[0] == b'm', &mut out);
        assert_eq!(out.len(), 1);
    }
}
