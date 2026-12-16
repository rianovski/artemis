use std::{
    collections::BTreeMap,
    io::{self, Write},
    os::fd::BorrowedFd,
    path::Path,
    sync::atomic::AtomicBool,
    time::{SystemTime, UNIX_EPOCH},
};

use artemis_protocol::pprof::{
    Function, Label, Line, Location, MAX_LOCATIONS, MAX_PROFILE_BYTES, MAX_STACK_DEPTH, Mapping,
    Profile, Sample, ValueType,
};
use flate2::{Compression, write::GzEncoder};
use prost::Message;
use serde_json::json;

use super::{
    Error, capability_bits, check_capture_active,
    executable::{Executable, Images},
};

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Frame {
    Kernel(u64),
    User(u64),
    Unavailable,
}

pub(super) enum Kind {
    Cpu { frequency: u64 },
    OffCpu,
}

pub(super) struct Thread<'a> {
    pub host_pid: u32,
    pub host_tid: u32,
    pub pid: u32,
    pub tid: u32,
    pub name: &'a str,
}

pub(super) struct Builder {
    profile: Profile,
    locations: BTreeMap<Frame, u64>,
    strings: BTreeMap<String, i64>,
    functions: BTreeMap<(usize, u64), u64>,
    mappings: BTreeMap<usize, usize>,
    executable: Option<Executable>,
    images: Option<Images>,
    cpu_period: Option<u64>,
    count: u64,
    nanos: u64,
    missing_stacks: usize,
    truncated_stacks: usize,
}

