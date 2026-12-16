//! Bounded HTTP/1 framing. Bodies, headers and query strings are discarded;
//! only a matched request's end time, method, path and completed response
//! status survive.
//!
//! Capture has gaps (bounded copies, lost perf events). A gap inside a body
//! whose framing is then unknown does not end the connection: the stream
//! resynchronises at the next event that starts a message, as Pixie does,
//! and the interrupted response ends at its last observed bytes.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::collections::VecDeque;

const HEADER_LIMIT: usize = 16 * 1024;
const PIPELINE_LIMIT: usize = 128;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Limit,
    Unsupported,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Completed {
    pub status: u16,
    pub latency_ns: u64,
    /// What a span may say about this request; nothing means no span.
    pub what: Option<What>,
}

/// A request as a span names it: an HTTP method and path, an SQL verb and
/// table, a Redis command.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct What {
    pub op: String,
    pub target: String,
    /// The request's Host (HTTP/1) or :authority (HTTP/2) as a lower-case
    /// hostname without its port, when it is one (`host_name`); "" otherwise.
    pub host: String,
    /// An HTTP request's query string without its `?`, values of keys that
    /// look secret replaced (`query_of`); "" when there is none.
    pub query: String,
    /// An HTTP request's User-Agent, printable ASCII only (`user_agent_of`).
    pub user_agent: String,
    /// The W3C trace context the request carried (`traceparent_of`): an SDK,
    /// a mobile or web app, or a proxy that propagates it put the request in
    /// that trace, and its span joins it.
    pub trace: Option<TraceParent>,
}

/// A `traceparent` header: the trace and the span that sent the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraceParent {
    pub trace_id: [u8; 16],
    pub parent_id: [u8; 8],
}

/// A W3C `traceparent` value (`00-<32 hex>-<16 hex>-<2 hex>`), or None for
/// anything else, an all-zero id included. A later version is read by its
/// first four fields, as the specification asks.
pub fn traceparent_of(value: &[u8]) -> Option<TraceParent> {
    let v = std::str::from_utf8(value).ok()?.trim();
    let mut parts = v.split('-');
    let (version, trace, parent, flags) =
        (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if version.len() != 2
        || version.eq_ignore_ascii_case("ff")
        || trace.len() != 32
        || parent.len() != 16
        || flags.len() != 2
    {
        return None;
    }
    if version == "00" && parts.next().is_some() {
        return None;
    }
    let hex = |text: &str, out: &mut [u8]| -> Option<()> {
        for (i, pair) in text.as_bytes().chunks(2).enumerate() {
            out[i] = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        Some(())
    };
    let mut flag = [0u8; 1];
    hex(version, &mut flag)?;
    hex(flags, &mut flag)?;
    let mut trace_id = [0u8; 16];
    let mut parent_id = [0u8; 8];
    hex(trace, &mut trace_id)?;
    hex(parent, &mut parent_id)?;
    if trace_id.iter().all(|b| *b == 0) || parent_id.iter().all(|b| *b == 0) {
        return None;
    }
    Some(TraceParent {
        trace_id,
        parent_id,
    })
}

/// The longest query string a span carries.
pub const QUERY_LIMIT: usize = 512;
/// The longest User-Agent a span carries.
pub const USER_AGENT_LIMIT: usize = 256;

/// Key fragments whose values a span never carries, after Datadog's default
/// query obfuscation: credentials, tokens, signatures and sessions.
const SECRET_PARTS: [&str; 12] = [
    "pass",
    "pwd",
    "secret",
    "token",
    "auth",
    "signature",
    "signed",
    "session",
    "cookie",
    "jwt",
    "bearer",
    "credential",
];
/// Whole keys (or key endings, for `key`) whose values a span never carries.
const SECRET_KEYS: [&str; 8] = ["key", "code", "otp", "pin", "sig", "nik", "ssn", "ticket"];

/// A request target's query, without `?` and fragment, capped at
/// `QUERY_LIMIT` on a parameter boundary. A value is replaced by
/// `<redacted>` when its key names a secret or it looks like one itself (a
/// JWT, an e-mail address, a long opaque string).
pub fn query_of(target: &str) -> String {
    let Some((_, query)) = target.split_once('?') else {
        return String::new();
    };
    let query = query.split('#').next().unwrap_or("");
    let mut out = String::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if !key.bytes().all(|b| b.is_ascii_graphic())
            || !value.bytes().all(|b| b.is_ascii_graphic())
        {
            continue;
        }
        let value = if secret_key(key) || secret_value(value) {
            "<redacted>"
        } else {
            value
        };
        let part = if pair.contains('=') {
            format!("{key}={value}")
        } else {
            key.to_string()
        };
        if out.len() + part.len() + 1 > QUERY_LIMIT {
            break;
        }
        if !out.is_empty() {
            out.push('&');
        }
        out.push_str(&part);
    }
    out
}

fn secret_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    SECRET_PARTS.iter().any(|s| key.contains(s))
        || SECRET_KEYS.contains(&key.as_str())
        || key.ends_with("_key")
        || key.ends_with("apikey")
        || key.ends_with("-key")
}

