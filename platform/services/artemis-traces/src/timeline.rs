//! Per-block span columns in the order of time, written as `<block>.tcl`.
//!
//! `columns` keeps a frame's columns together, and a block's frames are in
//! the order of trace IDs: an hour asked of a block of six touched each of
//! its rows, and the 74 MB file was read whole for it. 1 GB of cache held 14
//! of them, so a day read every file again, 3-8 s an hour (2026-12-23).
//!
//! Here a block's spans are sorted by start and cut into groups of a few
//! minutes; each column of a group is compressed by itself. A query reads
//! the groups of its window and of those the columns it asks for, one after
//! the other while rows are left. The file is a cache: missing, damaged or
//! written by another version, `columns` or the frames are read as before.

use std::{
    cell::{OnceCell, RefCell},
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU8, AtomicU64, Ordering::Relaxed},
    },
};

use artemis_vault::File;
use opentelemetry_proto::tonic::{
    common::v1::{AnyValue, KeyValue, any_value},
    trace::v1::{Span, Status},
};
use prost::Message;

use crate::{
    columns::{HELD, Scan, Test, shared_context},
    engine::{Filter, Scope, TagValue, entry_value, kind_name, status_name},
    model::{Entry, SharedContext, TraceId},
    sealed::Sealed,
};

const EXTENSION: &str = "tcl";
/// Ends the file, so its version is told by reading a few bytes.
const MAGIC: &[u8; 8] = b"spantime";
/// Footer length, its decoded length and its checksum before `MAGIC`.
const TRAILER: u64 = 20;
/// Rows of a group: a few minutes of a merged block.
#[cfg(not(test))]
fn group_rows() -> usize {
    32_768
}
#[cfg(test)]
static ROWS_IN_TESTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(48);
#[cfg(test)]
fn group_rows() -> usize {
    ROWS_IN_TESTS.load(Relaxed)
}

// The columns every span has, before those of `Footer::keys`.
const TRACE: usize = 0;
const FRAME: usize = 1;
const CONTEXT: usize = 2;
const SPAN: usize = 3;
const PARENT: usize = 4;
const NAME: usize = 5;
const KIND: usize = 6;
const STATUS: usize = 7;
const MESSAGE: usize = 8;
const START: usize = 9;
const DURATION: usize = 10;
const FIXED: usize = 11;

/// Compressed bytes of the file.
#[derive(Clone, Copy, PartialEq, Message)]
struct Piece {
    #[prost(uint64, tag = "1")]
    from: u64,
    #[prost(uint32, tag = "2")]
    length: u32,
    #[prost(uint32, tag = "3")]
    decoded: u32,
}

/// One column of a group: each value less `base` in `width` bytes, all first
/// bytes together, then all second ones. Width 0 is `base` in every row.
#[derive(Clone, Copy, PartialEq, Message)]
struct Column {
    #[prost(uint64, tag = "1")]
    base: u64,
    #[prost(uint32, tag = "2")]
    width: u32,
    #[prost(message, required, tag = "3")]
    piece: Piece,
}

#[derive(Clone, PartialEq, Message)]
struct Group {
    #[prost(uint32, tag = "1")]
    rows: u32,
    /// The first and the last start, and the last end. No two groups have
    /// a start in common.
    #[prost(uint64, tag = "2")]
    first: u64,
    #[prost(uint64, tag = "3")]
    last: u64,
    #[prost(uint64, tag = "4")]
    until: u64,
    #[prost(message, repeated, tag = "5")]
    columns: Vec<Column>,
}

#[derive(Clone, PartialEq, Message)]
struct Footer {
    /// The span attributes held, a column each after the first `FIXED`.
    #[prost(string, repeated, tag = "1")]
    keys: Vec<String>,
    /// Encoded `Context`s, which rows name by position.
    #[prost(bytes = "bytes", repeated, tag = "2")]
    contexts: Vec<prost::bytes::Bytes>,
    #[prost(message, repeated, tag = "3")]
    groups: Vec<Group>,
    /// How many frames the block has, and those with a span the columns
    /// cannot say: none of their spans is here.
    #[prost(uint32, tag = "4")]
    frames: u32,
    #[prost(uint32, repeated, tag = "5")]
    whole: Vec<u32>,
    #[prost(message, required, tag = "6")]
    dictionary: Piece,
    /// Trace IDs, 16 bytes each, which rows name by position.
    #[prost(message, required, tag = "7")]
    traces: Piece,
    /// Per trace, the first and the last group with a span of it.
    #[prost(uint32, tag = "8")]
    trace_count: u32,
    #[prost(message, required, tag = "9")]
    reach_from: Column,
    #[prost(message, required, tag = "10")]
    reach_to: Column,
}

/// An attribute value: a string of the dictionary's (1), an integer (2), a
/// double's bits (3) or a boolean (4).
#[derive(Clone, Copy, PartialEq, Message)]
struct Value {
    #[prost(uint32, tag = "1")]
    kind: u32,
    #[prost(uint32, tag = "2")]
    text: u32,
    #[prost(sint64, tag = "3")]
    number: i64,
    #[prost(fixed64, tag = "4")]
    bits: u64,
}

/// What the block's rows name by position: strings, the first one empty, and
/// values, by position plus one (0 without the attribute).
#[derive(Clone, PartialEq, Message)]
struct Dictionary {
    #[prost(string, repeated, tag = "1")]
    strings: Vec<String>,
    #[prost(message, repeated, tag = "2")]
    values: Vec<Value>,
}

impl Dictionary {
    fn text(&self, at: u64) -> &str {
        self.strings.get(at as usize).map_or("", String::as_str)
    }

    fn value(&self, at: u64) -> Option<&Value> {
        self.values.get((at as usize).checked_sub(1)?)
    }

    fn tag(&self, at: u64) -> Option<TagValue<'_>> {
        let value = self.value(at)?;
        Some(match value.kind {
            1 => TagValue::String(self.text(value.text.into()).into()),
            2 => TagValue::Int(value.number),
            3 => TagValue::Float(f64::from_bits(value.bits)),
            _ => TagValue::Bool(value.number != 0),
        })
    }

    fn any_value(&self, at: u64) -> Option<any_value::Value> {
        let value = self.value(at)?;
        Some(match value.kind {
            1 => any_value::Value::StringValue(self.text(value.text.into()).to_owned()),
            2 => any_value::Value::IntValue(value.number),
            3 => any_value::Value::DoubleValue(f64::from_bits(value.bits)),
            _ => any_value::Value::BoolValue(value.number != 0),
        })
    }
}

#[derive(Clone, Copy)]
struct Row {
    span: u64,
    parent: u64,
    start: u64,
    duration: u64,
    trace: u32,
    frame: u32,
    context: u32,
    name: u32,
    kind: i32,
    status: u32,
    message: u32,
}

impl Row {
    fn get(&self, column: usize) -> u64 {
        match column {
            TRACE => self.trace.into(),
            FRAME => self.frame.into(),
            CONTEXT => self.context.into(),
            SPAN => self.span,
            PARENT => self.parent,
            NAME => self.name.into(),
            KIND => u64::from(self.kind as u32),
            STATUS => self.status.into(),
            MESSAGE => self.message.into(),
            START => self.start,
            _ => self.duration,
        }
    }
}

