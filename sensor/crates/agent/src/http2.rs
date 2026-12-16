//! HTTP/2 (gRPC included), counted as Pixie counts it: a stream the client
//! opens with HEADERS is one request, ended by the server's END_STREAM.
//!
//! Statuses come from HPACK. A connection followed from its middle has a
//! dynamic table whose older entries are unknown; the entries inserted since
//! are the newest, at the front, so they are known, and a `:status` behind
//! an older entry reads 0 until the encoder sends it again.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::frames::{be32, Frame, Frames, Layout};
use crate::http1::{Completed, Error, What};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, OnceLock};

pub const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const HEADER: usize = 9;
const STREAM_LIMIT: usize = 1024;
/// A larger header block is not decoded, and that side's table is lost.
const BLOCK_LIMIT: usize = 16384;
const TABLE_SIZE: usize = 4096;

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const RST_STREAM: u8 = 3;
const SETTINGS: u8 = 4;
const PUSH_PROMISE: u8 = 5;
const PING: u8 = 6;
const GOAWAY: u8 = 7;
const WINDOW_UPDATE: u8 = 8;
const CONTINUATION: u8 = 9;

const END_STREAM: u8 = 0x1;
const END_HEADERS: u8 = 0x4;
const PADDED: u8 = 0x8;
const PRIORITY: u8 = 0x20;

fn size(h: &[u8]) -> Option<u64> {
    let n = (h[0] as u64) << 16 | (h[1] as u64) << 8 | h[2] as u64;
    (h[3] <= CONTINUATION).then_some(n)
}

const LAYOUT: Layout = Layout {
    header: HEADER,
    body: size,
};

/// Only header blocks are kept; other bodies are counted off.
fn keep(h: &[u8]) -> usize {
    if matches!(h[3], HEADERS | CONTINUATION | PUSH_PROMISE) {
        BLOCK_LIMIT
    } else {
        0
    }
}

fn stream_id(h: &[u8]) -> u32 {
    be32(&h[5..]).unwrap_or(0) & 0x7fff_ffff
}

/// A whole, well-formed frame at the start of `d`: where framing can resume.
fn starts(d: &[u8]) -> bool {
    if d.starts_with(PREFACE) {
        return true;
    }
    if d.len() < HEADER {
        return false;
    }
    let Some(n) = size(d) else { return false };
    let stream = stream_id(d);
    let fits = n + HEADER as u64 <= d.len() as u64;
    fits && match d[3] {
        SETTINGS => stream == 0 && n % 6 == 0,
        PING => stream == 0 && n == 8,
        GOAWAY => stream == 0 && n >= 8,
        WINDOW_UPDATE => n == 4,
        DATA | HEADERS | RST_STREAM => stream != 0,
        _ => false,
    }
}

struct Stream {
    at: u64,
    status: u16,
    what: Option<What>,
}

struct Block {
    stream: u32,
    bytes: Vec<u8>,
    end_stream: bool,
    complete: bool,
    promise: bool,
}

pub struct Connection {
    request: Frames,
    response: Frames,
    /// HPACK decoders and unfinished header blocks: request side, response side.
    tables: [Table; 2],
    blocks: [Option<Block>; 2],
    streams: HashMap<u32, Stream>,
    pub skipped: [u64; 5],
    frames: Vec<Frame>,
}

impl Default for Connection {
    fn default() -> Self {
        let mut request = Frames::new(LAYOUT, 0);
        let mut response = Frames::new(LAYOUT, 0);
        request.keep = Some(keep);
        response.keep = Some(keep);
        Self {
            request,
            response,
            tables: Default::default(),
            blocks: Default::default(),
            streams: HashMap::new(),
            skipped: [0; 5],
            frames: Vec::new(),
        }
    }
}

impl Connection {
    /// Frames delimit themselves, so open streams survive a gap; the header
    /// blocks it may have cut do not.
    pub fn desync(&mut self) {
        self.request.desync();
        self.response.desync();
        for t in &mut self.tables {
            t.lost();
        }
        self.blocks = Default::default();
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
        if request && data.starts_with(PREFACE) && (stream.idle() || stream.lost) {
            data = &data[PREFACE.len()..];
            stream.lost = false;
        }
        let mut frames = std::mem::take(&mut self.frames);
        frames.clear();
        stream.push(data, missing, at, starts, &mut frames);
        self.skipped[0] += std::mem::take(&mut stream.cut);
        self.skipped[2] += std::mem::take(&mut stream.invalid);
        if stream.lost {
            self.tables[!request as usize].lost();
            self.blocks[!request as usize] = None;
        }
        let mut done = Vec::new();
        for f in &frames {
            self.frame(request, f, &mut done);
        }
        self.frames = frames;
        Ok(done)
    }