fn secret_value(value: &str) -> bool {
    let decoded = value.replace("%40", "@").replace("%2540", "@");
    decoded.starts_with("eyJ")
        || decoded.contains('@')
        || (value.len() >= 32
            && value.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(b, b'-' | b'_' | b'.' | b'%' | b'+' | b'/' | b'=')
            }))
}

/// A User-Agent value when it is printable ASCII, capped at
/// `USER_AGENT_LIMIT`; "" otherwise.
pub fn user_agent_of(value: &[u8]) -> String {
    let v = value.trim_ascii();
    if v.is_empty() || !v.iter().all(|b| (0x20..0x7f).contains(b)) {
        return String::new();
    }
    String::from_utf8_lossy(&v[..v.len().min(USER_AGENT_LIMIT)]).into_owned()
}

/// A Host or :authority value as a plain lower-case hostname without its
/// port, or "" for anything else (an address, a bracketed IPv6, a name that
/// is not one): the hub joins a client's calls to the gateway that answered
/// them by it, and an address says nothing a span does not already carry.
pub fn host_name(value: &[u8]) -> String {
    let Ok(v) = std::str::from_utf8(value) else {
        return String::new();
    };
    let v = v.trim();
    let v = match v.rsplit_once(':') {
        Some((h, port)) if !h.contains(':') && port.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => v,
    };
    let v = v.strip_suffix('.').unwrap_or(v);
    if v.is_empty()
        || v.len() > 253
        || !v.contains('.')
        || v.parse::<std::net::IpAddr>().is_ok()
        || !v
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        || v.split('.')
            .any(|label| label.is_empty() || label.len() > 63)
    {
        return String::new();
    }
    v.to_ascii_lowercase()
}

enum Body {
    Header,
    Fixed(u64),
    Size(Vec<u8>),
    Chunk(u64),
    Crlf(u8),
    Trailer(Vec<u8>),
    Close,
    Done,
    /// Framing lost; bytes are discarded until an event starts a message.
    Resync,
}

struct Stream {
    header: Vec<u8>,
    started: u64,
    body: Body,
    status: u16,
    /// A message's header was parsed and its end not yet seen.
    open: bool,
    /// When this direction last carried bytes.
    last_at: u64,
}
impl Default for Stream {
    fn default() -> Self {
        Self {
            header: Vec::new(),
            started: 0,
            body: Body::Header,
            status: 0,
            open: false,
            last_at: 0,
        }
    }
}

enum Token {
    Request { what: What, at: u64 },
    Response,
    End(u16, u64),
}

fn starts_message(data: &[u8], request: bool) -> bool {
    if request {
        [
            &b"GET "[..],
            b"HEAD ",
            b"POST ",
            b"PUT ",
            b"DELETE ",
            b"OPTIONS ",
            b"PATCH ",
            b"TRACE ",
            b"CONNECT ",
        ]
        .iter()
        .any(|m| data.starts_with(m))
    } else {
        data.starts_with(b"HTTP/1.")
    }
}

impl Stream {
    /// Skips uncaptured bytes. Where framing cannot place them, the stream
    /// resynchronises; a message whose header was cut is dropped.
    fn skip_body(&mut self, n: u64) {
        if n == 0 {
            return;
        }
        match &mut self.body {
            Body::Fixed(remaining) if n <= *remaining => {
                *remaining -= n;
                if *remaining == 0 {
                    self.body = Body::Done;
                }
            }
            Body::Chunk(remaining) if n <= *remaining => {
                *remaining -= n;
                if *remaining == 0 {
                    self.body = Body::Crlf(0);
                }
            }
            Body::Close | Body::Resync => {}
            Body::Header => self.desync(),
            _ => self.body = Body::Resync,
        }
    }

