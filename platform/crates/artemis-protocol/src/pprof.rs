use std::{collections::BTreeSet, ops::Deref};

use prost::{
    Message,
    encoding::{DecodeContext, decode_key, skip_field},
};

// What Artemis' own profiler and agent emit. The store accepts more (below).
pub const MAX_PROFILE_BYTES: usize = 1 << 20;
pub const MAX_STACK_DEPTH: usize = 128;
pub const MAX_LOCATIONS: usize = 8192;

// What `Profile::parse` accepts: Pyroscope 1.18.1's defaults
// (`pkg/validation/limits.go`), so a profile Pyroscope takes is taken here.
/// `validation.max-profile-size-bytes`, of the decoded profile.
pub const MAX_INGEST_PROFILE_BYTES: usize = 4 << 20;
/// `validation.max-profile-stacktrace-depth`: deeper samples are cut, not refused.
pub const MAX_INGEST_STACK_DEPTH: usize = 1000;
/// `validation.max-profile-stacktrace-samples`.
pub const MAX_INGEST_SAMPLES: usize = 16_000;
/// `validation.max-profile-stacktrace-sample-labels`.
pub const MAX_INGEST_SAMPLE_LABELS: usize = 100;
/// `validation.max-profile-symbol-value-length`: longer strings keep their end.
pub const MAX_INGEST_SYMBOL_BYTES: usize = 65_535;
const SAMPLE_TAG: u32 = 2;
const TIME_NANOS_TAG: u32 = 9;

// Wire tags follow google/pprof proto/profile.proto at 4bf881d7.
#[derive(Clone, PartialEq, Message)]
pub struct Profile {
    #[prost(message, repeated, tag = "1")]
    pub sample_type: Vec<ValueType>,
    #[prost(message, repeated, tag = "2")]
    pub sample: Vec<Sample>,
    #[prost(message, repeated, tag = "3")]
    pub mapping: Vec<Mapping>,
    #[prost(message, repeated, tag = "4")]
    pub location: Vec<Location>,
    #[prost(message, repeated, tag = "5")]
    pub function: Vec<Function>,
    #[prost(string, repeated, tag = "6")]
    pub string_table: Vec<String>,
    #[prost(int64, tag = "7")]
    pub drop_frames: i64,
    #[prost(int64, tag = "8")]
    pub keep_frames: i64,
    #[prost(int64, tag = "9")]
    pub time_nanos: i64,
    #[prost(int64, tag = "10")]
    pub duration_nanos: i64,
    #[prost(message, optional, tag = "11")]
    pub period_type: Option<ValueType>,
    #[prost(int64, tag = "12")]
    pub period: i64,
    #[prost(int64, repeated, tag = "13")]
    pub comment: Vec<i64>,
    #[prost(int64, tag = "14")]
    pub default_sample_type: i64,
    #[prost(int64, tag = "15")]
    pub doc_url: i64,
}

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
    #[prost(message, repeated, tag = "3")]
    pub label: Vec<Label>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Label {
    #[prost(int64, tag = "1")]
    pub key: i64,
    #[prost(int64, tag = "2")]
    pub str: i64,
    #[prost(int64, tag = "3")]
    pub num: i64,
    #[prost(int64, tag = "4")]
    pub num_unit: i64,
}