    fn frame(&mut self, request: bool, f: &Frame, done: &mut Vec<Completed>) {
        let side = !request as usize;
        let (kind, flags, id) = (f.bytes[3], f.bytes[4], stream_id(&f.bytes));
        let whole = f.bytes.len() as u64 == HEADER as u64 + f.len;
        if kind != CONTINUATION && self.blocks[side].take().is_some() {
            // A header block must not be interleaved with other frames.
            self.tables[side].lost();
        }
        match kind {
            HEADERS | PUSH_PROMISE => {
                if kind == HEADERS && request && !self.streams.contains_key(&id) {
                    self.open(id, f.at);
                }
                let (fragment, complete) = fragment(kind, flags, f.body(HEADER), whole);
                self.blocks[side] = Some(Block {
                    stream: id,
                    bytes: fragment.to_vec(),
                    end_stream: kind == HEADERS && flags & END_STREAM != 0,
                    complete,
                    promise: kind == PUSH_PROMISE,
                });
            }
            CONTINUATION => match self.blocks[side].as_mut() {
                Some(b) if b.stream == id => {
                    b.complete &= whole && b.bytes.len() + f.body(HEADER).len() <= BLOCK_LIMIT;
                    if b.complete {
                        b.bytes.extend_from_slice(f.body(HEADER));
                    }
                }
                _ => {
                    self.blocks[side] = None;
                    self.tables[side].lost();
                    return;
                }
            },
            DATA if !request && flags & END_STREAM != 0 => self.end(id, f.at, done),
            RST_STREAM => {
                self.streams.remove(&id);
            }
            _ => {}
        }
        if matches!(kind, HEADERS | PUSH_PROMISE | CONTINUATION) && flags & END_HEADERS != 0 {
            if let Some(b) = self.blocks[side].take() {
                self.finish(request, b, f.at, done);
            }
        }
    }

    fn open(&mut self, id: u32, at: u64) {
        if self.streams.len() >= STREAM_LIMIT {
            // A stream whose end was lost; the oldest goes.
            if let Some(&oldest) = self
                .streams
                .iter()
                .min_by_key(|(_, s)| s.at)
                .map(|(k, _)| k)
            {
                self.streams.remove(&oldest);
                self.skipped[1] += 1;
            }
        }
        self.streams.insert(
            id,
            Stream {
                at,
                status: 0,
                what: None,
            },
        );
    }

    fn finish(&mut self, request: bool, b: Block, at: u64, done: &mut Vec<Completed>) {
        let table = &mut self.tables[!request as usize];
        let decoded = if b.complete {
            table.decode(&b.bytes).unwrap_or_else(|()| {
                table.lost();
                Decoded::default()
            })
        } else {
            table.lost();
            Decoded::default()
        };
        if request && !b.promise {
            // A path behind a dynamic entry older than the capture is unknown;
            // the request still counts, named by its method alone.
            if let (Some(s), Some(op)) = (self.streams.get_mut(&b.stream), decoded.method) {
                let target = decoded.path.as_deref().unwrap_or_default();
                let (path, query) = target.split_once('?').unwrap_or((target, ""));
                s.what = Some(What {
                    op: op.to_string(),
                    target: path.to_string(),
                    host: decoded.authority.map(|h| h.to_string()).unwrap_or_default(),
                    query: query.to_string(),
                    user_agent: decoded
                        .user_agent
                        .map(|u| u.to_string())
                        .unwrap_or_default(),
                    trace: decoded
                        .traceparent
                        .and_then(|t| crate::http1::traceparent_of(t.as_bytes())),
                });
            }
        }
        if request || b.promise {
            return;
        }
        let status = decoded.status;
        if let (Some(s), Some(status)) = (self.streams.get_mut(&b.stream), status) {
            // Informational responses (1xx) come before the real one.
            if s.status == 0 && status >= 200 {
                s.status = status;
            }
        }
        if b.end_stream {
            self.end(b.stream, at, done);
        }
    }

    fn end(&mut self, id: u32, at: u64, done: &mut Vec<Completed>) {
        match self.streams.remove(&id) {
            Some(s) => {
                if let Some(latency_ns) = at.checked_sub(s.at) {
                    done.push(Completed {
                        status: s.status,
                        latency_ns,
                        what: s.what,
                    });
                }
            }
            // Pushed streams are even; an odd one opened before we followed.
            None if id % 2 == 1 => self.skipped[3] += 1,
            None => {}
        }
    }

    /// Body bytes still to come whose place in the stream is already known;
    /// header blocks are always read.
    pub fn known_body(&self, request: bool) -> Option<u64> {
        let f = if request {
            &self.request
        } else {
            &self.response
        };
        match f.header() {
            Some(h) if keep(h) > 0 => None,
            _ => f.known_body(),
        }
    }

    pub fn close(&mut self, _at: u64) -> Vec<Completed> {
        Vec::new()
    }
}