    /// Forgets the message in progress and waits for the next one.
    fn desync(&mut self) {
        self.header.clear();
        self.body = Body::Resync;
        self.open = false;
    }

    fn step(
        &mut self,
        input: &mut &[u8],
        at: u64,
        method: Option<&str>,
        request: bool,
        fresh: bool,
    ) -> Result<Option<Token>, Error> {
        loop {
            match &mut self.body {
                Body::Done => {
                    self.body = Body::Header;
                    self.open = false;
                    return Ok(Some(Token::End(self.status, at)));
                }
                Body::Resync => {
                    if input.is_empty() {
                        return Ok(None);
                    }
                    if fresh && starts_message(input, request) {
                        self.body = Body::Header;
                        self.header.clear();
                        if self.open {
                            self.open = false;
                            return Ok(Some(Token::End(self.status, self.last_at)));
                        }
                        continue;
                    }
                    *input = &[];
                    return Ok(None);
                }
                Body::Header => {
                    if input.is_empty() {
                        return Ok(None);
                    }
                    if self.header.is_empty() {
                        self.started = at;
                    }
                    self.header.push(input[0]);
                    *input = &input[1..];
                    if self.header.len() > HEADER_LIMIT {
                        return Err(Error::Limit);
                    }
                    if !self.header.ends_with(b"\r\n\r\n") {
                        continue;
                    }
                    let (request, status, length, chunked) = header(&self.header)?;
                    self.header.clear();
                    self.status = status;
                    self.open = true;
                    if status == 101 || (method == Some("CONNECT") && (200..300).contains(&status))
                    {
                        return Err(Error::Unsupported);
                    }
                    let no_body = (status > 0
                        && ((100..200).contains(&status)
                            || status == 204
                            || status == 304
                            || method == Some("HEAD")))
                        || (request.is_some() && !chunked && length.unwrap_or(0) == 0);
                    self.body = if no_body {
                        Body::Done
                    } else if chunked {
                        Body::Size(Vec::new())
                    } else if let Some(n) = length {
                        if n == 0 {
                            Body::Done
                        } else {
                            Body::Fixed(n)
                        }
                    } else {
                        Body::Close
                    };
                    return Ok(Some(match request {
                        Some(what) => Token::Request {
                            what,
                            at: self.started,
                        },
                        None => Token::Response,
                    }));
                }
                Body::Fixed(remaining) | Body::Chunk(remaining) => {
                    if input.is_empty() {
                        return Ok(None);
                    }
                    let n = (*remaining).min(input.len() as u64) as usize;
                    *remaining -= n as u64;
                    *input = &input[n..];
                    if *remaining == 0 {
                        self.body = if matches!(self.body, Body::Chunk(_)) {
                            Body::Crlf(0)
                        } else {
                            Body::Done
                        };
                    }
                }
                Body::Size(line) => {
                    if input.is_empty() {
                        return Ok(None);
                    }
                    line.push(input[0]);
                    *input = &input[1..];
                    if line.len() > 128 {
                        return Err(Error::Limit);
                    }
                    if line.ends_with(b"\r\n") {
                        let digits = line[..line.len() - 2]
                            .split(|b| *b == b';')
                            .next()
                            .ok_or(Error::Invalid)?;
                        let digits = std::str::from_utf8(digits).map_err(|_| Error::Invalid)?;
                        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
                            return Err(Error::Invalid);
                        }
                        let n = u64::from_str_radix(digits, 16).map_err(|_| Error::Invalid)?;
                        self.body = if n == 0 {
                            Body::Trailer(Vec::new())
                        } else {
                            Body::Chunk(n)
                        };
                    }
                }
                Body::Crlf(n) => {
                    if input.is_empty() {
                        return Ok(None);
                    }
                    if input[0] != if *n == 0 { b'\r' } else { b'\n' } {
                        return Err(Error::Invalid);
                    }
                    *input = &input[1..];
                    *n += 1;
                    if *n == 2 {
                        self.body = Body::Size(Vec::new());
                    }
                }
                Body::Trailer(line) => {
                    if input.is_empty() {
                        return Ok(None);
                    }
                    line.push(input[0]);
                    *input = &input[1..];
                    if line.len() > HEADER_LIMIT {
                        return Err(Error::Limit);
                    }
                    if line == b"\r\n" || line.ends_with(b"\r\n\r\n") {
                        self.body = Body::Done;
                    }
                }
                Body::Close => {
                    *input = &[];
                    return Ok(None);
                }
            }
        }
    }
}

