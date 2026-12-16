//! Symbol and stack tables of a sealed frame.
//!
//! A sealed frame (one series, a run of its profiles) keeps every resolved
//! frame (a symbol, or an address when a location has none) and every stack
//! once; a profile keeps only its samples as stack IDs and values. A target's
//! profiles repeat the same few hundred stacks, so this stores each symbol
//! once a frame instead of once a profile.
//!
//! Frames are those `Stacks` resolves from a pprof, so a merge of tables
//! gives the same flame graph as a merge of the pprof it came from. A
//! download rebuilds a pprof with one location per frame: same stacks and
//! values, not the bytes that were pushed.

use std::{
    collections::{HashMap, hash_map},
    sync::{Arc, OnceLock},
};

use bytes::Bytes;
use prost::Message;

use crate::{
    engine::{Error, SeriesKey},
    pprof::{Function, Line, Location, Mapping, Profile, Sample, ValidatedProfile, ValueType},
    stacks::{Frame, Stack, resolve_locations, sample_stack},
};

#[derive(Clone, PartialEq, Message)]
struct TablesProto {
    #[prost(string, repeated, tag = "1")]
    strings: Vec<String>,
    #[prost(message, repeated, tag = "2")]
    frames: Vec<FrameProto>,
    #[prost(message, repeated, tag = "3")]
    stacks: Vec<StackProto>,
}

/// A symbol frame (`name`, `system_name`, `file`, `line`, `column`) or, with
/// `address` set, an address frame (`module`, `build_id`, `offset`,
/// `relative`). Text fields are indices into `strings`.
#[derive(Clone, PartialEq, Message)]
struct FrameProto {
    #[prost(bool, tag = "1")]
    address: bool,
    #[prost(uint32, tag = "2")]
    name: u32,
    #[prost(uint32, tag = "3")]
    system_name: u32,
    #[prost(uint32, tag = "4")]
    file: u32,
    #[prost(int64, tag = "5")]
    line: i64,
    #[prost(int64, tag = "6")]
    column: i64,
    #[prost(uint32, tag = "7")]
    module: u32,
    #[prost(uint32, tag = "8")]
    build_id: u32,
    #[prost(uint64, tag = "9")]
    offset: u64,
    #[prost(bool, tag = "10")]
    relative: bool,
}

/// Frame IDs, root first.
#[derive(Clone, PartialEq, Message)]
struct StackProto {
    #[prost(uint32, repeated, tag = "1")]
    frames: Vec<u32>,
}

/// Decoded tables.
pub struct Tables {
    frames: Vec<Arc<Frame>>,
    /// Frame IDs of each stack, root first.
    stack_frames: Vec<Vec<u32>>,
    /// The same stacks, resolved.
    stacks: Vec<Stack>,
}

impl Tables {
    pub fn stack(&self, id: u32) -> Result<&Stack, Error> {
        self.stacks.get(id as usize).ok_or_else(corrupt)
    }

    fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let proto = TablesProto::decode(bytes).map_err(|_| corrupt())?;
        let strings: Vec<Arc<str>> = proto
            .strings
            .into_iter()
            .map(|text| Arc::from(text.as_str()))
            .collect();
        let string = |id: u32| strings.get(id as usize).cloned().ok_or_else(corrupt);
        let mut frames = Vec::with_capacity(proto.frames.len());
        for frame in proto.frames {
            frames.push(Arc::new(if frame.address {
                Frame::Address {
                    module: string(frame.module)?,
                    build_id: string(frame.build_id)?,
                    address: format!("{:#x}", frame.offset),
                    relative: frame.relative,
                }
            } else {
                Frame::Symbol {
                    name: string(frame.name)?,
                    system_name: string(frame.system_name)?,
                    file: string(frame.file)?,
                    line: frame.line,
                    column: frame.column,
                }
            }));
        }
        let mut stacks = Vec::with_capacity(proto.stacks.len());
        let mut stack_frames = Vec::with_capacity(proto.stacks.len());
        for stack in proto.stacks {
            stacks.push(
                stack
                    .frames
                    .iter()
                    .map(|&id| frames.get(id as usize).cloned().ok_or_else(corrupt))
                    .collect::<Result<Stack, _>>()?,
            );
            stack_frames.push(stack.frames);
        }
        Ok(Self {
            frames,
            stack_frames,
            stacks,
        })
    }
}