/// The header block fragment of a HEADERS or PUSH_PROMISE body, without
/// padding and priority, and whether all of it was captured.
fn fragment(kind: u8, flags: u8, body: &[u8], whole: bool) -> (&[u8], bool) {
    let pad = if flags & PADDED != 0 { 1 } else { 0 };
    let skip =
        pad + if kind == HEADERS && flags & PRIORITY != 0 {
            5
        } else {
            0
        } + if kind == PUSH_PROMISE { 4 } else { 0 };
    let Some(rest) = body.get(skip..) else {
        return (&[], false);
    };
    if !whole {
        return (&[], false);
    }
    let padding = if pad == 1 { body[0] as usize } else { 0 };
    match rest.len().checked_sub(padding) {
        Some(n) => (&rest[..n], true),
        None => (&[], false),
    }
}

/// The static table's name lengths (RFC 7541 Appendix A); 8..=14 are
/// `:status` with the values in `STATIC_STATUS`.
const STATIC_NAMES: [&str; 61] = [
    ":authority",
    ":method",
    ":method",
    ":path",
    ":path",
    ":scheme",
    ":scheme",
    ":status",
    ":status",
    ":status",
    ":status",
    ":status",
    ":status",
    ":status",
    "accept-charset",
    "accept-encoding",
    "accept-language",
    "accept-ranges",
    "accept",
    "access-control-allow-origin",
    "age",
    "allow",
    "authorization",
    "cache-control",
    "content-disposition",
    "content-encoding",
    "content-language",
    "content-length",
    "content-location",
    "content-range",
    "content-type",
    "cookie",
    "date",
    "etag",
    "expect",
    "expires",
    "from",
    "host",
    "if-match",
    "if-modified-since",
    "if-none-match",
    "if-range",
    "if-unmodified-since",
    "last-modified",
    "link",
    "location",
    "max-forwards",
    "proxy-authenticate",
    "proxy-authorization",
    "range",
    "referer",
    "refresh",
    "retry-after",
    "server",
    "set-cookie",
    "strict-transport-security",
    "transfer-encoding",
    "user-agent",
    "vary",
    "via",
    "www-authenticate",
];
const STATIC_STATUS: [u16; 7] = [200, 204, 206, 304, 400, 404, 500];

#[derive(Clone, Copy, PartialEq)]
enum Pseudo {
    Status,
    Method,
    Path,
    Authority,
    UserAgent,
    TraceParent,
    Other,
}

#[derive(Clone)]
struct Field {
    name_len: usize,
    pseudo: Pseudo,
    status: Option<u16>,
    /// A `:method` value, a `:path` value as `path?query` (the query as
    /// `http1::query_of` keeps it), an `:authority` as a hostname
    /// (`http1::host_name`), or a `user-agent` (`http1::user_agent_of`).
    value: Option<Arc<str>>,
}

#[derive(Default)]
struct Decoded {
    status: Option<u16>,
    method: Option<Arc<str>>,
    path: Option<Arc<str>>,
    authority: Option<Arc<str>>,
    user_agent: Option<Arc<str>>,
    traceparent: Option<Arc<str>>,
}

impl Decoded {
    fn take(&mut self, field: &Field) {
        match field.pseudo {
            Pseudo::Status => self.status = self.status.or(field.status),
            Pseudo::Method if self.method.is_none() => self.method = field.value.clone(),
            Pseudo::Path if self.path.is_none() => self.path = field.value.clone(),
            Pseudo::Authority if self.authority.is_none() => self.authority = field.value.clone(),
            Pseudo::UserAgent if self.user_agent.is_none() => self.user_agent = field.value.clone(),
            Pseudo::TraceParent if self.traceparent.is_none() => {
                self.traceparent = field.value.clone()
            }
            _ => {}
        }
    }
}

fn pseudo(name: &[u8]) -> Pseudo {
    match name {
        b":status" => Pseudo::Status,
        b":method" => Pseudo::Method,
        b":path" => Pseudo::Path,
        b":authority" => Pseudo::Authority,
        b"user-agent" => Pseudo::UserAgent,
        b"traceparent" => Pseudo::TraceParent,
        _ => Pseudo::Other,
    }
}