/// Writes a block's columns once its spans have passed, frame by frame. Best
/// effort: a failure is logged and leaves the block without the file.
#[derive(Default)]
pub(crate) struct Writer {
    rows: Vec<Row>,
    /// Per attribute of `HELD`, the rows that have it with their value.
    attributes: Vec<Vec<(u32, u32)>>,
    strings: HashMap<String, u32>,
    values: BTreeMap<(u32, u32, i64, u64), u32>,
    dictionary: Dictionary,
    contexts: HashMap<Vec<u8>, u32>,
    encoded: Vec<prost::bytes::Bytes>,
    /// The contexts met in this frame, by address: held here, so an address
    /// is not another's.
    met: HashMap<usize, (Arc<SharedContext>, u32)>,
    /// The trace of the last span and its position: they come together.
    last: Option<(TraceId, u32)>,
    traces: Vec<u8>,
    trace_ids: HashMap<TraceId, u32>,
    frame: u32,
    /// Where the frame's rows begin, and whether a span of it has something
    /// the columns cannot say.
    begin: usize,
    broken: bool,
    whole: Vec<u32>,
}

impl Writer {
    fn text(&mut self, text: &str) -> u32 {
        if self.dictionary.strings.is_empty() {
            self.dictionary.strings.push(String::new());
        }
        if text.is_empty() {
            return 0;
        }
        if let Some(id) = self.strings.get(text) {
            return *id;
        }
        let id = self.dictionary.strings.len() as u32;
        self.strings.insert(text.to_owned(), id);
        self.dictionary.strings.push(text.to_owned());
        id
    }

    fn context(&mut self, context: &Arc<SharedContext>) -> u32 {
        let address = Arc::as_ptr(context) as usize;
        if let Some((_, id)) = self.met.get(&address) {
            return *id;
        }
        let id = match self.contexts.get(&context.encoded) {
            Some(id) => *id,
            None => {
                let id = self.contexts.len() as u32;
                self.contexts.insert(context.encoded.clone(), id);
                self.encoded.push(context.value.encode_to_vec().into());
                id
            }
        };
        self.met.insert(address, (Arc::clone(context), id));
        id
    }

    fn trace(&mut self, id: TraceId) -> u32 {
        if let Some((last, at)) = self.last
            && last == id
        {
            return at;
        }
        let next = self.trace_ids.len() as u32;
        let at = *self.trace_ids.entry(id).or_insert(next);
        if at == next {
            self.traces.extend(id);
        }
        self.last = Some((id, at));
        at
    }

    pub(crate) fn add(&mut self, entry: &Entry) {
        if self.broken {
            return;
        }
        let span = &entry.span;
        let code = span.status.as_ref().map_or(Some(0), |status| {
            u32::try_from(status.code).ok()?.checked_add(1)
        });
        let parent = match span.parent_span_id.as_slice() {
            [] => Some([0; 8]),
            id => <[u8; 8]>::try_from(id).ok().filter(|id| *id != [0; 8]),
        };
        let duration = span
            .end_time_unix_nano
            .checked_sub(span.start_time_unix_nano);
        let (Some(status), Some(parent), Some(duration)) = (code, parent, duration) else {
            self.broken = true;
            return;
        };
        let row = Row {
            span: u64::from_be_bytes(entry.span_id),
            parent: u64::from_be_bytes(parent),
            start: span.start_time_unix_nano,
            duration,
            trace: self.trace(entry.trace_id),
            frame: self.frame,
            context: self.context(&entry.context),
            name: self.text(&span.name),
            kind: span.kind,
            status,
            message: self.text(span.status.as_ref().map_or("", |status| &status.message)),
        };
        let at = self.rows.len() as u32;
        self.rows.push(row);
        self.attributes.resize(HELD.len(), Vec::new());
        for (index, key) in HELD.iter().enumerate() {
            let value = match entry_value(entry, Scope::Span, key) {
                Some(TagValue::String(text)) => (1, self.text(&text), 0, 0),
                Some(TagValue::Int(value)) => (2, 0, value, 0),
                Some(TagValue::Float(value)) => (3, 0, 0, value.to_bits()),
                Some(TagValue::Bool(value)) => (4, 0, i64::from(value), 0),
                _ => continue,
            };
            let next = self.values.len() as u32 + 1;
            let id = *self.values.entry(value).or_insert(next);
            if id == next {
                let (kind, text, number, bits) = value;
                self.dictionary.values.push(Value {
                    kind,
                    text,
                    number,
                    bits,
                });
            }
            self.attributes[index].push((at, id));
        }
    }

    /// Ends a frame: called once for each frame of the block, in order.
    pub(crate) fn flush(&mut self) {
        self.met.clear();
        if std::mem::take(&mut self.broken) {
            self.whole.push(self.frame);
            self.rows.truncate(self.begin);
            for rows in &mut self.attributes {
                let kept = rows.partition_point(|(row, _)| (*row as usize) < self.begin);
                rows.truncate(kept);
            }
        }
        self.begin = self.rows.len();
        self.frame += 1;
    }

    /// Puts the file in place; call it once the block itself is.
    pub(crate) fn finish(self, block: &Path) {
        let target = path_of(block);
        // The block crate removes `*.writing` files a crash left behind.
        let temporary = PathBuf::from(format!("{}.writing", target.display()));
        let result = self
            .encode()
            .and_then(|bytes| artemis_vault::write(&temporary, &bytes))
            .and_then(|()| std::fs::rename(&temporary, &target));
        if let Err(error) = result {
            let _ = std::fs::remove_file(&temporary);
            tracing::warn!(%error, block = %block.display(), "trace timeline not written");
        }
    }

    fn encode(mut self) -> std::io::Result<Vec<u8>> {
        let rows = &self.rows;
        let mut order: Vec<u32> = (0..rows.len() as u32).collect();
        order.sort_unstable_by_key(|row| (rows[*row as usize].start, *row));
        // Cut where the start changes, so a start tells a span's group.
        let start = |at: usize| rows[order[at] as usize].start;
        let mut cuts = vec![0];
        while let Some(from) = cuts.last().copied()
            && from < order.len()
        {
            let mut to = (from + group_rows()).min(order.len());
            while to < order.len() && start(to) == start(to - 1) {
                to += 1;
            }
            cuts.push(to);
        }
        let spans: Vec<(usize, usize)> = cuts.windows(2).map(|cut| (cut[0], cut[1])).collect();
        let mut groups: Vec<Group> = spans
            .iter()
            .map(|(from, to)| Group {
                rows: (to - from) as u32,
                first: start(*from),
                last: start(to - 1),
                until: order[*from..*to]
                    .iter()
                    .map(|row| rows[*row as usize].start + rows[*row as usize].duration)
                    .max()
                    .unwrap_or_default(),
                columns: Vec::with_capacity(FIXED + HELD.len()),
            })
            .collect();
        let mut out = Packer::new()?;
        // A column at a time: its groups lie together, as a long range
        // reads them.
        for column in 0..FIXED {
            for ((from, to), group) in spans.iter().zip(&mut groups) {
                let values = order[*from..*to]
                    .iter()
                    .map(|row| rows[*row as usize].get(column));
                group.columns.push(out.column(values.collect())?);
            }
        }
        let mut place = vec![0u32; order.len()];
        for (at, row) in order.iter().enumerate() {
            place[*row as usize] = at as u32;
        }
        self.attributes.resize(HELD.len(), Vec::new());
        for held in &self.attributes {
            let mut values = vec![0u64; if held.is_empty() { 0 } else { order.len() }];
            for (row, value) in held {
                values[place[*row as usize] as usize] = (*value).into();
            }
            for ((from, to), group) in spans.iter().zip(&mut groups) {
                let column = if held.is_empty() {
                    Column::default()
                } else {
                    out.column(values[*from..*to].to_vec())?
                };
                group.columns.push(column);
            }
        }
        let traces = self.traces.len() / 16;
        let mut reach = vec![(u64::MAX, 0u64); traces];
        for (group, (from, to)) in spans.iter().enumerate() {
            for row in &order[*from..*to] {
                let reach = &mut reach[rows[*row as usize].trace as usize];
                reach.0 = reach.0.min(group as u64);
                reach.1 = group as u64;
            }
        }
        // A trace of whole frames only has no group.
        for reach in &mut reach {
            if reach.0 > reach.1 {
                *reach = (0, 0);
            }
        }
        let footer = Footer {
            keys: HELD.iter().map(|key| (*key).to_owned()).collect(),
            contexts: self.encoded,
            groups,
            frames: self.frame,
            whole: self.whole,
            dictionary: out.piece(&self.dictionary.encode_to_vec())?,
            traces: out.piece(&self.traces)?,
            trace_count: traces as u32,
            reach_from: out.column(reach.iter().map(|reach| reach.0).collect())?,
            reach_to: out.column(reach.iter().map(|reach| reach.1).collect())?,
        }
        .encode_to_vec();
        let piece = out.piece(&footer)?;
        let mut bytes = out.bytes;
        let checksum = crc32fast::hash(&bytes[piece.from as usize..]);
        for word in [piece.length, piece.decoded, checksum] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        bytes.extend_from_slice(MAGIC);
        Ok(bytes)
    }
}