/// A frame's encoded tables, decoded on first use: a time series reads only
/// the stored totals and never needs them.
pub struct FrameTables {
    raw: Bytes,
    decoded: OnceLock<Option<Tables>>,
}

impl FrameTables {
    pub fn new(raw: Bytes) -> Self {
        Self {
            raw,
            decoded: OnceLock::new(),
        }
    }

    pub fn get(&self) -> Result<&Tables, Error> {
        self.decoded
            .get_or_init(|| Tables::decode(&self.raw).ok())
            .as_ref()
            .ok_or_else(corrupt)
    }
}

impl std::fmt::Debug for FrameTables {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "FrameTables({} bytes)", self.raw.len())
    }
}

fn corrupt() -> Error {
    Error::Storage(artemis_storage::StorageError::Corrupt(
        "sealed profile symbol tables",
    ))
}

/// A sealed profile's samples: `values` holds one value per type of the
/// series for each stack, so `values[i * types + t]` is stack `stacks[i]`'s
/// value of type `t`.
#[derive(Clone, Debug)]
pub struct Samples {
    pub tables: Arc<FrameTables>,
    pub stacks: Vec<u32>,
    pub values: Vec<i64>,
}

/// Builds one frame's tables, interning strings, frames and stacks.
#[derive(Default)]
pub struct Builder {
    proto: TablesProto,
    strings: HashMap<Arc<str>, u32>,
    frames: HashMap<Arc<Frame>, u32>,
    stacks: HashMap<Vec<u32>, u32>,
    /// Stacks of other tables already interned here: (tables, stack ID).
    moved: HashMap<(usize, u32), u32>,
    bytes: usize,
}