/// A `:method`, `:path`, `:authority` or `user-agent` value worth keeping.
fn kept_value(kind: Pseudo, value: &[u8]) -> Option<Arc<str>> {
    if kind == Pseudo::Authority {
        let host = crate::http1::host_name(value);
        return (!host.is_empty()).then(|| Arc::from(host.as_str()));
    }
    if kind == Pseudo::UserAgent {
        let agent = crate::http1::user_agent_of(value);
        return (!agent.is_empty()).then(|| Arc::from(agent.as_str()));
    }
    if kind == Pseudo::TraceParent {
        crate::http1::traceparent_of(value)?;
        return std::str::from_utf8(value).ok().map(|v| Arc::from(v.trim()));
    }
    if !matches!(kind, Pseudo::Method | Pseudo::Path) {
        return None;
    }
    if kind == Pseudo::Path {
        let target = std::str::from_utf8(value).ok()?;
        let path = crate::http1::path_of(target);
        let query = crate::http1::query_of(target);
        return Some(Arc::from(
            if query.is_empty() {
                path
            } else {
                format!("{path}?{query}")
            }
            .as_str(),
        ));
    }
    let end = value
        .iter()
        .position(|b| matches!(b, b'?' | b'#'))
        .unwrap_or(value.len())
        .min(crate::spans::TARGET_LIMIT);
    std::str::from_utf8(&value[..end]).ok().map(Arc::from)
}

/// One side's HPACK dynamic table, as far as it is known: sizes, `:status`,
/// and `:method` and `:path` values only.
struct Table {
    /// Entries inserted since this side was followed, newest first.
    entries: VecDeque<(usize, Field)>,
    size: usize,
    max: usize,
}

impl Default for Table {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            size: 0,
            max: TABLE_SIZE,
        }
    }
}

impl Table {
    fn lost(&mut self) {
        self.entries.clear();
        self.size = 0;
    }

    fn evict(&mut self) {
        while self.size > self.max {
            match self.entries.pop_back() {
                Some((n, _)) => self.size -= n,
                None => self.size = 0,
            }
        }
    }

    /// Inserts with a size no larger than the real one: an entry kept too
    /// long is never referenced, while one evicted too early would be.
    fn insert(&mut self, size: usize, field: Field) {
        self.size += size;
        self.entries.push_front((size, field));
        self.evict();
    }

    fn lookup(&self, index: usize) -> Option<Field> {
        match index {
            0 => None,
            1..=61 => {
                let status = (8..=14).contains(&index).then(|| STATIC_STATUS[index - 8]);
                let (kind, value) = match index {
                    1 => (Pseudo::Authority, None),
                    2 => (Pseudo::Method, Some("GET")),
                    3 => (Pseudo::Method, Some("POST")),
                    4 => (Pseudo::Path, Some("/")),
                    5 => (Pseudo::Path, Some("/index.html")),
                    8..=14 => (Pseudo::Status, None),
                    58 => (Pseudo::UserAgent, None),
                    _ => (Pseudo::Other, None),
                };
                Some(Field {
                    name_len: STATIC_NAMES[index - 1].len(),
                    pseudo: kind,
                    status,
                    value: value.map(Arc::from),
                })
            }
            _ => self.entries.get(index - 62).map(|(_, f)| f.clone()),
        }
    }

    /// Decodes a whole header block; the first `:status`, `:method` and
    /// `:path` it carries.
    fn decode(&mut self, mut b: &[u8]) -> Result<Decoded, ()> {
        let mut decoded = Decoded::default();
        while let Some(&c) = b.first() {
            if c & 0x80 != 0 {
                let (i, n) = integer(b, 7)?;
                b = &b[n..];
                if i == 0 {
                    return Err(());
                }
                if let Some(f) = self.lookup(i) {
                    decoded.take(&f);
                }
            } else if c & 0xe0 == 0x20 {
                let (max, n) = integer(b, 5)?;
                b = &b[n..];
                self.max = max;
                self.evict();
            } else {
                let indexing = c & 0x40 != 0;
                let (i, n) = integer(b, if indexing { 6 } else { 4 })?;
                b = &b[n..];
                let name = if i == 0 {
                    let (s, n) = string(b)?;
                    b = &b[n..];
                    Some((s.len(), pseudo(&s)))
                } else {
                    self.lookup(i).map(|f| (f.name_len, f.pseudo))
                };
                let (value, n) = string(b)?;
                b = &b[n..];
                let kind = name.map_or(Pseudo::Other, |(_, k)| k);
                let field = Field {
                    name_len: name.map_or(0, |(n, _)| n),
                    pseudo: kind,
                    status: (kind == Pseudo::Status)
                        .then(|| parse_status(&value))
                        .flatten(),
                    value: kept_value(kind, &value),
                };
                decoded.take(&field);
                if indexing {
                    self.insert(field.name_len + value.len() + 32, field);
                }
            }
        }
        Ok(decoded)
    }
}

fn parse_status(v: &[u8]) -> Option<u16> {
    (v.len() == 3 && v.iter().all(u8::is_ascii_digit))
        .then(|| v.iter().fold(0u16, |n, d| n * 10 + (d - b'0') as u16))
}

/// An HPACK integer with an `n`-bit prefix, and the bytes it took.
fn integer(b: &[u8], n: u32) -> Result<(usize, usize), ()> {
    let mask = (1usize << n) - 1;
    let first = *b.first().ok_or(())? as usize & mask;
    if first < mask {
        return Ok((first, 1));
    }
    let mut v = mask;
    for (i, &byte) in b.iter().enumerate().skip(1).take(4) {
        v += ((byte & 0x7f) as usize) << (7 * (i - 1));
        if byte & 0x80 == 0 {
            return Ok((v, i + 1));
        }
    }
    Err(())
}