/// A request target without its query, bounded.
pub fn path_of(target: &str) -> String {
    let path = target.split(['?', '#']).next().unwrap_or("");
    let mut end = path.len().min(crate::spans::TARGET_LIMIT);
    while !path.is_char_boundary(end) {
        end -= 1;
    }
    path[..end].to_string()
}

type Header = (Option<What>, u16, Option<u64>, bool);
fn header(data: &[u8]) -> Result<Header, Error> {
    let mut lines = data.split(|b| *b == b'\n');
    let start =
        std::str::from_utf8(lines.next().ok_or(Error::Invalid)?).map_err(|_| Error::Invalid)?;
    let parts: Vec<_> = start.split_ascii_whitespace().collect();
    let (request, status) = if parts
        .first()
        .is_some_and(|s| matches!(*s, "HTTP/1.0" | "HTTP/1.1"))
    {
        let status = parts.get(1).ok_or(Error::Invalid)?;
        if status.len() != 3 || !status.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::Invalid);
        }
        let status = status.parse::<u16>().map_err(|_| Error::Invalid)?;
        if !(100..600).contains(&status) {
            return Err(Error::Invalid);
        }
        (None, status)
    } else {
        if parts.len() != 3
            || !matches!(parts[2], "HTTP/1.0" | "HTTP/1.1")
            || !matches!(
                parts[0],
                "GET"
                    | "HEAD"
                    | "POST"
                    | "PUT"
                    | "DELETE"
                    | "OPTIONS"
                    | "PATCH"
                    | "TRACE"
                    | "CONNECT"
            )
        {
            return Err(Error::Unsupported);
        }
        (
            Some(What {
                op: parts[0].to_string(),
                target: path_of(parts[1]),
                query: query_of(parts[1]),
                ..What::default()
            }),
            0,
        )
    };
    let mut request = request;
    let mut length = None;
    let mut transfer = None;
    for line in lines {
        if line == b"\r" || line.is_empty() {
            break;
        }
        let line = line.strip_suffix(b"\r").ok_or(Error::Invalid)?;
        if line.is_empty() {
            continue;
        }
        let colon = line.iter().position(|b| *b == b':').ok_or(Error::Invalid)?;
        let name = &line[..colon];
        if name.eq_ignore_ascii_case(b"content-length") {
            let value = std::str::from_utf8(&line[colon + 1..])
                .map_err(|_| Error::Invalid)?
                .trim();
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Error::Invalid);
            }
            let n = value.parse::<u64>().map_err(|_| Error::Invalid)?;
            if length.is_some_and(|old| old != n) {
                return Err(Error::Invalid);
            }
            length = Some(n);
        } else if name.eq_ignore_ascii_case(b"host") {
            if let Some(what) = request.as_mut() {
                if what.host.is_empty() {
                    what.host = host_name(&line[colon + 1..]);
                }
            }
        } else if name.eq_ignore_ascii_case(b"user-agent") {
            if let Some(what) = request.as_mut() {
                if what.user_agent.is_empty() {
                    what.user_agent = user_agent_of(&line[colon + 1..]);
                }
            }
        } else if name.eq_ignore_ascii_case(b"traceparent") {
            if let Some(what) = request.as_mut() {
                if what.trace.is_none() {
                    what.trace = traceparent_of(&line[colon + 1..]);
                }
            }
        } else if name.eq_ignore_ascii_case(b"transfer-encoding") {
            if transfer.is_some() {
                return Err(Error::Invalid);
            }
            transfer = Some(
                std::str::from_utf8(&line[colon + 1..])
                    .map_err(|_| Error::Invalid)?
                    .trim()
                    .to_ascii_lowercase(),
            );
        }
    }
    if transfer.is_some() && length.is_some() {
        return Err(Error::Invalid);
    }
    let chunked = transfer.as_ref().is_some_and(|s| {
        s.split(',')
            .next_back()
            .is_some_and(|s| s.trim() == "chunked")
    });
    if transfer.is_some() && !chunked {
        return Err(Error::Unsupported);
    }
    Ok((request, status, length, chunked))
}