#[derive(Clone, PartialEq, Message)]
pub struct Mapping {
    #[prost(uint64, tag = "1")]
    pub id: u64,
    #[prost(uint64, tag = "2")]
    pub memory_start: u64,
    #[prost(uint64, tag = "3")]
    pub memory_limit: u64,
    #[prost(uint64, tag = "4")]
    pub file_offset: u64,
    #[prost(int64, tag = "5")]
    pub filename: i64,
    #[prost(int64, tag = "6")]
    pub build_id: i64,
    #[prost(bool, tag = "7")]
    pub has_functions: bool,
    #[prost(bool, tag = "8")]
    pub has_filenames: bool,
    #[prost(bool, tag = "9")]
    pub has_line_numbers: bool,
    #[prost(bool, tag = "10")]
    pub has_inline_frames: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct Location {
    #[prost(uint64, tag = "1")]
    pub id: u64,
    #[prost(uint64, tag = "2")]
    pub mapping_id: u64,
    #[prost(uint64, tag = "3")]
    pub address: u64,
    #[prost(message, repeated, tag = "4")]
    pub line: Vec<Line>,
    #[prost(bool, tag = "5")]
    pub is_folded: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct Line {
    #[prost(uint64, tag = "1")]
    pub function_id: u64,
    #[prost(int64, tag = "2")]
    pub line: i64,
    #[prost(int64, tag = "3")]
    pub column: i64,
}

#[derive(Clone, PartialEq, Message)]
pub struct Function {
    #[prost(uint64, tag = "1")]
    pub id: u64,
    #[prost(int64, tag = "2")]
    pub name: i64,
    #[prost(int64, tag = "3")]
    pub system_name: i64,
    #[prost(int64, tag = "4")]
    pub filename: i64,
    #[prost(int64, tag = "5")]
    pub start_line: i64,
}

#[derive(Debug, PartialEq)]
pub struct ValidatedProfile(Profile);

impl Deref for ValidatedProfile {
    type Target = Profile;

    fn deref(&self) -> &Profile {
        &self.0
    }
}

impl Profile {
    /// Decodes (gunzipping if needed) and validates a profile as Pyroscope's
    /// distributor does. Samples deeper than [`MAX_INGEST_STACK_DEPTH`] lose
    /// their leaf-most frames and strings over [`MAX_INGEST_SYMBOL_BYTES`]
    /// keep their end; the returned bytes are then the re-encoded profile,
    /// otherwise the decoded input unchanged (unknown fields included).
    pub fn parse(input: &[u8]) -> Result<(Vec<u8>, ValidatedProfile), &'static str> {
        if input.len() > MAX_INGEST_PROFILE_BYTES {
            return Err("compressed profile exceeds byte limit");
        }
        let encoding = input.starts_with(&[0x1f, 0x8b]).then_some("gzip");
        let mut raw = crate::decompress(input, encoding, MAX_INGEST_PROFILE_BYTES)?;
        check_sample_count(&raw)?;
        let mut profile = Self::decode(raw.as_slice()).map_err(|_| "invalid pprof protobuf")?;
        if profile.truncate()? {
            raw = profile.encode_to_vec();
        }
        profile.validate()?;
        Ok((raw, ValidatedProfile(profile)))
    }

    /// Pyroscope's two cuts (`ValidateProfile`): a sample keeps the last
    /// `MAX_INGEST_STACK_DEPTH` location IDs (`location_id[0]` is the leaf,
    /// so the root side stays), and a string keeps its last
    /// `MAX_INGEST_SYMBOL_BYTES` bytes. Go refuses the profile when that cut
    /// splits a character; so does this. Returns whether anything changed.
    fn truncate(&mut self) -> Result<bool, &'static str> {
        let mut changed = false;
        for sample in &mut self.sample {
            if let Some(cut) = sample.location_id.len().checked_sub(MAX_INGEST_STACK_DEPTH)
                && cut > 0
            {
                sample.location_id.drain(..cut);
                changed = true;
            }
        }
        for text in &mut self.string_table {
            if let Some(cut) = text.len().checked_sub(MAX_INGEST_SYMBOL_BYTES)
                && cut > 0
            {
                if !text.is_char_boundary(cut) {
                    return Err("invalid utf8 string after symbol truncation");
                }
                text.drain(..cut);
                changed = true;
            }
        }
        Ok(changed)
    }