/// The file as its pieces are added.
struct Packer {
    bytes: Vec<u8>,
    compressor: zstd::bulk::Compressor<'static>,
}

impl Packer {
    fn new() -> std::io::Result<Self> {
        let mut compressor = zstd::bulk::Compressor::new(3)?;
        // Damage is noticed where it is read.
        compressor.include_checksum(true)?;
        Ok(Self {
            bytes: Vec::new(),
            compressor,
        })
    }

    fn piece(&mut self, decoded: &[u8]) -> std::io::Result<Piece> {
        let compressed = self.compressor.compress(decoded)?;
        let size = |length: usize| u32::try_from(length).map_err(std::io::Error::other);
        let piece = Piece {
            from: self.bytes.len() as u64,
            length: size(compressed.len())?,
            decoded: size(decoded.len())?,
        };
        self.bytes.extend_from_slice(&compressed);
        Ok(piece)
    }

    fn column(&mut self, values: Vec<u64>) -> std::io::Result<Column> {
        let base = values.iter().copied().min().unwrap_or_default();
        let most = values.iter().copied().max().unwrap_or_default() - base;
        let width = (64 - most.leading_zeros()).div_ceil(8);
        let mut bytes = Vec::with_capacity(values.len() * width as usize);
        for byte in 0..width {
            bytes.extend(
                values
                    .iter()
                    .map(|value| ((value - base) >> (8 * byte)) as u8),
            );
        }
        Ok(Column {
            base,
            width,
            piece: if width == 0 {
                Piece::default()
            } else {
                self.piece(&bytes)?
            },
        })
    }
}

fn unpack(file: &File, piece: &Piece) -> Option<Vec<u8>> {
    thread_local! {
        // Made anew for each of a query's thousands of pieces, these took
        // longer than what they were made for.
        static HELPER: RefCell<Option<(zstd::bulk::Decompressor<'static>, Vec<u8>)>> =
            const { RefCell::new(None) };
    }
    HELPER.with_borrow_mut(|helper| {
        if helper.is_none() {
            *helper = Some((zstd::bulk::Decompressor::new().ok()?, Vec::new()));
        }
        let (decompressor, bytes) = helper.as_mut()?;
        bytes.resize(piece.length as usize, 0);
        file.read_exact_at(bytes, piece.from).ok()?;
        let decoded = decompressor.decompress(bytes, piece.decoded as usize);
        if bytes.capacity() > 4 << 20 {
            *bytes = Vec::new();
        }
        decoded
            .ok()
            .filter(|decoded| decoded.len() == piece.decoded as usize)
    })
}

/// A column of a group as it is stored: a value is put together when it is
/// asked for, and most are not.
struct Cells {
    base: u64,
    rows: usize,
    bytes: Vec<u8>,
}

impl Cells {
    fn read(file: &File, column: &Column, rows: usize) -> Option<Self> {
        let width = column.width as usize;
        let bytes = if width == 0 {
            Vec::new()
        } else {
            unpack(file, &column.piece)?
        };
        (width <= 8 && bytes.len() == rows * width).then_some(Self {
            base: column.base,
            rows,
            bytes,
        })
    }

    #[inline]
    fn at(&self, row: usize) -> u64 {
        let mut value = 0;
        let (mut at, mut shift) = (row, 0);
        while at < self.bytes.len() {
            value |= u64::from(self.bytes[at]) << shift;
            at += self.rows;
            shift += 8;
        }
        self.base.wrapping_add(value)
    }
}

fn unpack_column(file: &File, column: &Column, rows: usize) -> Option<Vec<u64>> {
    let mut values = vec![column.base; rows];
    if column.width == 0 {
        return Some(values);
    }
    let bytes = unpack(file, &column.piece)?;
    if column.width > 8 || bytes.len() != rows * column.width as usize {
        return None;
    }
    for (byte, plane) in bytes.chunks_exact(rows).enumerate() {
        for (value, part) in values.iter_mut().zip(plane) {
            *value = value.wrapping_add(u64::from(*part) << (8 * byte));
        }
    }
    Some(values)
}

pub(crate) fn path_of(block: &Path) -> PathBuf {
    block.with_extension(EXTENSION)
}

pub(crate) fn is_timeline(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == EXTENSION)
}

/// Whether `block` has a file this version reads, told from its last bytes.
pub(crate) fn present(block: &Path) -> bool {
    let Ok(file) = File::open(&path_of(block)) else {
        return false;
    };
    let mut magic = [0; 8];
    file.len() >= TRAILER
        && file.read_exact_at(&mut magic, file.len() - 8).is_ok()
        && &magic == MAGIC
}

/// What is kept of a block's file: all but its groups' columns.
struct Table {
    path: PathBuf,
    /// Where each attribute of `HELD` is among a group's columns, if it is.
    keys: Vec<Option<usize>>,
    contexts: Vec<Arc<SharedContext>>,
    dictionary: Dictionary,
    traces: Vec<u8>,
    reach: Vec<(u32, u32)>,
    groups: Vec<Group>,
    whole: Vec<u32>,
    size: usize,
}

impl Table {
    fn read(block: &Path, frames: usize) -> Option<Self> {
        let path = path_of(block);
        let file = File::open(&path).ok()?;
        let end = file.len().checked_sub(TRAILER)?;
        let mut trailer = [0; TRAILER as usize];
        file.read_exact_at(&mut trailer, end).ok()?;
        let word = |at: usize| u32::from_le_bytes(trailer[at..at + 4].try_into().expect("4 bytes"));
        if &trailer[12..] != MAGIC {
            return None;
        }
        let mut bytes = vec![0; word(0) as usize];
        let begin = end.checked_sub(bytes.len() as u64)?;
        file.read_exact_at(&mut bytes, begin).ok()?;
        if crc32fast::hash(&bytes) != word(8) {
            return None;
        }
        let footer = zstd::bulk::decompress(&bytes, word(4) as usize).ok()?;
        let footer = Footer::decode(footer.as_slice()).ok()?;
        let columns = FIXED + footer.keys.len();
        if footer.frames as usize != frames
            || footer
                .groups
                .iter()
                .any(|group| group.columns.len() != columns)
        {
            return None;
        }
        let dictionary = Dictionary::decode(unpack(&file, &footer.dictionary)?.as_slice()).ok()?;
        let traces = unpack(&file, &footer.traces)?;
        let count = footer.trace_count as usize;
        if traces.len() != count * 16 {
            return None;
        }
        let reach = unpack_column(&file, &footer.reach_from, count)?
            .into_iter()
            .zip(unpack_column(&file, &footer.reach_to, count)?)
            .map(|(from, to)| (from as u32, to as u32))
            .collect();
        let contexts = footer
            .contexts
            .iter()
            .map(|encoded| shared_context(encoded))
            .collect::<Option<Vec<_>>>()?;
        // The contexts are other tables' too.
        let size = traces.len()
            + count * 8
            + contexts.len() * 8
            + dictionary
                .strings
                .iter()
                .map(|text| text.len() + 24)
                .sum::<usize>()
            + dictionary.values.len() * size_of::<Value>()
            + footer.groups.len() * (columns * size_of::<Column>() + 64)
            + 256;
        Some(Self {
            path,
            keys: HELD
                .iter()
                .map(|key| Some(FIXED + footer.keys.iter().position(|name| name == key)?))
                .collect(),
            contexts,
            dictionary,
            traces,
            reach,
            groups: footer.groups,
            whole: footer.whole,
            size,
        })
    }