/// An HPACK string literal, decoded, and the bytes it took.
fn string(b: &[u8]) -> Result<(Vec<u8>, usize), ()> {
    let huffman = b.first().ok_or(())? & 0x80 != 0;
    let (len, n) = integer(b, 7)?;
    let raw = b.get(n..n + len).ok_or(())?;
    let value = if huffman {
        huffman_decode(raw)?
    } else {
        raw.to_vec()
    };
    Ok((value, n + len))
}

/// Code lengths of RFC 7541's canonical Huffman code, by symbol (256 is EOS).
const CODE_LENGTHS: [u8; 257] = [
    13, 23, 28, 28, 28, 28, 28, 28, 28, 24, 30, 28, 28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 30, 28,
    28, 28, 28, 28, 28, 28, 28, 28, 6, 10, 10, 12, 13, 6, 8, 11, 10, 10, 8, 11, 8, 6, 6, 6, 5, 5,
    5, 6, 6, 6, 6, 6, 6, 6, 7, 8, 15, 6, 12, 10, 13, 6, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 7, 7, 7, 7, 8, 7, 8, 13, 19, 13, 14, 6, 15, 5, 6, 5, 6, 5, 6, 6, 6, 5, 7, 7, 6, 6,
    6, 5, 6, 7, 6, 5, 5, 6, 7, 7, 7, 7, 7, 15, 11, 14, 13, 28, 20, 22, 20, 20, 22, 22, 22, 23, 22,
    23, 23, 23, 23, 23, 24, 23, 24, 24, 22, 23, 24, 23, 23, 23, 23, 21, 22, 23, 22, 23, 23, 24, 22,
    21, 20, 22, 22, 23, 23, 21, 23, 22, 22, 24, 21, 22, 23, 23, 21, 21, 22, 21, 23, 22, 23, 23, 20,
    22, 22, 22, 23, 22, 22, 23, 26, 26, 20, 19, 22, 23, 22, 25, 26, 26, 26, 27, 27, 26, 24, 25, 19,
    21, 26, 27, 27, 26, 27, 24, 21, 21, 26, 26, 28, 27, 27, 27, 20, 24, 20, 21, 22, 21, 21, 23, 22,
    22, 25, 25, 24, 24, 26, 23, 26, 27, 26, 26, 27, 27, 27, 27, 27, 28, 27, 27, 27, 27, 27, 26, 30,
];

struct Huffman {
    first: [u32; 31],
    start: [u16; 31],
    count: [u16; 31],
    symbols: [u16; 257],
}

fn huffman() -> &'static Huffman {
    static TABLE: OnceLock<Huffman> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut h = Huffman {
            first: [0; 31],
            start: [0; 31],
            count: [0; 31],
            symbols: [0; 257],
        };
        let mut order: Vec<u16> = (0..257).collect();
        order.sort_by_key(|&s| (CODE_LENGTHS[s as usize], s));
        h.symbols.copy_from_slice(&order);
        let mut code = 0u32;
        let mut index = 0u16;
        for len in 1..=30 {
            let count = CODE_LENGTHS.iter().filter(|&&l| l as usize == len).count() as u16;
            h.first[len] = code;
            h.start[len] = index;
            h.count[len] = count;
            index += count;
            code = (code + count as u32) << 1;
        }
        h
    })
}