    pub fn string(&self, index: i64) -> Result<&str, &'static str> {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.string_table.get(index))
            .map(String::as_str)
            .ok_or("invalid pprof string index")
    }

    pub fn value_type(&self, value: &ValueType) -> Result<(&str, &str), &'static str> {
        Ok((self.string(value.r#type)?, self.string(value.unit)?))
    }

    fn validate(&self) -> Result<(), &'static str> {
        if !self.string(0)?.is_empty()
            || self.sample_type.is_empty()
            || self.time_nanos < 0
            || self.duration_nanos < 0
            || self.period < 0
        {
            return Err("pprof profile exceeds shape bounds");
        }
        let mut types = BTreeSet::new();
        for value in &self.sample_type {
            let (name, unit) = self.value_type(value)?;
            if name.is_empty() || unit.is_empty() || !types.insert(name) {
                return Err("invalid or duplicate pprof sample type");
            }
        }
        if self.default_sample_type != 0 && !types.contains(self.string(self.default_sample_type)?)
        {
            return Err("unknown default pprof sample type");
        }
        if let Some(period_type) = &self.period_type {
            self.value_type(period_type)?;
        }
        for index in [self.drop_frames, self.keep_frames, self.doc_url]
            .into_iter()
            .chain(self.comment.iter().copied())
        {
            self.string(index)?;
        }
        let mut mappings = BTreeSet::new();
        for mapping in &self.mapping {
            if mapping.id == 0 || !mappings.insert(mapping.id) {
                return Err("invalid or duplicate pprof mapping ID");
            }
            self.string(mapping.filename)?;
            self.string(mapping.build_id)?;
        }
        let mut functions = BTreeSet::new();
        for function in &self.function {
            if function.id == 0 || !functions.insert(function.id) {
                return Err("invalid or duplicate pprof function ID");
            }
            for index in [function.name, function.system_name, function.filename] {
                self.string(index)?;
            }
        }
        let mut locations = BTreeSet::new();
        for location in &self.location {
            if location.id == 0
                || !locations.insert(location.id)
                || (location.mapping_id != 0 && !mappings.contains(&location.mapping_id))
                || location
                    .line
                    .iter()
                    .any(|line| !functions.contains(&line.function_id))
            {
                return Err("invalid pprof location or inline frame");
            }
        }
        for sample in &self.sample {
            // Pyroscope keeps negative values (and so does the merge).
            if sample.value.len() != self.sample_type.len()
                || sample.location_id.len() > MAX_INGEST_STACK_DEPTH
                || !sample.location_id.iter().all(|id| locations.contains(id))
                || sample.label.len() > MAX_INGEST_SAMPLE_LABELS
            {
                return Err("invalid pprof sample");
            }
            for label in &sample.label {
                if self.string(label.key)?.is_empty() {
                    return Err("empty pprof sample label key");
                }
                self.string(label.str)?;
                self.string(label.num_unit)?;
            }
        }
        Ok(())
    }
}

/// Refuses more than `MAX_INGEST_SAMPLES` samples before decoding them.
/// Other tables are bounded by the profile's byte limit only, as in Pyroscope.
/// A profile's `time_nanos` without decoding the rest (gunzipping if
/// needed): what a distributor needs to place it. `None` for an undecodable
/// profile, which the ingester refuses anyway.
pub fn time_nanos(input: &[u8]) -> Option<i64> {
    if input.len() > MAX_INGEST_PROFILE_BYTES {
        return None;
    }
    let encoding = input.starts_with(&[0x1f, 0x8b]).then_some("gzip");
    let raw = crate::decompress(input, encoding, MAX_INGEST_PROFILE_BYTES).ok()?;
    let mut bytes = raw.as_slice();
    let mut time = 0;
    while !bytes.is_empty() {
        let (tag, wire) = decode_key(&mut bytes).ok()?;
        if tag == TIME_NANOS_TAG {
            time = i64::from_le_bytes(
                (prost::encoding::decode_varint(&mut bytes).ok()?).to_le_bytes(),
            );
            continue;
        }
        skip_field(wire, tag, &mut bytes, DecodeContext::default()).ok()?;
    }
    Some(time)
}

fn check_sample_count(mut bytes: &[u8]) -> Result<(), &'static str> {
    let mut samples = 0;
    while !bytes.is_empty() {
        let (tag, wire) = decode_key(&mut bytes).map_err(|_| "invalid pprof protobuf")?;
        if tag == SAMPLE_TAG {
            samples += 1;
            if samples > MAX_INGEST_SAMPLES {
                return Err("pprof profile exceeds sample limit");
            }
        }
        skip_field(wire, tag, &mut bytes, DecodeContext::default())
            .map_err(|_| "invalid pprof protobuf")?;
    }
    Ok(())
}

#[cfg(test)]
mod time_tests {
    use super::*;

    #[test]
    fn time_nanos_reads_plain_and_gzipped_profiles() {
        use std::io::Write;
        let profile = Profile {
            string_table: vec![String::new()],
            time_nanos: 1_796_447_497_123_456_789,
            ..Profile::default()
        };
        let raw = profile.encode_to_vec();
        assert_eq!(time_nanos(&raw), Some(1_796_447_497_123_456_789));
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&raw).unwrap();
        assert_eq!(
            time_nanos(&gz.finish().unwrap()),
            Some(1_796_447_497_123_456_789)
        );
        assert_eq!(time_nanos(&[0xff, 0xff, 0xff]), None);
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::{Compression, write::GzEncoder};

    use super::*;