struct Request {
    what: What,
    at: u64,
}

impl Request {
    fn what(self) -> Option<What> {
        Some(self.what)
    }
}
pub const SKIP_REASONS: [&str; 5] = [
    "cut_header",
    "gap_in_flight",
    "unframeable",
    "unmatched_response",
    "out_of_order",
];

#[derive(Default)]
pub struct Connection {
    request: Stream,
    response: Stream,
    pending: VecDeque<Request>,
    /// Messages dropped because they could not be framed or matched, by
    /// reason (`SKIP_REASONS`).
    pub skipped: [u64; 5],
}

impl Connection {
    pub fn push_capture(
        &mut self,
        request: bool,
        data: &[u8],
        missing: u64,
        at: u64,
    ) -> Result<Vec<Completed>, Error> {
        let mut done = self.push(request, data, at)?;
        let stream = self.stream(request);
        let cut_header =
            missing > 0 && matches!(stream.body, Body::Header) && !stream.header.is_empty();
        stream.skip_body(missing);
        if cut_header {
            self.skipped[0] += 1;
            if !request {
                self.pending.pop_front();
            }
        }
        done.extend(self.push(request, &[], at)?);
        Ok(done)
    }

    fn stream(&mut self, request: bool) -> &mut Stream {
        if request {
            &mut self.request
        } else {
            &mut self.response
        }
    }

    /// After a gap of unknown size: nothing in flight can be matched.
    pub fn desync(&mut self) {
        self.skipped[1] += self.pending.len() as u64;
        self.pending.clear();
        self.request.desync();
        self.response.desync();
    }

    pub fn push(
        &mut self,
        request: bool,
        mut data: &[u8],
        at: u64,
    ) -> Result<Vec<Completed>, Error> {
        let mut completed = Vec::new();
        let length = data.len();
        loop {
            let fresh = length > 0 && data.len() == length;
            let method = self.pending.front().map(|p| p.what.op.clone());
            let stream = self.stream(request);
            let token = match stream.step(&mut data, at, method.as_deref(), request, fresh) {
                Ok(Some(token)) => token,
                Ok(None) => break,
                Err(Error::Invalid) => {
                    // An unframeable message is dropped, not the connection.
                    stream.desync();
                    self.skipped[2] += 1;
                    if !request {
                        self.pending.pop_front();
                    }
                    continue;
                }
                Err(error) => return Err(error),
            };
            match token {
                Token::Request { what, at } if request => {
                    // Without pipelining, a new request means the response
                    // whose end was lost to a gap has finished.
                    if self.response.open && matches!(self.response.body, Body::Resync) {
                        self.response.open = false;
                        if let Some(p) = self.pending.pop_front() {
                            if let Some(latency_ns) = self.response.last_at.checked_sub(p.at) {
                                completed.push(Completed {
                                    status: self.response.status,
                                    latency_ns,
                                    what: p.what(),
                                });
                            }
                        }
                    }
                    if self.pending.len() == PIPELINE_LIMIT {
                        return Err(Error::Limit);
                    }
                    self.pending.push_back(Request { what, at });
                }
                Token::Response if !request => {
                    if self.pending.is_empty() {
                        self.skipped[3] += 1;
                        self.response.desync();
                    }
                }
                Token::End(status, end) if !request && status >= 200 => {
                    match self
                        .pending
                        .pop_front()
                        .and_then(|p| Some((end.checked_sub(p.at)?, p)))
                    {
                        Some((latency_ns, p)) => completed.push(Completed {
                            status,
                            latency_ns,
                            what: p.what(),
                        }),
                        None => self.skipped[3] += 1,
                    }
                }
                // Like Pixie, a message is timed at its last byte: latency
                // runs from the end of the request to the end of the response.
                Token::End(_, end) if request => {
                    if let Some(p) = self.pending.back_mut() {
                        p.at = end;
                    }
                }
                Token::End(..) => {}
                _ => {
                    self.skipped[4] += 1;
                    self.stream(request).desync();
                }
            }
        }
        if length > 0 {
            self.stream(request).last_at = at;
        }
        Ok(completed)
    }