impl Builder {
    pub(super) fn new(kind: Kind, process: &Path) -> Result<Self, Error> {
        let (sample_type, cpu_period) = match kind {
            Kind::Cpu { frequency } => ("cpu", Some(1_000_000_000 / frequency)),
            Kind::OffCpu => ("off_cpu", None),
        };
        let executable = Executable::open(process);
        let time_nanos = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())?;
        let count = ValueType { r#type: 1, unit: 2 };
        let time = ValueType { r#type: 3, unit: 4 };
        let string_table = ["", "samples", "count", sample_type, "nanoseconds"].map(String::from);
        let strings = string_table
            .iter()
            .enumerate()
            .map(|(index, text)| (text.clone(), index as i64))
            .collect();
        Ok(Self {
            profile: Profile {
                sample_type: vec![count, time.clone()],
                string_table: string_table.into(),
                time_nanos,
                period_type: Some(time),
                period: cpu_period.unwrap_or_default() as i64,
                default_sample_type: 3,
                ..Default::default()
            },
            locations: BTreeMap::new(),
            strings,
            functions: BTreeMap::new(),
            mappings: BTreeMap::new(),
            executable,
            images: None,
            cpu_period,
            count: 0,
            nanos: 0,
            missing_stacks: 0,
            truncated_stacks: 0,
        })
    }

    pub(super) fn resolve_mappings(&mut self) {
        self.images = self.executable.take().and_then(Executable::resolve);
    }

    fn string(&mut self, text: &str) -> i64 {
        if let Some(index) = self.strings.get(text) {
            return *index;
        }
        let index = self.profile.string_table.len() as i64;
        self.profile.string_table.push(text.into());
        self.strings.insert(text.into(), index);
        index
    }

    fn location(&mut self, frame: Frame) -> Result<u64, Error> {
        if let Some(id) = self.locations.get(&frame) {
            return Ok(*id);
        }
        if self.profile.location.len() >= MAX_LOCATIONS {
            return Err("capture exceeds the pprof location budget".into());
        }
        let id = self.profile.location.len() as u64 + 1;
        let mut location = Location {
            id,
            ..Default::default()
        };
        match frame {
            Frame::Kernel(address) => location.address = address,
            Frame::User(address) => {
                location.address = address;
                if let Some(images) = &mut self.images
                    && let Some((index, area, image)) = images.area(address)
                {
                    let symbol = image.and_then(|image| image.symbol(address, area));
                    let function_key = symbol.map(|(start, _)| (index, start));
                    let name = function_key
                        .filter(|key| !self.functions.contains_key(key))
                        .and_then(|_| symbol.map(|(_, symbol)| symbol.name.clone()));
                    let mapping = if let Some(&mapping) = self.mappings.get(&index) {
                        mapping
                    } else {
                        let path = area.path.clone();
                        let build_id = image
                            .map(|image| image.build_id.clone())
                            .unwrap_or_default();
                        let mut row = Mapping {
                            id: self.profile.mapping.len() as u64 + 1,
                            memory_start: area.start,
                            memory_limit: area.end,
                            file_offset: area.offset,
                            ..Default::default()
                        };
                        row.filename = self.string(&path);
                        row.build_id = self.string(&build_id);
                        let mapping = self.profile.mapping.len();
                        self.profile.mapping.push(row);
                        self.mappings.insert(index, mapping);
                        mapping
                    };
                    location.mapping_id = self.profile.mapping[mapping].id;
                    if let Some(key) = function_key {
                        self.profile.mapping[mapping].has_functions = true;
                        let function_id = if let Some(&id) = self.functions.get(&key) {
                            id
                        } else {
                            let name = self.string(&name.expect("new function has a symbol"));
                            let id = self.profile.function.len() as u64 + 1;
                            self.profile.function.push(Function {
                                id,
                                name,
                                system_name: name,
                                ..Default::default()
                            });
                            self.functions.insert(key, id);
                            id
                        };
                        location.line.push(Line {
                            function_id,
                            ..Default::default()
                        });
                    }
                }
            }
            Frame::Unavailable => {
                let name = self.string("[stack unavailable]");
                let function_id = self.profile.function.len() as u64 + 1;
                self.profile.function.push(Function {
                    id: function_id,
                    name,
                    ..Default::default()
                });
                location.line.push(Line {
                    function_id,
                    ..Default::default()
                });
            }
        }
        self.profile.location.push(location);
        self.locations.insert(frame, id);
        Ok(id)
    }

    pub(super) fn add(
        &mut self,
        thread: Thread<'_>,
        kernel: &[u64],
        user: &[u64],
        count: u64,
        blocked: Option<(u64, &str)>,
    ) -> Result<(), Error> {
        let nanos = if let Some(period) = self.cpu_period {
            count
                .checked_mul(period)
                .ok_or("CPU time estimate overflow")?
        } else {
            blocked.ok_or("missing blocked interval duration")?.0
        };
        self.count = self
            .count
            .checked_add(count)
            .ok_or("sample count overflow")?;
        self.nanos = self
            .nanos
            .checked_add(nanos)
            .ok_or("sample duration overflow")?;
        let mut frames = kernel
            .iter()
            .copied()
            .map(Frame::Kernel)
            .chain(user.iter().copied().map(Frame::User))
            .peekable();
        let mut location_id = Vec::new();
        for frame in frames.by_ref().take(MAX_STACK_DEPTH) {
            location_id.push(self.location(frame)?);
        }
        if frames.peek().is_some() {
            self.truncated_stacks += 1;
        }
        if location_id.is_empty() {
            self.missing_stacks += 1;
            location_id.push(self.location(Frame::Unavailable)?);
        }
        let mut label = [
            ("pid", thread.pid),
            ("tid", thread.tid),
            ("host_pid", thread.host_pid),
            ("host_tid", thread.host_tid),
        ]
        .map(|(key, num)| Label {
            key: self.string(key),
            num: i64::from(num),
            ..Default::default()
        })
        .to_vec();
        label.push(Label {
            key: self.string("thread_name"),
            str: self.string(thread.name),
            ..Default::default()
        });
        if let Some((_, state)) = blocked {
            label.push(Label {
                key: self.string("thread_state"),
                str: self.string(state),
                ..Default::default()
            });
        }
        self.profile.sample.push(Sample {
            location_id,
            value: vec![i64::try_from(count)?, i64::try_from(nanos)?],
            label,
        });
        Ok(())
    }

    pub(super) fn finish(
        mut self,
        elapsed_ns: u128,
        kernel_incomplete: bool,
        cancelled: &AtomicBool,
        peer: Option<BorrowedFd<'_>>,
    ) -> Result<(), Error> {
        if self.count == 0 {
            return Err("no recorded stack samples to export".into());
        }
        if let Some(images) = &self.images
            && let Some((_, &index)) = self
                .mappings
                .iter()
                .find(|(area, _)| images.is_main(**area))
        {
            // pprof consumers treat the first mapping as the main binary.
            self.profile.mapping[..=index].rotate_right(1);
        }
        self.profile.duration_nanos = i64::try_from(elapsed_ns)?;
        let incomplete = kernel_incomplete || self.missing_stacks > 0 || self.truncated_stacks > 0;
        if incomplete {
            let index = self.string("Capture is incomplete. See the collector summary on stderr.");
            self.profile.comment.push(index);
        }
        if self.profile.encoded_len() > MAX_PROFILE_BYTES {
            return Err("capture exceeds the 1 MiB pprof byte budget".into());
        }
        let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
        gzip.write_all(&self.profile.encode_to_vec())?;
        let bytes = gzip.finish()?;
        if bytes.len() > MAX_PROFILE_BYTES {
            return Err("compressed capture exceeds the 1 MiB pprof byte budget".into());
        }
        check_capture_active(cancelled, peer)?;
        let uid = rustix::process::getuid().as_raw();
        let cap_eff = capability_bits()?;
        let mut output = io::stdout().lock();
        output.write_all(&bytes)?;
        output.flush()?;
        eprintln!(
            "{}",
            json!({
                "event": "pprof_written", "samples": self.count, "sample_nanos": self.nanos,
                "rows": self.profile.sample.len(), "missing_stack_rows": self.missing_stacks,
                "truncated_stack_rows": self.truncated_stacks, "incomplete": incomplete,
                "resolved_functions": self.functions.len(),
                "collector_uid": uid, "collector_cap_eff": cap_eff,
            })
        );
        Ok(())
    }
}