    fn trace_id(&self, trace: u64) -> TraceId {
        let at = trace as usize * 16;
        self.traces
            .get(at..at + 16)
            .and_then(|id| id.try_into().ok())
            .unwrap_or_default()
    }
}

/// Tables kept between queries, least recently opened out first. A block of
/// two million spans takes 5-10 MB.
const CACHE_BYTES: usize = 512 << 20;

#[derive(Default)]
struct Cache {
    /// None: the block has no usable file.
    entries: HashMap<u64, Option<Arc<Table>>>,
    order: VecDeque<u64>,
    bytes: usize,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);
/// Rows scanned, and groups that could not be read.
static SCANNED: AtomicU64 = AtomicU64::new(0);
static DAMAGED: AtomicU64 = AtomicU64::new(0);

fn cache() -> std::sync::MutexGuard<'static, Cache> {
    CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Kept bytes and tables; rows scanned, groups damaged.
pub(crate) fn usage() -> (usize, usize, u64, u64) {
    let cache = cache();
    (
        cache.bytes,
        cache.entries.len(),
        SCANNED.load(Relaxed),
        DAMAGED.load(Relaxed),
    )
}

/// Drops what is kept of a block, that it has no file included.
pub(crate) fn forget(block: u64) {
    let mut cache = cache();
    if let Some(table) = cache.entries.remove(&block) {
        cache.bytes -= table.map_or(0, |table| table.size);
        cache.order.retain(|kept| *kept != block);
    }
}

fn table(block: &Sealed) -> Option<Arc<Table>> {
    if let Some(table) = cache().entries.get(&block.id) {
        return table.clone();
    }
    let table = Table::read(block.path(), block.frame_count()).map(Arc::new);
    let mut cache = cache();
    if let Some(table) = cache.entries.get(&block.id) {
        return table.clone();
    }
    cache.bytes += table.as_ref().map_or(0, |table| table.size);
    cache.entries.insert(block.id, table.clone());
    cache.order.push_back(block.id);
    while cache.bytes > CACHE_BYTES && cache.order.len() > 1 {
        let Some(oldest) = cache.order.pop_front() else {
            break;
        };
        if let Some(Some(gone)) = cache.entries.remove(&oldest) {
            cache.bytes -= gone.size;
        }
    }
    table
}

/// Which of a dictionary's values a condition accepts, asked once each for
/// all of a block.
struct Memo(Vec<AtomicU8>);

impl Memo {
    fn new(count: usize) -> Self {
        Self((0..count).map(|_| AtomicU8::new(0)).collect())
    }

    fn get(&self, at: u64, ask: impl FnOnce() -> bool) -> bool {
        let Some(known) = self.0.get(at as usize) else {
            return ask();
        };
        match known.load(Relaxed) {
            0 => {
                let accepts = ask();
                known.store(1 + u8::from(accepts), Relaxed);
                accepts
            }
            known => known == 2,
        }
    }
}

/// A `Test` over one block's columns.
enum Ready<'f> {
    Any(Vec<Ready<'f>>),
    All(Vec<Ready<'f>>),
    /// A condition on a column of positions or small numbers.
    One(usize, &'f Filter, Memo),
    Duration(&'f Filter),
    /// The same answer for each span.
    Same(bool),
}

impl Ready<'_> {
    fn columns(&self, into: &mut Vec<usize>) {
        match self {
            Self::Any(tests) | Self::All(tests) => {
                tests.iter().for_each(|test| test.columns(into));
            }
            Self::One(column, ..) => into.push(*column),
            Self::Duration(_) => into.push(DURATION),
            Self::Same(_) => {}
        }
    }
}

struct Selector<'f> {
    /// Those a span's context decides come first.
    tests: Vec<Ready<'f>>,
    window: (u64, u64),
}

/// One group's columns, each read when it is first asked for.
struct Loaded<'p> {
    plan: &'p Plan<'p>,
    group: &'p Group,
    columns: Vec<OnceCell<Cells>>,
}

impl<'p> Loaded<'p> {
    fn column(&self, at: usize) -> Option<&Cells> {
        if let Some(column) = self.columns[at].get() {
            return Some(column);
        }
        let rows = self.group.rows as usize;
        let read = Cells::read(&self.plan.file, &self.group.columns[at], rows)?;
        Some(self.columns[at].get_or_init(|| read))
    }
}

/// A row's trace and frame by position, its own ID and its parent's.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Ids {
    trace: u32,
    frame: u32,
    span: u64,
    parent: u64,
}

/// A scan over one block.
pub(crate) struct Plan<'f> {
    table: Arc<Table>,
    file: File,
    /// One, or for a structural query those of its chains, then the span's.
    selectors: Vec<Selector<'f>>,
    /// Per chain, whether each of its selectors must be the direct parent.
    chains: Vec<Vec<bool>>,
    /// The attributes the entries given carry, with their columns.
    carried: Vec<(&'static str, usize)>,
}

impl<'f> Plan<'f> {
    /// None when the block has no usable file or it lacks an attribute asked
    /// for. `chains` as `Scan::new` was given them, before the last selector.
    pub(crate) fn new(block: &Sealed, scan: &'f Scan<'f>, chains: &[Vec<bool>]) -> Option<Self> {
        let table = table(block)?;
        if !scan.asked.iter().all(|key| table.keys[*key].is_some()) {
            return None;
        }
        let file = File::open(&table.path).ok()?;
        let selectors = scan
            .selectors
            .iter()
            .map(|selector| Selector {
                tests: selector
                    .context
                    .iter()
                    .chain(&selector.tests)
                    .map(|test| ready(&table, test))
                    .collect(),
                window: selector.window,
            })
            .collect();
        let carried = scan
            .carried
            .iter()
            .filter_map(|key| Some((HELD[*key], table.keys[*key]?)))
            .collect();
        Some(Self {
            table,
            file,
            selectors,
            chains: chains.to_vec(),
            carried,
        })
    }

