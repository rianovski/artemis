use std::{collections::BTreeMap, sync::Arc};

use serde::Serialize;

use crate::pprof::{Location, Mapping, Sample, ValidatedProfile};

/// Frames one merge expands (a 100,000-profile merge of ~500-frame samples).
const MAX_VISITED_FRAMES: usize = 50_000_000;
/// The merged stacks' memory: a pointer and the symbol text per frame, plus
/// the map entry. A flame graph is cut to `maxNodes` afterwards and every
/// response is capped at 16 MiB, so this only bounds the merge. Charging the
/// JSON size (6x the text) refused 30-minute merges of the hub's JVM services
/// (2026-11-30) that Pyroscope answers.
const MAX_OUTPUT_BYTES: usize = 256 << 20;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Frame {
    Symbol {
        name: Arc<str>,
        system_name: Arc<str>,
        file: Arc<str>,
        line: i64,
        column: i64,
    },
    Address {
        module: Arc<str>,
        build_id: Arc<str>,
        address: String,
        relative: bool,
    },
}

impl Frame {
    fn memory_bytes(&self) -> usize {
        let text_bytes = match self {
            Self::Symbol {
                name,
                system_name,
                file,
                ..
            } => name.len() + system_name.len() + file.len(),
            Self::Address {
                module,
                build_id,
                address,
                ..
            } => module.len() + build_id.len() + address.len(),
        };
        16 + text_bytes
    }
}

pub type Stack = Vec<Arc<Frame>>;

#[derive(Default)]
pub struct Stacks {
    pub total: i64,
    pub values: BTreeMap<Stack, i64>,
    visited_frames: usize,
    output_bytes: usize,
}

impl Stacks {
    pub fn add(
        &mut self,
        profile: &ValidatedProfile,
        value_index: usize,
    ) -> Result<(), &'static str> {
        if value_index >= profile.sample_type.len() {
            return Err("unknown pprof sample type");
        }
        let locations = resolve_locations(profile);
        for sample in &profile.sample {
            let value = sample.value[value_index];
            if value == 0 {
                continue;
            }
            self.add_stack(&sample_stack(&locations, sample), value)?;
        }
        Ok(())
    }

    /// Adds `value` to `stack` (root first), within the merge's budgets.
    pub fn add_stack(&mut self, stack: &Stack, value: i64) -> Result<(), &'static str> {
        self.visited_frames += stack.len().max(1);
        if self.visited_frames > MAX_VISITED_FRAMES {
            return Err("profile query exceeds frame visit limit");
        }
        self.total = checked_sum(self.total, value)?;
        if let Some(row) = self.values.get_mut(stack) {
            *row = checked_sum(*row, value)?;
            return Ok(());
        }
        self.output_bytes += 64
            + stack
                .iter()
                .map(|frame| frame.memory_bytes())
                .sum::<usize>();
        if self.output_bytes > MAX_OUTPUT_BYTES {
            return Err("profile query exceeds response budget");
        }
        self.values.insert(stack.clone(), value);
        Ok(())
    }
}

/// Each pprof location's frames, outermost inline frame first: its symbols,
/// or one address frame when it has none.
pub fn resolve_locations(profile: &ValidatedProfile) -> BTreeMap<u64, Vec<Arc<Frame>>> {
    let strings: Vec<Arc<str>> = profile
        .string_table
        .iter()
        .map(|text| Arc::from(text.as_str()))
        .collect();
    let string = |id: i64| strings[id as usize].clone();
    let mappings: BTreeMap<_, _> = profile.mapping.iter().map(|row| (row.id, row)).collect();
    let functions: BTreeMap<_, _> = profile.function.iter().map(|row| (row.id, row)).collect();
    let mut locations = BTreeMap::new();
    for location in &profile.location {
        let mut frames = Vec::with_capacity(location.line.len().max(1));
        for line in location.line.iter().rev() {
            let function = functions[&line.function_id];
            if function.name != 0 || function.system_name != 0 {
                frames.push(Arc::new(Frame::Symbol {
                    name: string(if function.name == 0 {
                        function.system_name
                    } else {
                        function.name
                    }),
                    system_name: string(function.system_name),
                    file: string(function.filename),
                    line: line.line,
                    column: line.column,
                }));
            }
        }
        if frames.is_empty() {
            frames.push(Arc::new(address_frame(
                location,
                mappings.get(&location.mapping_id).copied(),
                string,
            )));
        }
        locations.insert(location.id, frames);
    }
    locations
}