impl Builder {
    /// The encoded size so far, roughly.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn finish(self) -> Bytes {
        self.proto.encode_to_vec().into()
    }

    fn string(&mut self, text: &Arc<str>) -> u32 {
        if self.proto.strings.is_empty() {
            self.proto.strings.push(String::new());
            self.strings.insert(Arc::from(""), 0);
        }
        match self.strings.entry(text.clone()) {
            hash_map::Entry::Occupied(row) => *row.get(),
            hash_map::Entry::Vacant(row) => {
                let id = self.proto.strings.len() as u32;
                self.bytes += text.len() + 2;
                self.proto.strings.push(text.to_string());
                row.insert(id);
                id
            }
        }
    }

    fn frame(&mut self, frame: &Arc<Frame>) -> u32 {
        if let Some(&id) = self.frames.get(frame) {
            return id;
        }
        let proto = match frame.as_ref() {
            Frame::Symbol {
                name,
                system_name,
                file,
                line,
                column,
            } => FrameProto {
                name: self.string(name),
                system_name: self.string(system_name),
                file: self.string(file),
                line: *line,
                column: *column,
                ..FrameProto::default()
            },
            Frame::Address {
                module,
                build_id,
                address,
                relative,
            } => FrameProto {
                address: true,
                module: self.string(module),
                build_id: self.string(build_id),
                offset: u64::from_str_radix(address.trim_start_matches("0x"), 16)
                    .expect("address frames are formatted as hex"),
                relative: *relative,
                ..FrameProto::default()
            },
        };
        let id = self.proto.frames.len() as u32;
        self.bytes += 16;
        self.proto.frames.push(proto);
        self.frames.insert(frame.clone(), id);
        id
    }

    fn intern_stack(&mut self, frames: Vec<u32>) -> u32 {
        if let Some(&id) = self.stacks.get(&frames) {
            return id;
        }
        let id = self.proto.stacks.len() as u32;
        self.bytes += 2 * frames.len() + 2;
        self.proto.stacks.push(StackProto {
            frames: frames.clone(),
        });
        self.stacks.insert(frames, id);
        id
    }

    fn stack(&mut self, stack: &Stack) -> u32 {
        let frames = stack.iter().map(|frame| self.frame(frame)).collect();
        self.intern_stack(frames)
    }

    /// A pprof's samples for the series' types (`types[t]` is the pprof
    /// sample type index of the series' type `t`): samples with the same
    /// stack are summed, and all-zero samples are dropped.
    pub fn add_profile(
        &mut self,
        profile: &ValidatedProfile,
        types: &[usize],
    ) -> (Vec<u32>, Vec<i64>) {
        let locations = resolve_locations(profile);
        let mut rows = HashMap::<u32, usize>::new();
        let mut stacks = Vec::new();
        let mut values: Vec<i64> = Vec::new();
        for sample in &profile.sample {
            let sample_values: Vec<i64> = types.iter().map(|&index| sample.value[index]).collect();
            if sample_values.iter().all(|&value| value == 0) {
                continue;
            }
            let id = self.stack(&sample_stack(&locations, sample));
            if let Some(&row) = rows.get(&id) {
                let current = &mut values[row * types.len()..(row + 1) * types.len()];
                let summed: Option<Vec<i64>> = current
                    .iter()
                    .zip(&sample_values)
                    .map(|(left, right)| left.checked_add(*right))
                    .collect();
                if let Some(summed) = summed {
                    current.copy_from_slice(&summed);
                    continue;
                }
            }
            rows.insert(id, stacks.len());
            stacks.push(id);
            values.extend(sample_values);
        }
        self.bytes += 3 * stacks.len() + 4 * values.len();
        (stacks, values)
    }

    /// Stack `id` of other tables, interned here.
    pub fn move_stack(&mut self, tables: &Arc<FrameTables>, id: u32) -> Result<u32, Error> {
        let source = Arc::as_ptr(tables) as usize;
        if let Some(&moved) = self.moved.get(&(source, id)) {
            return Ok(moved);
        }
        let decoded = tables.get()?;
        let old = decoded.stack_frames.get(id as usize).ok_or_else(corrupt)?;
        let frames = old
            .iter()
            .map(|&frame| self.frame(&decoded.frames[frame as usize]))
            .collect();
        let moved = self.intern_stack(frames);
        self.moved.insert((source, id), moved);
        Ok(moved)
    }

    /// Counts a moved profile's samples in the size estimate.
    pub fn count_samples(&mut self, stacks: usize, values: usize) {
        self.bytes += 3 * stacks + 4 * values;
    }
}