fn huffman_decode(b: &[u8]) -> Result<Vec<u8>, ()> {
    let h = huffman();
    let mut out = Vec::with_capacity(b.len() * 8 / 5);
    let (mut code, mut len) = (0u32, 0usize);
    for &byte in b {
        for bit in (0..8).rev() {
            code = code << 1 | (byte >> bit & 1) as u32;
            len += 1;
            if len > 30 {
                return Err(());
            }
            let offset = code.wrapping_sub(h.first[len]);
            if code >= h.first[len] && offset < h.count[len] as u32 {
                let symbol = h.symbols[(h.start[len] as u32 + offset) as usize];
                if symbol == 256 {
                    return Err(());
                }
                out.push(symbol as u8);
                code = 0;
                len = 0;
            }
        }
    }
    // Padding is the most significant bits of EOS: up to seven ones.
    if len > 7 || code != (1 << len) - 1 {
        return Err(());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(kind: u8, flags: u8, stream: u32, body: &[u8]) -> Vec<u8> {
        let n = body.len() as u32;
        let mut f = vec![(n >> 16) as u8, (n >> 8) as u8, n as u8, kind, flags];
        f.extend_from_slice(&stream.to_be_bytes());
        f.extend_from_slice(body);
        f
    }

    fn statuses(v: &[Completed]) -> Vec<(u16, u64)> {
        v.iter().map(|c| (c.status, c.latency_ns)).collect()
    }

    #[test]
    fn huffman_decodes_rfc_examples() {
        // RFC 7541 C.4.1: "www.example.com".
        let b = [
            0xf1, 0xe3, 0xc2, 0xe5, 0xf2, 0x3a, 0x6b, 0xa0, 0xab, 0x90, 0xf4, 0xff,
        ];
        assert_eq!(huffman_decode(&b).unwrap(), b"www.example.com");
        // C.6.1: "302" and "Mon, 21 Oct 2013 20:13:21 GMT".
        assert_eq!(huffman_decode(&[0x64, 0x02]).unwrap(), b"302");
        assert!(huffman_decode(&[0xff, 0xff, 0xff, 0xff]).is_err());
    }

    #[test]
    fn rfc_response_examples_keep_the_dynamic_table() {
        // RFC 7541 C.5: three responses, the second and third reusing entries.
        let mut t = Table {
            max: 256,
            ..Default::default()
        };
        let first = b"\x48\x03\x33\x30\x32\x58\x07\x70\x72\x69\x76\x61\x74\x65\x61\x1d\x4d\x6f\x6e\x2c\x20\x32\x31\x20\x4f\x63\x74\x20\x32\x30\x31\x33\x20\x32\x30\x3a\x31\x33\x3a\x32\x31\x20\x47\x4d\x54\x6e\x17\x68\x74\x74\x70\x73\x3a\x2f\x2f\x77\x77\x77\x2e\x65\x78\x61\x6d\x70\x6c\x65\x2e\x63\x6f\x6d";
        assert_eq!(t.decode(first).unwrap().status, Some(302));
        assert_eq!(t.size, 222);
        // ":status: 307" evicts ":status: 302".
        assert_eq!(
            t.decode(b"\x48\x03\x33\x30\x37\xc1\xc0\xbf")
                .unwrap()
                .status,
            Some(307)
        );
        assert_eq!(t.size, 222);
        let third = b"\x88\xc1\x61\x1d\x4d\x6f\x6e\x2c\x20\x32\x31\x20\x4f\x63\x74\x20\x32\x30\x31\x33\x20\x32\x30\x3a\x31\x33\x3a\x32\x32\x20\x47\x4d\x54\xc0\x5a\x04\x67\x7a\x69\x70\x77\x38\x66\x6f\x6f\x3d\x41\x53\x44\x4a\x4b\x48\x51\x4b\x42\x5a\x58\x4f\x51\x57\x45\x4f\x50\x49\x55\x41\x58\x51\x57\x45\x4f\x49\x55\x3b\x20\x6d\x61\x78\x2d\x61\x67\x65\x3d\x33\x36\x30\x30\x3b\x20\x76\x65\x72\x73\x69\x6f\x6e\x3d\x31";
        assert_eq!(t.decode(third).unwrap().status, Some(200));
        assert_eq!(t.size, 215);
        // The table's newest entry, as the encoder would reference it next.
        assert_eq!(t.lookup(62).map(|f| f.name_len), Some(10));
    }

    #[test]
    fn streams_end_at_the_server_end_stream_with_their_status() {
        let mut c = Connection::default();
        let mut client = PREFACE.to_vec();
        client.extend(frame(SETTINGS, 0, 0, &[]));
        client.extend(frame(HEADERS, END_HEADERS, 1, b"\x83\x86\x84"));
        client.extend(frame(DATA, END_STREAM, 1, b"hello"));
        client.extend(frame(HEADERS, END_HEADERS | END_STREAM, 3, b"\x82\x86\x84"));
        assert!(c.push_capture(true, &client, 0, 10).unwrap().is_empty());
        // Stream 3 gets a literal 503, inserted into the table; stream 1 a
        // 200 with a body and gRPC trailers.
        let mut server = frame(SETTINGS, 1, 0, &[]);
        server.extend(frame(HEADERS, END_HEADERS | END_STREAM, 3, b"\x48\x03503"));
        server.extend(frame(HEADERS, END_HEADERS, 1, b"\x88"));
        server.extend(frame(DATA, 0, 1, &[0; 300]));
        let missing = (server.len() - 60) as u64;
        let done = c.push_capture(false, &server[..60], missing, 14).unwrap();
        assert_eq!(statuses(&done), [(503, 4)]);
        let trailers = frame(
            HEADERS,
            END_HEADERS | END_STREAM,
            1,
            b"\x40\x0bgrpc-status\x010",
        );
        assert_eq!(
            statuses(&c.push_capture(false, &trailers, 0, 20).unwrap()),
            [(200, 10)]
        );
        // The next 503 refers to the dynamic entry.
        c.push_capture(
            true,
            &frame(HEADERS, END_HEADERS | END_STREAM, 5, b"\x82"),
            0,
            30,
        )
        .unwrap();
        let done = c
            .push_capture(
                false,
                &frame(HEADERS, END_HEADERS | END_STREAM, 5, b"\xbf"),
                0,
                33,
            )
            .unwrap();
        assert_eq!(statuses(&done), [(503, 3)]);
        assert!(c.streams.is_empty());
        assert_eq!(c.skipped, [0; 5]);
    }

    #[test]
    fn continuation_and_a_connection_followed_from_its_middle() {
        let mut c = Connection::default();
        // No preface: the client's next request and a WINDOW_UPDATE.
        let mut client = frame(WINDOW_UPDATE, 0, 0, &[0, 0, 1, 0]);
        client.extend(frame(HEADERS, 0, 7, b"\x83"));
        client.extend(frame(CONTINUATION, END_HEADERS, 7, b"\x84"));
        c.push_capture(true, &client, 0, 1).unwrap();
        // A status behind an entry inserted before we followed reads 0.
        let mut server = frame(HEADERS, END_HEADERS, 7, b"\xc5");
        server.extend(frame(DATA, END_STREAM, 7, b"x"));
        assert_eq!(
            statuses(&c.push_capture(false, &server, 0, 9).unwrap()),
            [(0, 8)]
        );
        // A response to a stream opened before we followed is not counted.
        let late = frame(DATA, END_STREAM, 5, b"");
        assert!(c.push_capture(false, &late, 0, 10).unwrap().is_empty());
        assert_eq!(c.skipped[3], 1);
    }

    #[test]
    fn framing_resumes_on_a_whole_frame_after_a_gap() {
        let mut c = Connection::default();
        let headers = frame(HEADERS, END_HEADERS, 1, b"\x83");
        c.push_capture(true, &headers[..4], 100, 1).unwrap();
        assert_eq!(c.skipped[0], 1);
        assert!(!starts(b"\x00\x00\x05\x00\x00\x00\x00\x00\x00"));
        c.push_capture(true, &frame(HEADERS, END_HEADERS, 3, b"\x83"), 0, 2)
            .unwrap();
        let done = c
            .push_capture(
                false,
                &frame(HEADERS, END_HEADERS | END_STREAM, 3, b"\x88"),
                0,
                5,
            )
            .unwrap();
        assert_eq!(statuses(&done), [(200, 3)]);
    }

    #[test]
    fn a_request_is_named_by_method_and_path_without_its_query() {
        let mut c = Connection::default();
        // Indexed GET, literal :path (indexed name 4) never indexed, then a
        // second request referring to the same path from the dynamic table.
        let path = b"/a.B/C?t=secret";
        let mut block = vec![0x82, 0x44, path.len() as u8];
        block.extend_from_slice(path);
        let mut frame = vec![
            0,
            0,
            block.len() as u8,
            HEADERS,
            END_HEADERS | END_STREAM,
            0,
            0,
            0,
            1,
        ];
        frame.extend_from_slice(&block);
        c.push_capture(true, &frame, 0, 5).unwrap();
        let answer = [0, 0, 1, HEADERS, END_HEADERS | END_STREAM, 0, 0, 0, 1, 0x88];
        let done = c.push_capture(false, &answer, 0, 9).unwrap();
        let what = done[0].what.clone().unwrap();
        assert_eq!((what.op.as_str(), what.target.as_str()), ("GET", "/a.B/C"));
        assert_eq!(done[0].status, 200);

        let second = [
            0,
            0,
            2,
            HEADERS,
            END_HEADERS | END_STREAM,
            0,
            0,
            0,
            3,
            0x82,
            0xbe,
        ];
        c.push_capture(true, &second, 0, 10).unwrap();
        let answer = [0, 0, 1, HEADERS, END_HEADERS | END_STREAM, 0, 0, 0, 3, 0x88];
        let done = c.push_capture(false, &answer, 0, 11).unwrap();
        assert_eq!(done[0].what.clone().unwrap().target, "/a.B/C");
    }

    #[test]
    fn a_request_names_its_authority_as_a_hostname() {
        let mut c = Connection::default();
        // GET, :authority (static name 1) indexed, :path (name 4) indexed.
        let authority = b"Shop.Example.co.id:443";
        let mut block = vec![0x82, 0x41, authority.len() as u8];
        block.extend_from_slice(authority);
        block.extend_from_slice(&[0x44, 2, b'/', b'x']);
        let mut frame = vec![
            0,
            0,
            block.len() as u8,
            HEADERS,
            END_HEADERS | END_STREAM,
            0,
            0,
            0,
            1,
        ];
        frame.extend_from_slice(&block);
        c.push_capture(true, &frame, 0, 5).unwrap();
        let answer = [0, 0, 1, HEADERS, END_HEADERS | END_STREAM, 0, 0, 0, 1, 0x88];
        let done = c.push_capture(false, &answer, 0, 9).unwrap();
        assert_eq!(done[0].what.clone().unwrap().host, "shop.example.co.id");
        // The next request names both from the dynamic table: :path is 62,
        // :authority 63.
        let second = [
            0,
            0,
            3,
            HEADERS,
            END_HEADERS | END_STREAM,
            0,
            0,
            0,
            3,
            0x82,
            0xbe,
            0xbf,
        ];
        c.push_capture(true, &second, 0, 10).unwrap();
        let answer = [0, 0, 1, HEADERS, END_HEADERS | END_STREAM, 0, 0, 0, 3, 0x88];
        let done = c.push_capture(false, &answer, 0, 11).unwrap();
        let what = done[0].what.clone().unwrap();
        assert_eq!(
            (what.target.as_str(), what.host.as_str()),
            ("/x", "shop.example.co.id")
        );
    }

    #[test]
    fn a_request_carries_its_traceparent() {
        let mut c = Connection::default();
        // GET, :path "/" (index 4), then traceparent as a literal with a new name.
        let tp = b"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        let mut block = vec![0x82, 0x84, 0x00, 11];
        block.extend_from_slice(b"traceparent");
        block.push(tp.len() as u8);
        block.extend_from_slice(tp);
        let mut frame = vec![
            0,
            0,
            block.len() as u8,
            HEADERS,
            END_HEADERS | END_STREAM,
            0,
            0,
            0,
            1,
        ];
        frame.extend_from_slice(&block);
        c.push_capture(true, &frame, 0, 5).unwrap();
        let answer = [0, 0, 1, HEADERS, END_HEADERS | END_STREAM, 0, 0, 0, 1, 0x88];
        let done = c.push_capture(false, &answer, 0, 9).unwrap();
        let what = done[0].what.clone().unwrap();
        assert_eq!(what.trace, crate::http1::traceparent_of(tp));
        assert!(what.trace.is_some());
    }

    #[test]
    fn a_request_carries_its_redacted_query_and_user_agent() {
        let mut c = Connection::default();
        // GET, :path (name 4) and user-agent (name 58) both indexed.
        let path = b"/news?page=2&token=x";
        let agent = b"okhttp/4.12";
        let mut block = vec![0x82, 0x44, path.len() as u8];
        block.extend_from_slice(path);
        block.extend_from_slice(&[0x7a, agent.len() as u8]);
        block.extend_from_slice(agent);
        let mut frame = vec![
            0,
            0,
            block.len() as u8,
            HEADERS,
            END_HEADERS | END_STREAM,
            0,
            0,
            0,
            1,
        ];
        frame.extend_from_slice(&block);
        c.push_capture(true, &frame, 0, 5).unwrap();
        let answer = [0, 0, 1, HEADERS, END_HEADERS | END_STREAM, 0, 0, 0, 1, 0x88];
        let done = c.push_capture(false, &answer, 0, 9).unwrap();
        let what = done[0].what.clone().unwrap();
        assert_eq!(
            (
                what.target.as_str(),
                what.query.as_str(),
                what.user_agent.as_str()
            ),
            ("/news", "page=2&token=<redacted>", "okhttp/4.12")
        );
        // Both again from the dynamic table: user-agent is 62, :path 63.
        let second = [
            0,
            0,
            3,
            HEADERS,
            END_HEADERS | END_STREAM,
            0,
            0,
            0,
            3,
            0x82,
            0xbf,
            0xbe,
        ];
        c.push_capture(true, &second, 0, 10).unwrap();
        let answer = [0, 0, 1, HEADERS, END_HEADERS | END_STREAM, 0, 0, 0, 3, 0x88];
        let done = c.push_capture(false, &answer, 0, 11).unwrap();
        let what = done[0].what.clone().unwrap();
        assert_eq!(
            (
                what.target.as_str(),
                what.query.as_str(),
                what.user_agent.as_str()
            ),
            ("/news", "page=2&token=<redacted>", "okhttp/4.12")
        );
    }

    #[test]
    fn a_path_older_than_the_capture_still_counts_by_its_method() {
        let mut c = Connection::default();
        // POST (static 3), then a dynamic entry this capture never saw.
        let request = [
            0,
            0,
            2,
            HEADERS,
            END_HEADERS | END_STREAM,
            0,
            0,
            0,
            5,
            0x83,
            0xc5,
        ];
        c.push_capture(true, &request, 0, 5).unwrap();
        let answer = [0, 0, 1, HEADERS, END_HEADERS | END_STREAM, 0, 0, 0, 5, 0x88];
        let done = c.push_capture(false, &answer, 0, 9).unwrap();
        let what = done[0].what.clone().unwrap();
        assert_eq!((what.op.as_str(), what.target.as_str()), ("POST", ""));
    }
}