/// A sample's stack, root first.
pub fn sample_stack(locations: &BTreeMap<u64, Vec<Arc<Frame>>>, sample: &Sample) -> Stack {
    let mut stack = Vec::with_capacity(sample.location_id.len());
    for location in sample.location_id.iter().rev() {
        stack.extend(locations[location].iter().cloned());
    }
    stack
}

fn checked_sum(left: i64, right: i64) -> Result<i64, &'static str> {
    left.checked_add(right).ok_or("profile sample sum overflow")
}

fn address_frame(
    location: &Location,
    mapping: Option<&Mapping>,
    string: impl Fn(i64) -> Arc<str>,
) -> Frame {
    let mut relative = None;
    let mut module = 0;
    let mut build_id = 0;
    if let Some(mapping) = mapping {
        module = mapping.filename;
        build_id = mapping.build_id;
        if mapping.memory_limit == 0 || location.address < mapping.memory_limit {
            relative = location
                .address
                .checked_sub(mapping.memory_start)
                .and_then(|offset| offset.checked_add(mapping.file_offset));
        }
    }
    Frame::Address {
        module: string(module),
        build_id: string(build_id),
        address: format!("{:#x}", relative.unwrap_or(location.address)),
        relative: relative.is_some(),
    }
}

#[cfg(test)]
mod tests {
    use prost::Message;

    use super::*;
    use crate::pprof::{Function, Line, Profile, ValueType};

    #[test]
    fn resolves_inline_order_and_merges_relocated_addresses() {
        let mut profile = Profile {
            string_table: [
                "",
                "alloc_space",
                "bytes",
                "inuse_space",
                "app",
                "build-42",
                "outer",
                "inner",
            ]
            .map(String::from)
            .into(),
            sample_type: vec![
                ValueType { r#type: 1, unit: 2 },
                ValueType { r#type: 3, unit: 2 },
            ],
            sample: vec![Sample {
                location_id: vec![2, 1],
                value: vec![10, 3],
                ..Default::default()
            }],
            function: vec![
                Function {
                    id: 1,
                    name: 6,
                    ..Default::default()
                },
                Function {
                    id: 2,
                    name: 7,
                    ..Default::default()
                },
            ],
            location: vec![
                Location {
                    id: 1,
                    line: vec![
                        Line {
                            function_id: 2,
                            ..Default::default()
                        },
                        Line {
                            function_id: 1,
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                Location {
                    id: 2,
                    mapping_id: 1,
                    address: 0x1030,
                    ..Default::default()
                },
            ],
            mapping: vec![Mapping {
                id: 1,
                memory_start: 0x1000,
                memory_limit: 0x2000,
                file_offset: 0x20,
                filename: 4,
                build_id: 5,
                ..Default::default()
            }],
            ..Default::default()
        };
        let (_, first) = Profile::parse(&profile.encode_to_vec()).unwrap();
        profile.mapping[0].memory_start += 0x1000;
        profile.mapping[0].memory_limit += 0x1000;
        profile.location[1].address += 0x1000;
        let (_, second) = Profile::parse(&profile.encode_to_vec()).unwrap();
        let mut allocations = Stacks::default();
        allocations.add(&first, 0).unwrap();
        allocations.add(&second, 0).unwrap();
        assert_eq!(allocations.total, 20);
        assert_eq!(allocations.values.len(), 1);
        let (stack, value) = allocations.values.first_key_value().unwrap();
        assert_eq!(*value, 20);
        assert!(
            matches!(stack[0].as_ref(), Frame::Symbol { name, .. } if name.as_ref() == "outer")
        );
        assert!(
            matches!(stack[1].as_ref(), Frame::Symbol { name, .. } if name.as_ref() == "inner")
        );
        assert!(
            matches!(stack[2].as_ref(), Frame::Address { address, relative: true, .. } if address == "0x50")
        );
        let mut live_heap = Stacks::default();
        live_heap.add(&first, 1).unwrap();
        assert_eq!(live_heap.values[stack], 3);
    }
}