/// Rebuilds a pprof of a sealed profile: one location per frame, one sample
/// per stored stack, the series' types as sample types.
pub fn rebuild(
    key: &SeriesKey,
    time_nanos: i64,
    duration_nanos: i64,
    period: i64,
    samples: &Samples,
) -> Result<Vec<u8>, Error> {
    let tables = samples.tables.get()?;
    let types = key.types.len();
    if samples.values.len() != samples.stacks.len() * types {
        return Err(corrupt());
    }
    let mut profile = Profile {
        time_nanos,
        duration_nanos,
        period,
        ..Profile::default()
    };
    let mut strings = StringTable::default();
    for kind in &key.types {
        profile.sample_type.push(ValueType {
            r#type: strings.id(&kind.sample_type),
            unit: strings.id(&kind.sample_unit),
        });
    }
    if let Some(kind) = key.types.first()
        && !(kind.period_type.is_empty() && kind.period_unit.is_empty())
    {
        profile.period_type = Some(ValueType {
            r#type: strings.id(&kind.period_type),
            unit: strings.id(&kind.period_unit),
        });
    }
    // A symbol whose name and system name are both empty text still needs a
    // non-zero string ID, or it would read back as an address frame.
    let mut empty_name = None;
    let mut locations = HashMap::<u32, u64>::new();
    for &stack in &samples.stacks {
        for &frame in tables
            .stack_frames
            .get(stack as usize)
            .ok_or_else(corrupt)?
        {
            if locations.contains_key(&frame) {
                continue;
            }
            let id = profile.location.len() as u64 + 1;
            let mut location = Location {
                id,
                ..Location::default()
            };
            match tables.frames[frame as usize].as_ref() {
                Frame::Symbol {
                    name,
                    system_name,
                    file,
                    line,
                    column,
                } => {
                    let mut name_id = strings.id(name);
                    let system_id = strings.id(system_name);
                    if name_id == 0 && system_id == 0 {
                        name_id = *empty_name.get_or_insert_with(|| strings.push(""));
                    }
                    let filename = strings.id(file);
                    profile.function.push(Function {
                        id,
                        name: name_id,
                        system_name: system_id,
                        filename,
                        ..Function::default()
                    });
                    location.line.push(Line {
                        function_id: id,
                        line: *line,
                        column: *column,
                    });
                }
                Frame::Address {
                    module,
                    build_id,
                    address,
                    relative,
                } => {
                    location.address = u64::from_str_radix(address.trim_start_matches("0x"), 16)
                        .map_err(|_| corrupt())?;
                    let filename = strings.id(module);
                    let build = strings.id(build_id);
                    if *relative || filename != 0 || build != 0 {
                        // Relative: a mapping at 0 with no limit gives the
                        // offset back. Not relative: a mapping of one byte
                        // at 1 contains no address, so none is relocated.
                        let (start, limit) = if *relative { (0, 0) } else { (1, 1) };
                        let mapping = profile.mapping.len() as u64 + 1;
                        profile.mapping.push(Mapping {
                            id: mapping,
                            memory_start: start,
                            memory_limit: limit,
                            filename,
                            build_id: build,
                            ..Mapping::default()
                        });
                        location.mapping_id = mapping;
                    }
                }
            }
            profile.location.push(location);
            locations.insert(frame, id);
        }
    }
    for (index, &stack) in samples.stacks.iter().enumerate() {
        profile.sample.push(Sample {
            // pprof lists the leaf first.
            location_id: tables.stack_frames[stack as usize]
                .iter()
                .rev()
                .map(|frame| locations[frame])
                .collect(),
            value: samples.values[index * types..(index + 1) * types].to_vec(),
            ..Sample::default()
        });
    }
    profile.string_table = strings.table;
    Ok(profile.encode_to_vec())
}

/// A pprof string table under construction; `""` is ID 0.
struct StringTable {
    table: Vec<String>,
    ids: HashMap<String, i64>,
}

impl Default for StringTable {
    fn default() -> Self {
        Self {
            table: vec![String::new()],
            ids: HashMap::from([(String::new(), 0)]),
        }
    }
}

impl StringTable {
    fn id(&mut self, text: &str) -> i64 {
        if let Some(&id) = self.ids.get(text) {
            return id;
        }
        let id = self.push(text);
        self.ids.insert(text.to_owned(), id);
        id
    }