    fn load(&self, group: usize) -> Loaded<'_> {
        let group = &self.table.groups[group];
        SCANNED.fetch_add(group.rows.into(), Relaxed);
        Loaded {
            plan: self,
            group,
            columns: std::iter::repeat_with(OnceCell::new)
                .take(group.columns.len())
                .collect(),
        }
    }

    /// The groups with a span of the window.
    pub(crate) fn groups(&self) -> Vec<usize> {
        let Some(Selector {
            window: (from, to), ..
        }) = self.selectors.last()
        else {
            return Vec::new();
        };
        (0..self.table.groups.len())
            .filter(|group| {
                let group = &self.table.groups[*group];
                group.first <= *to && group.until >= *from
            })
            .collect()
    }

    /// The frames none of whose spans are here.
    pub(crate) fn whole(&self) -> &[u32] {
        &self.table.whole
    }

    fn passes(&self, test: &Ready<'_>, columns: &[&Cells], ids: &[usize], row: usize) -> bool {
        let value = |column: usize| {
            let at = ids.iter().position(|id| *id == column).unwrap_or_default();
            columns[at].at(row)
        };
        match test {
            Ready::Any(tests) => tests
                .iter()
                .any(|test| self.passes(test, columns, ids, row)),
            Ready::All(tests) => tests
                .iter()
                .all(|test| self.passes(test, columns, ids, row)),
            Ready::One(column, filter, memo) => self.accepts(*column, filter, memo, value(*column)),
            Ready::Duration(filter) => filter.accepts(Some(TagValue::Duration(value(DURATION)))),
            Ready::Same(passes) => *passes,
        }
    }

    fn accepts(&self, column: usize, filter: &Filter, memo: &Memo, at: u64) -> bool {
        let table = &self.table;
        memo.get(at, || match column {
            CONTEXT => table.contexts.get(at as usize).is_some_and(|context| {
                filter.accepts(crate::engine::resource_value(context, &filter.key))
            }),
            NAME | MESSAGE => {
                filter.accepts(Some(TagValue::String(table.dictionary.text(at).into())))
            }
            KIND => filter.accepts(Some(TagValue::Kind(kind_name(at as u32 as i32)))),
            STATUS => filter.accepts(Some(TagValue::Status(status_name(
                at.checked_sub(1).map(|code| code as i32),
            )))),
            _ => filter.accepts(table.dictionary.tag(at)),
        })
    }

    /// The rows of a group that `selector` takes. A column is read only
    /// while rows are left to ask it of.
    fn select(&self, loaded: &Loaded<'_>, selector: &Selector<'_>) -> Option<Vec<u32>> {
        let group = loaded.group;
        let (from, to) = selector.window;
        if group.first > to || group.until < from {
            return Some(Vec::new());
        }
        let count = group.rows;
        // None until a test leaves some out: each row passes.
        let mut rows: Option<Vec<u32>> = None;
        let keep = |rows: &mut Option<Vec<u32>>, passes: &dyn Fn(usize) -> bool| match rows {
            Some(rows) => rows.retain(|row| passes(*row as usize)),
            None => *rows = Some((0..count).filter(|row| passes(*row as usize)).collect()),
        };
        if group.first < from || group.last > to {
            let (starts, durations) = (loaded.column(START)?, loaded.column(DURATION)?);
            keep(&mut rows, &|row| {
                let start = starts.at(row);
                start <= to && start.saturating_add(durations.at(row)) >= from
            });
        }
        for test in &selector.tests {
            if rows.as_ref().is_some_and(Vec::is_empty) {
                break;
            }
            if let Ready::One(column, filter, memo) = test {
                let values = loaded.column(*column)?;
                keep(&mut rows, &|row| {
                    self.accepts(*column, filter, memo, values.at(row))
                });
                continue;
            }
            let mut ids = Vec::new();
            test.columns(&mut ids);
            let columns = ids
                .iter()
                .map(|column| loaded.column(*column))
                .collect::<Option<Vec<_>>>()?;
            keep(&mut rows, &|row| self.passes(test, &columns, &ids, row));
        }
        Some(rows.unwrap_or_else(|| (0..count).collect()))
    }

    /// The spans in `rows`, whose IDs are `known` when they were read before:
    /// they are most of a group's bytes.
    fn entries(
        &self,
        loaded: &Loaded<'_>,
        rows: &[u32],
        known: Option<&[Ids]>,
    ) -> Option<Vec<Entry>> {
        if rows.is_empty() {
            return Some(Vec::new());
        }
        let table = &self.table;
        let read;
        let ids = match known {
            Some(known) => known,
            None => {
                let (traces, spans, parents) = (
                    loaded.column(TRACE)?,
                    loaded.column(SPAN)?,
                    loaded.column(PARENT)?,
                );
                let of = |row: &u32| {
                    let row = *row as usize;
                    Ids {
                        trace: traces.at(row) as u32,
                        frame: 0,
                        span: spans.at(row),
                        parent: parents.at(row),
                    }
                };
                read = rows.iter().map(of).collect::<Vec<_>>();
                &read
            }
        };
        let (contexts, names, kinds, starts, durations) = (
            loaded.column(CONTEXT)?,
            loaded.column(NAME)?,
            loaded.column(KIND)?,
            loaded.column(START)?,
            loaded.column(DURATION)?,
        );
        let (codes, messages) = (loaded.column(STATUS)?, loaded.column(MESSAGE)?);
        let carried = self
            .carried
            .iter()
            .map(|(key, column)| Some((*key, loaded.column(*column)?)))
            .collect::<Option<Vec<_>>>()?;
        rows.iter()
            .zip(ids)
            .map(|(row, ids)| {
                let row = *row as usize;
                let start = starts.at(row);
                Some(Entry {
                    context: Arc::clone(table.contexts.get(contexts.at(row) as usize)?),
                    trace_id: table.trace_id(ids.trace.into()),
                    span_id: ids.span.to_be_bytes(),
                    charge: 0,
                    span: Span {
                        parent_span_id: if ids.parent == 0 {
                            Vec::new()
                        } else {
                            ids.parent.to_be_bytes().to_vec()
                        },
                        name: table.dictionary.text(names.at(row)).to_owned(),
                        kind: kinds.at(row) as u32 as i32,
                        start_time_unix_nano: start,
                        end_time_unix_nano: start + durations.at(row),
                        attributes: carried
                            .iter()
                            .filter_map(|(key, column)| {
                                Some(KeyValue {
                                    key: (*key).to_owned(),
                                    value: Some(AnyValue {
                                        value: Some(table.dictionary.any_value(column.at(row))?),
                                    }),
                                    ..Default::default()
                                })
                            })
                            .collect(),
                        status: codes.at(row).checked_sub(1).map(|code| Status {
                            code: code as i32,
                            message: table.dictionary.text(messages.at(row)).to_owned(),
                        }),
                        ..Default::default()
                    },
                })
            })
            .collect()
    }

    /// The spans of a group that the query takes, without a chain; None when
    /// the group cannot be read (`starts` says which spans it was to give).
    pub(crate) fn spans(&self, group: usize) -> Option<Vec<Entry>> {
        let loaded = self.load(group);
        let rows = self.select(&loaded, self.selectors.last()?);
        let found = rows.and_then(|rows| self.entries(&loaded, &rows, None));
        if found.is_none() {
            DAMAGED.fetch_add(1, Relaxed);
        }
        found
    }

    /// The first and the last start of a group's spans, no other group's.
    pub(crate) fn starts(&self, group: usize) -> (u64, u64) {
        let group = &self.table.groups[group];
        (group.first, group.last)
    }

    /// The frames that may hold a span the query takes, for one that asks
    /// more than the columns hold; None when they cannot be read.
    pub(crate) fn frames(&self) -> Option<Vec<u32>> {
        let mut frames: HashSet<u32> = self.table.whole.iter().copied().collect();
        for group in self.groups() {
            let loaded = self.load(group);
            let rows = self.select(&loaded, self.selectors.last()?)?;
            if !rows.is_empty() {
                let of = loaded.column(FRAME)?;
                frames.extend(rows.iter().map(|row| of.at(*row as usize) as u32));
            }
        }
        let mut frames: Vec<u32> = frames.into_iter().collect();
        frames.sort_unstable();
        Some(frames)
    }

    /// The groups that hold a span of one of `traces`.
    fn reached(&self, traces: &[u64]) -> Vec<usize> {
        let mut reached = vec![false; self.table.groups.len()];
        for (trace, (from, to)) in self.table.reach.iter().enumerate() {
            if has(traces, trace as u64) {
                for group in reached
                    .iter_mut()
                    .take(*to as usize + 1)
                    .skip(*from as usize)
                {
                    *group = true;
                }
            }
        }
        (0..reached.len()).filter(|group| reached[*group]).collect()
    }

    /// The spans of the block that the query takes, their ancestors as its
    /// chains ask; None when the columns cannot be read. A span's ancestors
    /// are looked for in its frame, as when the frames are read.
    pub(crate) fn chained(&self) -> Option<Vec<Entry>> {
        let table = &self.table;
        let words = (table.traces.len() / 16).div_ceil(64);
        let last = self.selectors.len().checked_sub(1)?;
        // Traces with a span for every selector asked so far. Those of the
        // chains first: an endpoint is rarer than the calls of a service.
        let mut wanted: Option<Vec<u64>> = None;
        // Per selector and group, the rows it took of those traces, in order.
        let mut taken: Vec<HashMap<usize, Vec<u32>>> = Vec::with_capacity(last + 1);
        for selector in &self.selectors {
            let mut met = vec![0u64; words];
            let mut took = HashMap::new();
            let groups = match &wanted {
                Some(wanted) => self.reached(wanted),
                None => (0..table.groups.len()).collect(),
            };
            for group in groups {
                let loaded = self.load(group);
                let mut rows = self.select(&loaded, selector)?;
                if rows.is_empty() {
                    continue;
                }
                let traces = loaded.column(TRACE)?;
                rows.retain(|row| {
                    let trace = traces.at(*row as usize);
                    let kept = wanted.as_ref().is_none_or(|wanted| has(wanted, trace));
                    if kept && let Some(word) = met.get_mut(trace as usize / 64) {
                        *word |= 1 << (trace % 64);
                    }
                    kept
                });
                if !rows.is_empty() {
                    took.insert(group, rows);
                }
            }
            if took.is_empty() {
                return Some(Vec::new());
            }
            taken.push(took);
            wanted = Some(met);
        }
        let wanted = wanted?;
        let picked = taken.pop()?;
        // Every span of those traces, and which of the chains' selectors it
        // passes, a bit each.
        let mut spans: Vec<(Ids, u64)> = Vec::new();
        let mut found: Vec<(usize, Vec<(u32, Ids)>)> = Vec::new();
        for group in self.reached(&wanted) {
            let loaded = self.load(group);
            let traces = loaded.column(TRACE)?;
            let rows: Vec<usize> = (0..traces.rows)
                .filter(|row| has(&wanted, traces.at(*row)))
                .collect();
            if rows.is_empty() {
                continue;
            }
            let (frames, ids, parents) = (
                loaded.column(FRAME)?,
                loaded.column(SPAN)?,
                loaded.column(PARENT)?,
            );
            let of = |row: usize| Ids {
                trace: traces.at(row) as u32,
                frame: frames.at(row) as u32,
                span: ids.at(row),
                parent: parents.at(row),
            };
            let taken: Vec<Option<&Vec<u32>>> =
                taken.iter().take(63).map(|took| took.get(&group)).collect();
            spans.extend(rows.into_iter().map(|row| {
                let mut passes = 0;
                for (at, took) in taken.iter().enumerate() {
                    if took.is_some_and(|took| took.binary_search(&(row as u32)).is_ok()) {
                        passes |= 1 << at;
                    }
                }
                (of(row), passes)
            }));
            if let Some(rows) = picked.get(&group) {
                found.push((
                    group,
                    rows.iter().map(|row| (*row, of(*row as usize))).collect(),
                ));
            }
        }
        spans.sort_unstable();
        let mut given = Vec::new();
        for (group, rows) in found {
            let (rows, ids): (Vec<u32>, Vec<Ids>) = rows
                .into_iter()
                .filter(|(_, ids)| {
                    let mut from = 0;
                    self.chains.iter().all(|chain| {
                        let matched = ancestors(&spans, ids, ids.parent, chain, from);
                        from += chain.len();
                        matched
                    })
                })
                .unzip();
            given.extend(self.entries(&self.load(group), &rows, Some(&ids))?);
        }
        Some(given)
    }

    /// `chained`, counted when it cannot be read.
    pub(crate) fn traces(&self) -> Option<Vec<Entry>> {
        let found = self.chained();
        if found.is_none() {
            DAMAGED.fetch_add(1, Relaxed);
        }
        found
    }
}