    fn profile() -> Profile {
        Profile {
            string_table: ["", "cpu", "nanoseconds", "checkout", "main.go"]
                .map(String::from)
                .into(),
            sample_type: vec![ValueType { r#type: 1, unit: 2 }],
            sample: vec![Sample {
                location_id: vec![1],
                value: vec![2_000_000],
                label: vec![],
            }],
            function: vec![Function {
                id: 1,
                name: 3,
                filename: 4,
                ..Default::default()
            }],
            location: vec![Location {
                id: 1,
                line: vec![Line {
                    function_id: 1,
                    line: 14,
                    column: 1,
                }],
                ..Default::default()
            }],
            time_nanos: 1_700_000_000_000_000_000,
            ..Default::default()
        }
    }

    #[test]
    fn parses_plain_and_gzip_and_preserves_unknown_wire_fields() {
        let expected = profile();
        let mut raw = expected.encode_to_vec();
        raw.extend([0xa0, 0x06, 0x05]); // Unknown field 100, varint 5.
        let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
        gzip.write_all(&raw).unwrap();
        let gzip = gzip.finish().unwrap();
        assert_eq!(
            Profile::parse(&raw).unwrap(),
            (raw.clone(), ValidatedProfile(expected.clone()))
        );
        assert_eq!(
            Profile::parse(&gzip).unwrap(),
            (raw, ValidatedProfile(expected))
        );
        assert!(Profile::parse(&gzip[..gzip.len() - 2]).is_err());
    }

    #[test]
    fn rejects_bad_references_and_oversized_tables() {
        let mut profile = profile();
        profile.sample[0].location_id = vec![12];
        assert_eq!(
            Profile::parse(&profile.encode_to_vec()).unwrap_err(),
            "invalid pprof sample"
        );
        // The only table with a row limit is the samples (Pyroscope's 16000).
        profile.sample[0].location_id = vec![1];
        profile
            .sample
            .resize(MAX_INGEST_SAMPLES + 1, profile.sample[0].clone());
        assert_eq!(
            Profile::parse(&profile.encode_to_vec()).unwrap_err(),
            "pprof profile exceeds sample limit"
        );
        profile.sample.truncate(MAX_INGEST_SAMPLES);
        assert!(Profile::parse(&profile.encode_to_vec()).is_ok());
    }

    /// A chain of `depth` locations, leaf first, each its own function.
    fn deep(depth: usize) -> Profile {
        let mut profile = profile();
        profile.string_table.truncate(3);
        profile.function.clear();
        profile.location.clear();
        for id in 1..=depth as u64 {
            profile.string_table.push(format!("frame_{id}"));
            profile.function.push(Function {
                id,
                name: profile.string_table.len() as i64 - 1,
                ..Default::default()
            });
            profile.location.push(Location {
                id,
                line: vec![Line {
                    function_id: id,
                    ..Default::default()
                }],
                ..Default::default()
            });
        }
        profile.sample[0].location_id = (1..=depth as u64).collect();
        profile
    }

    #[test]
    fn deep_stacks_are_cut_like_pyroscope_and_kept_up_to_its_limit() {
        // The hub's deepest stacks (~290 frames) pass untouched.
        let hub = deep(290).encode_to_vec();
        let (raw, parsed) = Profile::parse(&hub).unwrap();
        assert_eq!(raw, hub);
        assert_eq!(parsed.sample[0].location_id.len(), 290);
        // Deeper than 1000: the leaf-most frames go, the root side stays
        // (`LocationId[len-1000:]` in Pyroscope's ValidateProfile).
        let (raw, parsed) = Profile::parse(&deep(1200).encode_to_vec()).unwrap();
        assert_eq!(
            parsed.sample[0].location_id,
            (201..=1200).collect::<Vec<_>>()
        );
        assert_eq!(Profile::decode(raw.as_slice()).unwrap(), parsed.0);
    }

    #[test]
    fn long_symbols_keep_their_end_and_a_split_character_is_refused() {
        let mut profile = profile();
        profile.string_table[3] = format!("{}tail", "x".repeat(MAX_INGEST_SYMBOL_BYTES));
        profile.sample[0].value = vec![-5];
        let (_, parsed) = Profile::parse(&profile.encode_to_vec()).unwrap();
        assert_eq!(parsed.string_table[3].len(), MAX_INGEST_SYMBOL_BYTES);
        assert!(parsed.string_table[3].ends_with("xtail"));
        // Negative values are accepted, as in Pyroscope.
        assert_eq!(parsed.sample[0].value, [-5]);
        profile.string_table[3] = format!("é{}", "x".repeat(MAX_INGEST_SYMBOL_BYTES - 1));
        assert_eq!(
            Profile::parse(&profile.encode_to_vec()).unwrap_err(),
            "invalid utf8 string after symbol truncation"
        );
    }
}