    fn push(&mut self, text: &str) -> i64 {
        self.table.push(text.to_owned());
        self.table.len() as i64 - 1
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::{engine::ProfileType, stacks::Stacks};

    fn content(profile: &ValidatedProfile, index: usize) -> BTreeMap<Stack, i64> {
        let mut stacks = Stacks::default();
        stacks.add(profile, index).unwrap();
        stacks.values
    }

    fn kind(sample_type: &str, sample_unit: &str) -> ProfileType {
        ProfileType {
            sample_type: sample_type.into(),
            sample_unit: sample_unit.into(),
            period_type: "space".into(),
            period_unit: "bytes".into(),
            ..ProfileType::default()
        }
    }

    #[test]
    fn tables_and_rebuilt_pprof_keep_every_stack_and_value() {
        let strings = [
            "",
            "alloc_space",
            "bytes",
            "inuse_space",
            "app",
            "build-42",
            "outer",
            "inner",
            "main.go",
            "space",
            "",
            "libc.so",
        ];
        let line = |function_id, line| Line {
            function_id,
            line,
            column: 3,
        };
        let profile = Profile {
            string_table: strings.map(String::from).into(),
            // A third type the series does not keep.
            sample_type: vec![
                ValueType { r#type: 1, unit: 2 },
                ValueType { r#type: 3, unit: 2 },
                ValueType { r#type: 9, unit: 2 },
            ],
            period_type: Some(ValueType { r#type: 9, unit: 2 }),
            period: 512,
            time_nanos: 7,
            duration_nanos: 9,
            sample: vec![
                Sample {
                    location_id: vec![2, 1],
                    value: vec![10, 3, 1],
                    ..Default::default()
                },
                // The same stack again: summed.
                Sample {
                    location_id: vec![2, 1],
                    value: vec![5, 0, 1],
                    ..Default::default()
                },
                Sample {
                    location_id: vec![3, 4, 5, 1],
                    value: vec![-4, 2, 0],
                    ..Default::default()
                },
                // Zero in both kept types: dropped.
                Sample {
                    location_id: vec![3],
                    value: vec![0, 0, 8],
                    ..Default::default()
                },
            ],
            function: vec![
                Function {
                    id: 1,
                    name: 6,
                    filename: 8,
                    ..Default::default()
                },
                Function {
                    id: 2,
                    system_name: 7,
                    ..Default::default()
                },
                // A name that is empty text at a non-zero ID.
                Function {
                    id: 3,
                    name: 10,
                    ..Default::default()
                },
            ],
            location: vec![
                // Inline: inner called from outer.
                Location {
                    id: 1,
                    line: vec![line(2, 20), line(1, 10)],
                    ..Default::default()
                },
                // Relative to its mapping.
                Location {
                    id: 2,
                    mapping_id: 1,
                    address: 0x1030,
                    ..Default::default()
                },
                // Outside its mapping: absolute, with the module kept.
                Location {
                    id: 3,
                    mapping_id: 2,
                    address: 0x9000,
                    ..Default::default()
                },
                // No mapping.
                Location {
                    id: 4,
                    address: 0x42,
                    ..Default::default()
                },
                Location {
                    id: 5,
                    line: vec![line(3, 0)],
                    ..Default::default()
                },
            ],
            mapping: vec![
                Mapping {
                    id: 1,
                    memory_start: 0x1000,
                    memory_limit: 0x2000,
                    file_offset: 0x20,
                    filename: 4,
                    build_id: 5,
                    ..Default::default()
                },
                Mapping {
                    id: 2,
                    memory_start: 0x1000,
                    memory_limit: 0x2000,
                    filename: 11,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let (_, profile) = Profile::parse(&profile.encode_to_vec()).unwrap();
        let key = SeriesKey {
            labels: Vec::new(),
            types: vec![kind("alloc_space", "bytes"), kind("inuse_space", "bytes")],
        };
        let mut builder = Builder::default();
        let (stacks, values) = builder.add_profile(&profile, &[0, 1]);
        assert_eq!(stacks.len(), 2);
        assert_eq!(values, vec![15, 3, -4, 2]);
        let samples = Samples {
            tables: Arc::new(FrameTables::new(builder.finish())),
            stacks,
            values,
        };
        let check = |samples: &Samples| {
            let rebuilt = rebuild(&key, 7, 9, 512, samples).unwrap();
            let (_, rebuilt) = Profile::parse(&rebuilt).unwrap();
            assert_eq!((rebuilt.time_nanos, rebuilt.duration_nanos), (7, 9));
            assert_eq!(rebuilt.period, 512);
            assert_eq!(
                rebuilt.value_type(rebuilt.period_type.as_ref().unwrap()),
                Ok(("space", "bytes"))
            );
            for index in 0..2 {
                assert_eq!(content(&rebuilt, index), content(&profile, index));
            }
        };
        check(&samples);
        // A merge moves the stacks into another frame's tables.
        let mut merged = Builder::default();
        let (other, _) = merged.add_profile(&profile, &[1, 0]);
        let moved = Samples {
            stacks: samples
                .stacks
                .iter()
                .map(|&id| merged.move_stack(&samples.tables, id).unwrap())
                .collect(),
            values: samples.values.clone(),
            tables: Arc::new(FrameTables::new(merged.finish())),
        };
        let mut both = other.clone();
        both.sort();
        let mut again = moved.stacks.clone();
        again.sort();
        assert_eq!(both, again, "the same stacks are interned once");
        check(&moved);
    }
}
