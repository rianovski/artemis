//! pprof profiles and Pyroscope's push request (`push.v1.PusherService/Push`),
//! the messages today's `pyroscope.write` sends.

use prost::Message;
use std::collections::HashMap;

#[derive(Clone, PartialEq, Message)]
pub struct ValueType {
    #[prost(int64, tag = "1")]
    pub r#type: i64,
    #[prost(int64, tag = "2")]
    pub unit: i64,
}

#[derive(Clone, PartialEq, Message)]
pub struct Sample {
    #[prost(uint64, repeated, tag = "1")]
    pub location_id: Vec<u64>,
    #[prost(int64, repeated, tag = "2")]
    pub value: Vec<i64>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Line {
    #[prost(uint64, tag = "1")]
    pub function_id: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct Location {
    #[prost(uint64, tag = "1")]
    pub id: u64,
    #[prost(message, repeated, tag = "4")]
    pub line: Vec<Line>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Function {
    #[prost(uint64, tag = "1")]
    pub id: u64,
    #[prost(int64, tag = "2")]
    pub name: i64,
    #[prost(int64, tag = "3")]
    pub system_name: i64,
}

#[derive(Clone, PartialEq, Message)]
pub struct Profile {
    #[prost(message, repeated, tag = "1")]
    pub sample_type: Vec<ValueType>,
    #[prost(message, repeated, tag = "2")]
    pub sample: Vec<Sample>,
    #[prost(message, repeated, tag = "4")]
    pub location: Vec<Location>,
    #[prost(message, repeated, tag = "5")]
    pub function: Vec<Function>,
    #[prost(string, repeated, tag = "6")]
    pub string_table: Vec<String>,
    #[prost(int64, tag = "9")]
    pub time_nanos: i64,
    #[prost(int64, tag = "10")]
    pub duration_nanos: i64,
    #[prost(message, optional, tag = "11")]
    pub period_type: Option<ValueType>,
    #[prost(int64, tag = "12")]
    pub period: i64,
}

#[derive(Clone, PartialEq, Message)]
pub struct LabelPair {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub value: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct RawSample {
    #[prost(bytes = "vec", tag = "1")]
    pub raw_profile: Vec<u8>,
    #[prost(string, tag = "2")]
    pub id: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct RawProfileSeries {
    #[prost(message, repeated, tag = "1")]
    pub labels: Vec<LabelPair>,
    #[prost(message, repeated, tag = "2")]
    pub samples: Vec<RawSample>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PushRequest {
    #[prost(message, repeated, tag = "1")]
    pub series: Vec<RawProfileSeries>,
}

/// Builds one CPU profile: stacks of names (leaf first) and sample counts.
pub struct Builder {
    p: Profile,
    strings: HashMap<String, i64>,
    functions: HashMap<i64, u64>,
}

impl Builder {
    /// `period`: nanoseconds one sample stands for.
    pub fn new(time_nanos: i64, duration_nanos: i64, period: i64) -> Builder {
        let mut b = Builder {
            p: Profile {
                time_nanos,
                duration_nanos,
                period,
                ..Default::default()
            },
            strings: HashMap::new(),
            functions: HashMap::new(),
        };
        b.string("");
        let (cpu, ns) = (b.string("cpu"), b.string("nanoseconds"));
        b.p.sample_type.push(ValueType {
            r#type: cpu,
            unit: ns,
        });
        b.p.period_type = Some(ValueType {
            r#type: cpu,
            unit: ns,
        });
        b
    }

    fn string(&mut self, s: &str) -> i64 {
        if let Some(i) = self.strings.get(s) {
            return *i;
        }
        let i = self.p.string_table.len() as i64;
        self.p.string_table.push(s.to_string());
        self.strings.insert(s.to_string(), i);
        i
    }

    /// One location per function name: today's profiles carry names only.
    fn location(&mut self, name: &str) -> u64 {
        let s = self.string(name);
        if let Some(id) = self.functions.get(&s) {
            return *id;
        }
        let id = self.p.function.len() as u64 + 1;
        let shown = match demangled(name) {
            Some(d) => self.string(&d),
            None => s,
        };
        self.p.function.push(Function {
            id,
            name: shown,
            system_name: s,
        });
        self.p.location.push(Location {
            id,
            line: vec![Line { function_id: id }],
        });
        self.functions.insert(s, id);
        id
    }

    pub fn add<'a>(&mut self, stack: impl IntoIterator<Item = &'a str>, count: u64) {
        let location_id = stack.into_iter().map(|n| self.location(n)).collect();
        let value = vec![count as i64 * self.p.period];
        self.p.sample.push(Sample { location_id, value });
    }

    pub fn is_empty(&self) -> bool {
        self.p.sample.is_empty()
    }

    pub fn encode(self) -> Vec<u8> {
        self.p.encode_to_vec()
    }
}

/// A Rust symbol (legacy `_ZN…17h<hash>E` or v0 `_R…`) as the source names
/// it, without the hash. Anything else, C++ included, keeps its own name.
fn demangled(name: &str) -> Option<String> {
    if !(name.starts_with("_R") || name.starts_with("_ZN")) {
        return None;
    }
    rustc_demangle::try_demangle(name)
        .ok()
        .map(|d| format!("{d:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_symbols_are_demangled_and_others_kept() {
        assert_eq!(
            demangled("_ZN14artemis_sensor8profiler5Batch6encode17h0123456789abcdefE").as_deref(),
            Some("artemis_sensor::profiler::Batch::encode")
        );
        assert_eq!(
            demangled("_RNvMNtCs1234_14artemis_sensor8profilerNtB2_5Batch6encode").as_deref(),
            Some("<artemis_sensor::profiler::Batch>::encode")
        );
        assert_eq!(demangled("_ZN2v88internal4Heap14CollectGarbageEv"), None);
        assert_eq!(demangled("runtime.mallocgc"), None);
        assert_eq!(demangled("do_syscall_64"), None);
    }

    #[test]
    fn a_profile_shares_functions_between_stacks() {
        let mut b = Builder::new(1, 15_000_000_000, 1_000_000_000 / 19);
        b.add(["leaf", "main"], 3);
        b.add(["other", "main"], 1);
        let p = Profile::decode(b.encode().as_slice()).unwrap();
        assert_eq!(p.function.len(), 3);
        assert_eq!(p.sample.len(), 2);
        assert_eq!(p.sample[0].value, vec![3 * (1_000_000_000 / 19)]);
        assert_eq!(p.sample[0].location_id[1], p.sample[1].location_id[1]);
        let names: Vec<_> = p
            .function
            .iter()
            .map(|f| p.string_table[f.name as usize].as_str())
            .collect();
        assert_eq!(names, ["leaf", "main", "other"]);
        assert_eq!(p.string_table[p.sample_type[0].r#type as usize], "cpu");
    }
}