fn has(bits: &[u64], at: u64) -> bool {
    bits.get(at as usize / 64)
        .is_some_and(|word| word & (1 << (at % 64)) != 0)
}

/// `engine::ancestors_match` over the columns: whether the ancestors of `of`
/// from `parent` on pass the selectors of `chain`, numbered from `from`.
/// `spans` is in order.
fn ancestors(spans: &[(Ids, u64)], of: &Ids, mut parent: u64, chain: &[bool], from: usize) -> bool {
    let Some((direct, rest)) = chain.split_first() else {
        return true;
    };
    for _ in 0..256 {
        if parent == 0 {
            return false;
        }
        let wanted = (of.trace, of.frame, parent);
        let at = spans.partition_point(|(ids, _)| (ids.trace, ids.frame, ids.span) < wanted);
        let Some((next, passes)) = spans
            .get(at)
            .filter(|(ids, _)| (ids.trace, ids.frame, ids.span) == wanted)
        else {
            return false;
        };
        if passes & (1 << from) != 0 && ancestors(spans, of, next.parent, rest, from + 1) {
            return true;
        }
        if *direct {
            return false;
        }
        parent = next.parent;
    }
    false
}

fn ready<'f>(table: &Table, test: &Test<'f>) -> Ready<'f> {
    let all = |tests: &[Test<'f>]| tests.iter().map(|test| ready(table, test)).collect();
    match test {
        Test::Any(tests) => Ready::Any(all(tests)),
        Test::All(tests) => Ready::All(all(tests)),
        Test::Resource(filter) => Ready::One(CONTEXT, filter, Memo::new(table.contexts.len())),
        Test::Intrinsic(filter) => match filter.key.as_str() {
            "duration" => Ready::Duration(filter),
            "status" => Ready::One(STATUS, filter, Memo::new(16)),
            "kind" => Ready::One(KIND, filter, Memo::new(16)),
            "statusMessage" => {
                Ready::One(MESSAGE, filter, Memo::new(table.dictionary.strings.len()))
            }
            "name" => Ready::One(NAME, filter, Memo::new(table.dictionary.strings.len())),
            _ => Ready::Same(filter.accepts(None)),
        },
        // `Plan::new` has seen that the file holds it.
        Test::Attribute(key, filter) => match table.keys[*key] {
            Some(column) => {
                Ready::One(column, filter, Memo::new(table.dictionary.values.len() + 1))
            }
            None => Ready::Same(filter.accepts(None)),
        },
    }
}