    /// Body bytes still to come whose place in the stream is already known.
    pub fn known_body(&self, request: bool) -> Option<u64> {
        let stream = if request {
            &self.request
        } else {
            &self.response
        };
        match stream.body {
            Body::Fixed(n) | Body::Chunk(n) => Some(n),
            _ => None,
        }
    }

    pub fn close(&mut self, at: u64) -> Vec<Completed> {
        let end = match self.response.body {
            Body::Close if self.response.open => at,
            Body::Resync if self.response.open => self.response.last_at,
            _ => return Vec::new(),
        };
        self.response.open = false;
        let Some(p) = self.pending.pop_front() else {
            return Vec::new();
        };
        end.checked_sub(p.at)
            .map(|latency_ns| Completed {
                status: self.response.status,
                latency_ns,
                what: None,
            })
            .into_iter()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing(done: Vec<Completed>) -> Vec<(u16, u64)> {
        done.iter().map(|c| (c.status, c.latency_ns)).collect()
    }
    const GET: &[u8] = b"GET /private?token=secret HTTP/1.1\r\nHost: hidden\r\n\r\n";

    #[test]
    fn split_headers_keepalive_and_status_wait_for_complete_response() {
        let mut c = Connection::default();
        assert!(c.push(true, &GET[..2], 10).unwrap().is_empty());
        c.push(true, &GET[2..], 20).unwrap();
        assert!(c
            .push(
                false,
                b"HTTP/1.1 503 Busy\r\nContent-Length: 4\r\n\r\nab",
                30
            )
            .unwrap()
            .is_empty());
        // From the request's last byte (20) to the response's (40).
        assert_eq!(timing(c.push(false, b"cd", 40).unwrap()), vec![(503, 20)]);
        c.push(true, GET, 1000).unwrap();
        assert_eq!(
            c.push(false, b"HTTP/1.1 204 No Content\r\n\r\n", 1010)
                .unwrap()[0]
                .latency_ns,
            10
        );
    }

    #[test]
    fn pipelined_head_and_get_use_each_requests_method() {
        let mut c = Connection::default();
        c.push(true, b"HEAD / HTTP/1.1\r\n\r\nGET / HTTP/1.1\r\n\r\n", 10)
            .unwrap();
        let r = c.push(false, b"HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok", 20).unwrap();
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn chunked_request_and_response_and_informational_status() {
        let mut c = Connection::default();
        c.push(
            true,
            b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n",
            10,
        )
        .unwrap();
        assert!(c.push(false, b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2;ext=x\r\nok\r\n0\r\nX: y\r\n", 20).unwrap().is_empty());
        assert_eq!(timing(c.push(false, b"\r\n", 30).unwrap()), vec![(200, 20)]);
    }

    #[test]
    fn close_delimited_response_completes_at_eof() {
        let mut c = Connection::default();
        c.push(true, GET, 10).unwrap();
        assert!(c
            .push(false, b"HTTP/1.0 200 OK\r\n\r\nbody", 20)
            .unwrap()
            .is_empty());
        assert_eq!(c.close(30)[0].latency_ns, 20);
    }

    #[test]
    fn malformed_ambiguous_and_unmatched_messages_are_dropped_but_upgrades_end_the_stream() {
        for data in [
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 3\r\n\r\n".as_slice(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n",
        ] {
            let mut c = Connection::default();
            c.push(true, GET, 10).unwrap();
            assert!(c.push(false, data, 20).unwrap().is_empty());
            assert_eq!(c.skipped.iter().sum::<u64>(), 1);
            // The connection carries on with the next exchange.
            c.push(true, GET, 30).unwrap();
            let r = c
                .push(false, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", 35)
                .unwrap();
            assert_eq!(timing(r), vec![(200, 5)]);
        }
        let mut c = Connection::default();
        c.push(true, GET, 10).unwrap();
        assert_eq!(
            c.push(false, b"HTTP/1.1 101 Switching\r\n\r\n", 20),
            Err(Error::Unsupported)
        );
        let mut c = Connection::default();
        assert!(c
            .push(false, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", 10)
            .unwrap()
            .is_empty());
        assert_eq!(c.skipped.iter().sum::<u64>(), 1);
        let mut c = Connection::default();
        assert_eq!(
            c.push(true, &vec![b'A'; HEADER_LIMIT + 1], 10),
            Err(Error::Limit)
        );
    }

    #[test]
    fn a_gap_in_chunk_framing_resyncs_at_the_next_message() {
        let mut c = Connection::default();
        c.push(true, GET, 10).unwrap();
        // The chunk size line is cut by the capture limit.
        assert!(c
            .push_capture(
                false,
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1000\r\nab",
                9000,
                20
            )
            .unwrap()
            .is_empty());
        assert!(c.push(false, b"more body bytes", 25).unwrap().is_empty());
        // The next request ends the response at its last observed bytes.
        let r = c.push(true, GET, 40).unwrap();
        assert_eq!(timing(r), vec![(200, 15)]);
        let r = c
            .push(false, b"HTTP/1.1 404 Nope\r\nContent-Length: 0\r\n\r\n", 50)
            .unwrap();
        assert_eq!(timing(r), vec![(404, 10)]);
        assert_eq!(c.skipped.iter().sum::<u64>(), 0);
    }

    #[test]
    fn a_lost_gap_drops_in_flight_requests_and_resumes() {
        let mut c = Connection::default();
        c.push(true, GET, 10).unwrap();
        c.desync();
        assert!(c
            .push(false, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", 20)
            .unwrap()
            .is_empty());
        c.push(true, GET, 30).unwrap();
        let r = c
            .push(false, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", 32)
            .unwrap();
        assert_eq!(r[0].latency_ns, 2);
        assert_eq!(c.skipped.iter().sum::<u64>(), 2);
    }

    #[test]
    fn framing_survives_every_byte_boundary() {
        let response =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n";
        for split in 0..response.len() {
            let mut c = Connection::default();
            for b in GET {
                c.push(true, &[*b], 10).unwrap();
            }
            let mut done = c.push(false, &response[..split], 20).unwrap();
            done.extend(c.push(false, &response[split..], 30).unwrap());
            assert_eq!(done.len(), 1, "split {split}");
            assert_eq!(done[0].status, 200);
        }
    }

    #[test]
    fn uncaptured_bytes_can_only_skip_a_known_body_not_headers_or_chunk_framing() {
        let mut c = Connection::default();
        c.push(true, GET, 10).unwrap();
        let result = c
            .push_capture(
                false,
                b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\n\r\nabc",
                99997,
                20,
            )
            .unwrap();
        assert_eq!(timing(result), vec![(200, 10)]);
        let mut c = Connection::default();
        c.push(true, GET, 10).unwrap();
        assert!(c
            .push_capture(false, b"HTTP/1.1 200 OK\r\nContent-Len", 100, 20)
            .unwrap()
            .is_empty());
        let mut c = Connection::default();
        c.push(true, GET, 10).unwrap();
        assert!(c
            .push_capture(
                false,
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\na",
                3,
                20
            )
            .unwrap()
            .is_empty());
        assert_eq!(
            c.push(false, b"\r\n0\r\n\r\n", 30).unwrap()[0].latency_ns,
            20
        );
    }

    #[test]
    fn host_names_are_plain_lower_case_hostnames() {
        for (value, want) in [
            (&b" Shop.Example.co.id:8443 "[..], "shop.example.co.id"),
            (b"app.example.com.", "app.example.com"),
            (b"10.0.0.1:80", ""),
            (b"[::1]:443", ""),
            (b"localhost", ""),
            (b"bad host.example.com", ""),
            (b"a..b.com", ""),
            (b"\xff.example.com", ""),
        ] {
            assert_eq!(
                host_name(value),
                want,
                "{:?}",
                String::from_utf8_lossy(value)
            );
        }
    }

    #[test]
    fn a_request_carries_its_host() {
        let mut c = Connection::default();
        c.push(
            true,
            b"GET /api HTTP/1.1\r\nHOST: Sit.Example.co.id\r\nContent-Length: 0\r\n\r\n",
            1,
        )
        .unwrap();
        let done = c
            .push(false, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", 3)
            .unwrap();
        assert_eq!(done[0].what.clone().unwrap().host, "sit.example.co.id");
    }

    #[test]
    fn a_completed_request_keeps_its_method_and_path_without_the_query() {
        let mut c = Connection::default();
        c.push(
            true,
            b"POST /a/b?token=secret HTTP/1.1\r\nContent-Length: 0\r\n\r\n",
            1,
        )
        .unwrap();
        let done = c
            .push(
                false,
                b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n",
                3,
            )
            .unwrap();
        let what = done[0].what.clone().unwrap();
        assert_eq!((what.op.as_str(), what.target.as_str()), ("POST", "/a/b"));
        assert_eq!(path_of(&format!("/{}", "é".repeat(400))).len() <= 256, true);
    }

    #[test]
    fn a_request_carries_its_traceparent() {
        let mut c = Connection::default();
        c.push(true, b"GET /orders HTTP/1.1\r\nTraceparent: 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01\r\n\r\n", 1)
            .unwrap();
        let done = c
            .push(false, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", 3)
            .unwrap();
        let trace = done[0].what.clone().unwrap().trace.unwrap();
        assert_eq!(trace.trace_id[15], 0x36);
    }

    #[test]
    fn a_traceparent_is_read_only_when_it_is_one() {
        let t =
            traceparent_of(b" 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01\r").unwrap();
        assert_eq!(t.trace_id[0], 0x4b);
        assert_eq!(t.parent_id[7], 0xb7);
        // A later version is read by its first four fields.
        assert!(
            traceparent_of(b"01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra")
                .is_some()
        );
        for bad in [
            &b"00-00000000000000000000000000000000-00f067aa0ba902b7-01"[..],
            b"00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
            b"ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            b"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra",
            b"00-4bf92f3577b34da6a3ce929d0e0e473-00f067aa0ba902b7-01",
            b"00-zzf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            b"",
        ] {
            assert!(
                traceparent_of(bad).is_none(),
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn a_request_carries_its_query_with_secrets_redacted_and_its_user_agent() {
        let mut c = Connection::default();
        c.push(
            true,
            b"GET /surabaya/berita?page=378&token=abc&keyword=mobil&email=a%40b.co HTTP/1.1\r\nUser-Agent: Mozilla/5.0 (compatible; MJ12bot/v1.4.8)\r\n\r\n",
            1,
        )
        .unwrap();
        let done = c
            .push(false, b"HTTP/1.1 503 Busy\r\nContent-Length: 0\r\n\r\n", 3)
            .unwrap();
        let what = done[0].what.clone().unwrap();
        assert_eq!(what.target, "/surabaya/berita");
        assert_eq!(
            what.query,
            "page=378&token=<redacted>&keyword=mobil&email=<redacted>"
        );
        assert_eq!(what.user_agent, "Mozilla/5.0 (compatible; MJ12bot/v1.4.8)");
    }

    #[test]
    fn query_values_that_look_secret_are_redacted_whatever_their_key() {
        assert_eq!(query_of("/a"), "");
        assert_eq!(query_of("/a?x=1#frag"), "x=1");
        assert_eq!(
            query_of("/a?flag&api_key=1&apikey=2&code=3&sig=4"),
            "flag&api_key=<redacted>&apikey=<redacted>&code=<redacted>&sig=<redacted>"
        );
        assert_eq!(query_of("/a?t=eyJhbGciOi.x.y"), "t=<redacted>");
        assert_eq!(
            query_of(&format!("/a?id={}", "a1".repeat(20))),
            "id=<redacted>"
        );
        assert_eq!(query_of("/a?q=acme%20shop&n=5"), "q=acme%20shop&n=5");
        let long = format!(
            "/a?{}",
            (0..200)
                .map(|i| format!("p{i}=v"))
                .collect::<Vec<_>>()
                .join("&")
        );
        let q = query_of(&long);
        assert!(q.len() <= QUERY_LIMIT && q.ends_with("=v"));
        assert_eq!(user_agent_of(b"  curl/8.0 \r"), "curl/8.0");
        assert_eq!(user_agent_of("caf\u{e9}".as_bytes()), "");
        assert_eq!(user_agent_of(&[b'a'; 400]).len(), USER_AGENT_LIMIT);
    }
}