/// Gives `each` every span of `block` with the attributes `reads` names and
/// no others: false when the file cannot say all of it.
pub(crate) fn every(block: &Sealed, reads: &[&str], mut each: impl FnMut(&Entry)) -> bool {
    let scan = Scan::new(vec![(&[], (0, u64::MAX))], false, Some(reads));
    let Some(plan) = scan
        .complete
        .then(|| Plan::new(block, &scan, &[]))
        .flatten()
        .filter(|plan| plan.whole().is_empty())
    else {
        return false;
    };
    (0..plan.table.groups.len()).all(|group| {
        let Some(spans) = plan.spans(group) else {
            return false;
        };
        spans.iter().for_each(&mut each);
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Operator;
    use crate::model::Context;

    fn block(dir: &Path, entries: &[Entry], through: u64) -> Sealed {
        let mut traces: BTreeMap<TraceId, Vec<&Entry>> = BTreeMap::new();
        for entry in entries {
            traces.entry(entry.trace_id).or_default().push(entry);
        }
        let policy = crate::engine::IndexPolicy::default();
        let path = crate::sealed::write(dir, "t", &traces, through, &policy).unwrap();
        crate::sealed::open_one(&path, "t").unwrap()
    }

    fn all(block: &Sealed) -> Vec<(u32, Entry)> {
        (0..block.frame_count() as u32)
            .flat_map(|frame| {
                let entries = block.entries(frame).unwrap().into_iter();
                entries.map(move |entry| (frame, entry))
            })
            .collect()
    }

    /// Every operator over every type of value, alone and in groups: a
    /// timeline gives exactly the spans the filters accept, with the values
    /// asked for, or names the frames to read when it does not hold them all.
    #[test]
    fn timelines_answer_as_the_spans_do() {
        use crate::raw::tests::{cases, entries, filters};
        let dir = tempfile::tempdir().unwrap();
        let (mut spans, mut read) = (0, 0);
        for (n, (key, other)) in [("http.route", "server.address"), ("http.route", "url.full")]
            .into_iter()
            .enumerate()
        {
            let mut entries = entries(key, other);
            for (at, entry) in entries.iter_mut().enumerate() {
                let start = 1_000 + (at as u64 * 7919) % 500;
                entry.span.start_time_unix_nano = start;
                entry.span.end_time_unix_nano = start + (at as u64 * 31) % 90;
            }
            let block = block(dir.path(), &entries, n as u64 + 1);
            assert!(present(block.path()));
            let whole = all(&block);
            for case in &cases(&filters(key, other)) {
                for window in [(0, u64::MAX), (1_104, 1_210)] {
                    let expected: BTreeMap<_, _> = whole
                        .iter()
                        .filter(|(_, entry)| {
                            entry.span.start_time_unix_nano <= window.1
                                && entry.span.end_time_unix_nano >= window.0
                                && case.iter().all(|filter| filter.matches(entry))
                        })
                        .map(|(frame, entry)| ((entry.trace_id, entry.span_id), (*frame, entry)))
                        .collect();
                    let reads = [key, "server.address"];
                    let scan = Scan::new(vec![(case, window)], false, Some(&reads));
                    let plan = Plan::new(&block, &scan, &[]).unwrap();
                    if !scan.complete {
                        let frames = plan.frames().unwrap();
                        assert!(expected.values().all(|(frame, _)| frames.contains(frame)));
                        read += 1;
                        continue;
                    }
                    let found: Vec<Entry> = plan
                        .groups()
                        .into_iter()
                        .flat_map(|group| plan.spans(group).unwrap())
                        .collect();
                    assert_eq!(found.len(), expected.len(), "{case:?}");
                    for entry in &found {
                        let (_, from) = expected[&(entry.trace_id, entry.span_id)];
                        for (scope, key) in [
                            (Scope::Span, reads[0]),
                            (Scope::Span, reads[1]),
                            (Scope::Resource, "service.name"),
                            (Scope::Intrinsic, "name"),
                            (Scope::Intrinsic, "status"),
                            (Scope::Intrinsic, "statusMessage"),
                            (Scope::Intrinsic, "kind"),
                            (Scope::Intrinsic, "duration"),
                        ] {
                            let value = |entry| format!("{:?}", entry_value(entry, scope, key));
                            assert_eq!(value(entry), value(from), "{key}");
                        }
                        assert_eq!(
                            entry.span.start_time_unix_nano,
                            from.span.start_time_unix_nano
                        );
                        assert_eq!(entry.span.parent_span_id, from.span.parent_span_id);
                        assert_eq!(entry.span.status, from.span.status);
                    }
                    spans += found.len();
                }
            }
        }
        assert!(spans > 5_000 && read > 100, "{spans} {read}");
    }

    /// Traces of several levels, some long, some with a parent missing or
    /// going round: a span's chain matches here where it does in its frame.
    #[test]
    fn chains_match_as_the_spans_do() {
        let dir = tempfile::tempdir().unwrap();
        let base = crate::raw::tests::entries("http.route", "server.address");
        let mix = |n: u64| n.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 24;
        let mut entries = Vec::new();
        for trace in 0..90u64 {
            let count = 3 + mix(trace) % 14;
            for at in 0..count {
                let n = trace * 100 + at;
                let mut entry = base[(mix(n) % base.len() as u64) as usize].clone();
                entry.trace_id = u128::from(trace + 1).to_be_bytes();
                entry.span_id = (n + 1).to_be_bytes();
                entry.span.trace_id = entry.trace_id.to_vec();
                entry.span.span_id = entry.span_id.to_vec();
                entry.span.parent_span_id = match mix(n + 7) % 12 {
                    _ if at == 0 => Vec::new(),
                    0 => 0xdead_u64.to_be_bytes().to_vec(),
                    1 => (n + 2).to_be_bytes().to_vec(),
                    _ => (trace * 100 + mix(n + 3) % at + 1).to_be_bytes().to_vec(),
                };
                entry.span.name = format!("op-{}", mix(n + 1) % 5);
                entry.span.kind = (mix(n + 2) % 6) as i32;
                let start =
                    1_000 + trace * 40 + mix(n + 4) % if trace % 9 == 0 { 3000 } else { 60 };
                entry.span.start_time_unix_nano = start;
                entry.span.end_time_unix_nano = start + mix(n + 5) % 50;
                entries.push(entry);
            }
        }
        let block = block(dir.path(), &entries, 9);
        let whole = all(&block);
        let mut traces: BTreeMap<(u32, TraceId), BTreeMap<[u8; 8], Entry>> = BTreeMap::new();
        for (frame, entry) in &whole {
            traces
                .entry((*frame, entry.trace_id))
                .or_default()
                .insert(entry.span_id, entry.clone());
        }
        let kind = |kind| {
            Filter::new(
                Scope::Intrinsic,
                "kind",
                Operator::Equal,
                TagValue::Kind(kind),
            )
        };
        let name = |name: &'static str| {
            Filter::new(
                Scope::Intrinsic,
                "name",
                Operator::Equal,
                TagValue::String(name.into()),
            )
        };
        let mut matched = 0;
        for chain in [
            vec![(false, vec![kind("server")])],
            vec![(true, vec![kind("server")])],
            vec![(false, vec![name("op-1"), kind("client")])],
            vec![(false, vec![])],
            vec![(true, vec![kind("client")]), (false, vec![kind("server")])],
            vec![(false, vec![name("op-2")]), (true, vec![name("op-3")])],
            vec![(false, vec![name("absent")])],
        ] {
            for last in [vec![], vec![kind("client")], vec![name("op-1")]] {
                for window in [(0, u64::MAX), (1_500, 2_200)] {
                    let mut expected: Vec<_> = traces
                        .values()
                        .flat_map(|spans| {
                            spans.values().filter(|entry| {
                                entry.span.start_time_unix_nano <= window.1
                                    && entry.span.end_time_unix_nano >= window.0
                                    && last.iter().all(|filter| filter.matches(entry))
                                    && crate::engine::ancestors_match(spans, entry, &chain)
                            })
                        })
                        .map(|entry| (entry.trace_id, entry.span_id))
                        .collect();
                    expected.sort_unstable();
                    let selectors = chain
                        .iter()
                        .map(|(_, filters)| (filters.as_slice(), (0, u64::MAX)))
                        .chain([(last.as_slice(), window)])
                        .collect();
                    let scan = Scan::new(selectors, true, Some(&[]));
                    let directs = vec![chain.iter().map(|(direct, _)| *direct).collect()];
                    let plan = Plan::new(&block, &scan, &directs).unwrap();
                    let mut found: Vec<_> = plan
                        .traces()
                        .unwrap()
                        .iter()
                        .map(|entry| (entry.trace_id, entry.span_id))
                        .collect();
                    found.sort_unstable();
                    assert_eq!(found, expected, "{chain:?} {last:?} {window:?}");
                    matched += found.len();
                }
            }
        }
        assert!(matched > 1_000, "{matched}");
    }

    /// A frame with a span the columns cannot say is left out and named.
    #[test]
    fn a_frame_it_cannot_say_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let entries = crate::raw::tests::entries("http.route", "server.address");
        let mut writer = Writer::default();
        for frame in 0..4 {
            for entry in &entries {
                let mut entry = entry.clone();
                if frame == 2 && entry.span_id == entries[5].span_id {
                    entry.span.status = Some(Status {
                        code: -5,
                        ..Default::default()
                    });
                }
                writer.add(&entry);
            }
            writer.flush();
        }
        let path = dir.path().join("a.blk");
        writer.finish(&path);
        let table = Table::read(&path, 4).unwrap();
        assert_eq!(table.whole, [2]);
        let rows: u32 = table.groups.iter().map(|group| group.rows).sum();
        assert_eq!(rows as usize, entries.len() * 3);
        assert!(Table::read(&path, 5).is_none(), "another block's");
    }

    /// `BENCH_SPANS`, or enough for a dozen groups.
    fn bench_spans() -> u64 {
        std::env::var("BENCH_SPANS")
            .ok()
            .and_then(|count| count.parse().ok())
            .unwrap_or(400_000)
    }

    /// Spans of 1 KB, a query at a time on one thread: run with
    /// `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_scan() {
        ROWS_IN_TESTS.store(32_768, Relaxed);
        use crate::engine::Operator;
        use opentelemetry_proto::tonic::resource::v1::Resource;
        let text = |key: &str, value: String| KeyValue {
            key: key.into(),
            value: Some(AnyValue {
                value: Some(any_value::Value::StringValue(value)),
            }),
            ..Default::default()
        };
        let contexts: Vec<Arc<SharedContext>> = (0..200)
            .map(|n| {
                let value = Context {
                    resource: Some(Resource {
                        attributes: vec![
                            // In the order of their keys, as they are stored.
                            text("artemis.project", format!("p-{}", n % 5)),
                            text("k8s.cluster.name", format!("c-{}", n % 5)),
                            text("k8s.pod.name", format!("pod-{n}")),
                            text("service.name", format!("svc-{}", n % 60)),
                        ],
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                Arc::new(SharedContext {
                    encoded: value.encode_to_vec(),
                    value,
                })
            })
            .collect();
        // splitmix64: IDs that compress as little as real ones.
        let mix = |n: u64| {
            let n = n.wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let n = (n ^ (n >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            let n = (n ^ (n >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (n ^ (n >> 31)) >> 1
        };
        let mut spans = Vec::new();
        for n in 0..bench_spans() {
            let (trace, at) = (n / 12, n % 12);
            let mut id = [0; 16];
            id[..8].copy_from_slice(&mix(trace).to_be_bytes());
            id[8..].copy_from_slice(&trace.to_be_bytes());
            let start = 1_797_900_000_000_000_000 + trace * 1_000_000 + at * 1000;
            let kind = 1 + (mix(n) % 3) as i32;
            spans.push(Entry {
                context: Arc::clone(&contexts[(mix(trace * 7 + at / 4) % 200) as usize]),
                trace_id: id,
                span_id: (mix(n) + 1).to_be_bytes(),
                charge: 0,
                span: Span {
                    trace_id: id.to_vec(),
                    span_id: (mix(n) + 1).to_be_bytes().to_vec(),
                    parent_span_id: if at == 0 {
                        Vec::new()
                    } else {
                        (mix(n - 1) + 1).to_be_bytes().to_vec()
                    },
                    name: if at == 0 && trace % 5 == 0 {
                        "GET /api/thing/7".into()
                    } else {
                        format!("GET /api/other/{}", mix(n + 5) % 250)
                    },
                    kind,
                    start_time_unix_nano: start,
                    end_time_unix_nano: start + mix(n) % 50_000_000,
                    attributes: vec![
                        text("http.method", "GET".into()),
                        text("http.route", format!("/api/thing/{}", mix(n) % 250)),
                        text("server.address", format!("host-{}", mix(n) % 80)),
                        text("client.address", format!("10.0.0.{}", mix(n) % 200)),
                        text("db.system", "postgresql".into()),
                        text("user_agent.original", format!("agent/{}", mix(n) % 20)),
                        text("url.full", format!("{n:0900}")),
                    ],
                    status: Some(Status {
                        code: if mix(n) % 30 == 0 { 2 } else { 0 },
                        message: String::new(),
                    }),
                    ..Default::default()
                },
            });
        }
        let mut traces: BTreeMap<TraceId, Vec<&Entry>> = BTreeMap::new();
        for entry in &spans {
            traces.entry(entry.trace_id).or_default().push(entry);
        }
        let dir = tempfile::tempdir().unwrap();
        let policy = crate::engine::IndexPolicy::default();
        let path = crate::sealed::write(dir.path(), "t", &traces, 1, &policy).unwrap();
        let block = crate::sealed::open_one(&path, "t").unwrap();
        println!(
            "{} spans, {} frames, columns {} KB of {} KB",
            spans.len(),
            block.frame_count(),
            std::fs::metadata(path_of(&path)).unwrap().len() / 1024,
            std::fs::metadata(&path).unwrap().len() / 1024,
        );
        let service = |n: usize| {
            Filter::new(
                Scope::Resource,
                "service.name",
                Operator::Equal,
                TagValue::String(format!("svc-{n}").into()),
            )
        };
        let error = Filter::new(
            Scope::Intrinsic,
            "status",
            Operator::Equal,
            TagValue::Status("error"),
        );
        let name = Filter::new(
            Scope::Intrinsic,
            "name",
            Operator::Equal,
            TagValue::String("GET /api/thing/7".into()),
        );
        let wide = (0, u64::MAX);
        let one = [error];
        let (served, called) = ([service(3), name], [service(3)]);
        for (label, selectors, structural) in [
            ("errors", vec![(&one[..], wide)], false),
            ("one service", vec![(&called[..], wide)], false),
            ("its name", vec![(&served[1..], wide)], false),
            ("one endpoint", vec![(&served[..], wide)], false),
            (
                "calls of an endpoint",
                vec![(&served[..], wide), (&called[..], wide)],
                true,
            ),
        ] {
            let chains = if structural {
                vec![vec![false]]
            } else {
                vec![]
            };
            for _ in 0..2 {
                let began = std::time::Instant::now();
                let scan = Scan::new(selectors.clone(), structural, Some(&["http.method"]));
                let plan = Plan::new(&block, &scan, &chains).unwrap();
                let found = if structural {
                    plan.traces().unwrap().len()
                } else {
                    let groups = plan.groups().into_iter();
                    groups.map(|group| plan.spans(group).unwrap().len()).sum()
                };
                println!("{label}: {found} spans, {:.1?}", began.elapsed());
            }
        }
    }
}
