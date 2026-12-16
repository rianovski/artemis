//! Bounded, private flat source-map storage. Endpoint authentication lives in
//! the private service router; native formats, retention and GC are unsupported. No source/file/URL is
//! fetched, and source contents/root fields are never persisted.
//!
//! Mapping coordinates are zero-based UTF-16 columns, following ECMA-426:
//! https://tc39.es/ecma426/2024/ . Lookup returns the preceding segment on the
//! same generated line; it never invents a linear original-column offset.

pub use crate::model::ErrorFrame as SymbolFrame;
use crate::model::{
    MAX_ERROR_FRAMES, Platform, Scope, SessionView, symbol_identifier as identifier,
};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{
    Deserialize, Serialize,
    de::{self, DeserializeOwned, IgnoredAny, SeqAccess, Visitor},
};
use sha2::{Digest, Sha256};
use std::{
    fmt,
    fs::{self, File},
    path::Path,
};

const ROWS: TableDefinition<&str, &[u8]> = TableDefinition::new("rum_symbols_v1");
const MAX_UPLOAD: usize = 4 * 1024 * 1024;
const MAX_SOURCES: usize = 10_000;
const MAX_NAMES: usize = 20_000;
const MAX_SEGMENTS: usize = 100_000;
const MAX_LINES: usize = 100_000;
const MAX_LABEL: usize = 512;
const MAX_NAME: usize = 256;
const CACHE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SymbolLimits {
    pub max_upload_bytes: usize,
    pub max_sources: usize,
    pub max_names: usize,
    pub max_segments: usize,
    pub max_generated_lines: usize,
    pub max_coordinate: u32,
    pub max_artifacts_per_project: u64,
    pub max_project_bytes: u64,
    pub max_artifacts: u64,
    pub max_store_bytes: u64,
}
impl Default for SymbolLimits {
    fn default() -> Self {
        Self {
            max_upload_bytes: MAX_UPLOAD,
            max_sources: MAX_SOURCES,
            max_names: MAX_NAMES,
            max_segments: MAX_SEGMENTS,
            max_generated_lines: MAX_LINES,
            max_coordinate: 16_777_215,
            max_artifacts_per_project: 1024,
            max_project_bytes: 256 * 1024 * 1024,
            max_artifacts: 4096,
            max_store_bytes: 1024 * 1024 * 1024,
        }
    }
}
impl SymbolLimits {
    pub(crate) fn validate(&self) -> Result<()> {
        if !(1..=MAX_UPLOAD).contains(&self.max_upload_bytes)
            || !(1..=MAX_SOURCES).contains(&self.max_sources)
            || self.max_names > MAX_NAMES
            || !(1..=MAX_SEGMENTS).contains(&self.max_segments)
            || !(1..=MAX_LINES).contains(&self.max_generated_lines)
            || self.max_coordinate == 0
            || self.max_coordinate > i32::MAX as u32
            || self.max_artifacts_per_project == 0
            || self.max_artifacts_per_project > 1024
            || self.max_artifacts_per_project > self.max_artifacts
            || self.max_artifacts > 4096
            || self.max_project_bytes == 0
            || self.max_project_bytes > 256 * 1024 * 1024
            || self.max_project_bytes > self.max_store_bytes
            || self.max_store_bytes > 1024 * 1024 * 1024
        {
            return Err(SymbolError::Invalid("symbol limits"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactBinding {
    pub platform: Platform,
    pub application: String,
    pub release: String,
    pub build_id: String,
    /// Explicit CI/debug identifier. No filename or basename fallback exists.
    pub artifact_id: String,
    pub architecture: Option<String>,
}
impl ArtifactBinding {
    fn validate(&self) -> Result<()> {
        if !matches!(self.platform, Platform::Web | Platform::ReactNative) {
            return Err(SymbolError::Unsupported);
        }
        if [&self.application, &self.release, &self.build_id]
            .iter()
            .any(|v| !text(v, 128))
            || !identifier(&self.artifact_id, 128)
            || self
                .architecture
                .as_ref()
                .is_some_and(|v| !identifier(v, 64))
        {
            return Err(SymbolError::Invalid("artifact binding"));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SymbolArtifact {
    pub binding: ArtifactBinding,
    pub sha256: String,
    pub sources: u32,
    pub names: u32,
    pub segments: u32,
    pub generated_lines: u32,
    /// Encoded artifact/index rows; database allocation and usage counters excluded.
    pub logical_bytes: u64,
}
#[derive(Debug, Serialize)]
pub struct SymbolUpload {
    pub artifact: SymbolArtifact,
    pub duplicate: bool,
}
#[derive(Clone, Debug)]
pub struct ErrorPosition {
    pub stream_id: String,
    pub epoch: u64,
    pub sequence: u64,
    pub event_id: String,
}
#[derive(Debug, Serialize)]
pub struct ErrorSymbolication {
    pub event_id: String,
    pub format: Option<&'static str>,
    pub frame_metadata: &'static str,
    pub frames: Vec<SymbolLookup>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnresolvedReason {
    ArtifactMissing,
    NoSegmentOnLine,
    UnmappedSegment,
    SourceUnavailable,
    FrameMetadataMissing,
    PositionOutOfBounds,
    UnsupportedPlatform,
}

#[derive(Clone, Debug)]
pub struct SymbolFrameSet {
    frames: Vec<SymbolFrame>,
}
impl SymbolFrameSet {
    pub fn new(frames: Vec<SymbolFrame>) -> Result<Self> {
        if frames.len() > MAX_ERROR_FRAMES {
            return Err(SymbolError::Invalid("error frame count"));
        }
        for frame in &frames {
            if frame
                .artifact_id
                .as_ref()
                .is_some_and(|id| !identifier(id, 128))
                || frame
                    .architecture
                    .as_ref()
                    .is_some_and(|value| !identifier(value, 64))
            {
                return Err(SymbolError::Invalid("error frame identity"));
            }
        }
        Ok(Self { frames })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MappingMatch {
    Exact,
    GreatestLowerBound,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SymbolLookup {
    Resolved {
        artifact_sha256: String,
        source_index: u32,
        source_label: String,
        original_line: u32,
        original_column: u32,
        name: Option<String>,
        mapping_match: MappingMatch,
    },
    Unresolved {
        reason: UnresolvedReason,
    },
}
#[derive(Debug, thiserror::Error)]
pub enum SymbolError {
    #[error("invalid symbol artifact: {0}")]
    Invalid(&'static str),
    #[error("source-map format or platform unsupported")]
    Unsupported,
    #[error("artifact identity already binds another digest")]
    Conflict,
    #[error("symbol storage quota exceeded")]
    Quota,
    #[error("symbol storage unavailable")]
    Storage,
}
pub type Result<T> = std::result::Result<T, SymbolError>;
fn storage<E>(_: E) -> SymbolError {
    SymbolError::Storage
}
fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(storage)
}
fn decode<T: DeserializeOwned>(value: &[u8]) -> Result<T> {
    serde_json::from_slice(value).map_err(storage)
}
fn text(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn scope_prefix(scope: &Scope) -> Result<String> {
    scope.validate().map_err(SymbolError::Invalid)?;
    Ok(format!(
        "{}:{}:",
        hex(scope.tenant.as_bytes()),
        hex(scope.project.as_bytes())
    ))
}
fn artifact_prefix(scope: &Scope, binding: &ArtifactBinding) -> Result<String> {
    let prefix = scope_prefix(scope)?;
    binding.validate()?;
    let mut digest = Sha256::new();
    digest.update(b"artemis.rum.symbol.binding.v1\0");
    let platform = match binding.platform {
        Platform::Web => "web",
        Platform::ReactNative => "react_native",
        _ => return Err(SymbolError::Unsupported),
    };
    for value in [
        platform,
        &binding.application,
        &binding.release,
        &binding.build_id,
        &binding.artifact_id,
    ] {
        digest.update((value.len() as u64).to_be_bytes());
        digest.update(value.as_bytes());
    }
    if let Some(value) = &binding.architecture {
        digest.update([1]);
        digest.update((value.len() as u64).to_be_bytes());
        digest.update(value.as_bytes());
    } else {
        digest.update([0]);
    }
    Ok(format!("{prefix}{}:", hex(&digest.finalize())))
}

struct BoundedList<T, const N: usize>(Vec<T>);
impl<'de, T: Deserialize<'de>, const N: usize> Deserialize<'de> for BoundedList<T, N> {
    fn deserialize<D: de::Deserializer<'de>>(decoder: D) -> std::result::Result<Self, D::Error> {
        struct ListVisitor<T, const N: usize>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>, const N: usize> Visitor<'de> for ListVisitor<T, N> {
            type Value = BoundedList<T, N>;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "an array with at most {N} entries")
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut sequence: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(value) = sequence.next_element()? {
                    if values.len() == N {
                        return Err(de::Error::custom("source-map array limit"));
                    }
                    values.push(value);
                }
                Ok(BoundedList(values))
            }
        }
        decoder.deserialize_seq(ListVisitor::<T, N>(std::marker::PhantomData))
    }
}
impl<T, const N: usize> Default for BoundedList<T, N> {
    fn default() -> Self {
        Self(Vec::new())
    }
}
#[derive(Deserialize)]
struct SourceMap {
    version: u32,
    sources: BoundedList<Option<String>, MAX_SOURCES>,
    #[serde(default)]
    names: BoundedList<String, MAX_NAMES>,
    mappings: String,
    #[serde(default)]
    sections: Option<IgnoredAny>,
    #[serde(default, rename = "sourcesContent")]
    _sources_content: IgnoredAny,
    #[serde(default, rename = "sourceRoot")]
    _source_root: IgnoredAny,
    #[serde(default, rename = "file")]
    _file: IgnoredAny,
}

fn source_label(raw: &str, index: usize) -> Result<String> {
    if raw.len() > 4096 {
        return Err(SymbolError::Invalid("source label limit"));
    }
    let stripped = raw.split(['?', '#']).next().unwrap_or("");
    let cleaned: String = stripped
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == '\\' { '/' } else { c })
        .collect();
    let drive = cleaned.as_bytes().get(1) == Some(&b':')
        && cleaned
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic);
    let machine_path = cleaned.starts_with('/') || drive;
    let path = if machine_path {
        cleaned.rsplit('/').next().unwrap_or("").to_owned()
    } else if let Ok(url) = url::Url::parse(&cleaned) {
        match url.scheme() {
            "file" => url.path().rsplit('/').next().unwrap_or("").to_owned(),
            "http" | "https" | "webpack" | "webpack-internal" | "ng" | "vite" => {
                url.path().rsplit('/').next().unwrap_or("").to_owned()
            }
            _ => String::new(),
        }
    } else if cleaned.contains(':') {
        String::new()
    } else {
        cleaned
    };
    let mut components = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => (),
            ".." => {
                components.pop();
            }
            value => components.push(value),
        }
    }
    let normalized = components.join("/");
    let mut result = String::new();
    for character in normalized.chars() {
        if result.len() + character.len_utf8() > MAX_LABEL {
            break;
        }
        result.push(character);
    }
    if result.is_empty() {
        result = format!("source-{index}");
    }
    Ok(result)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Segment {
    source: Option<u32>,
    original_line: u32,
    original_column: u32,
    name: Option<u32>,
}
fn base64(byte: u8) -> Result<u32> {
    Ok(match byte {
        b'A'..=b'Z' => (byte - b'A') as u32,
        b'a'..=b'z' => (byte - b'a' + 26) as u32,
        b'0'..=b'9' => (byte - b'0' + 52) as u32,
        b'+' => 62,
        b'/' => 63,
        _ => return Err(SymbolError::Invalid("base64 VLQ character")),
    })
}
fn vlq(bytes: &[u8], position: &mut usize) -> Result<i64> {
    let mut value = 0u32;
    let mut shift = 0u32;
    loop {
        let byte = *bytes
            .get(*position)
            .ok_or(SymbolError::Invalid("truncated VLQ"))?;
        *position += 1;
        let digit = base64(byte)?;
        let payload = digit & 31;
        if shift >= 32 || payload > (u32::MAX >> shift) {
            return Err(SymbolError::Invalid("VLQ overflow"));
        }
        value |= payload << shift;
        if digit & 32 == 0 {
            break;
        }
        shift += 5;
    }
    let magnitude = (value >> 1) as i64;
    if value & 1 == 0 {
        Ok(magnitude)
    } else if magnitude == 0 {
        Ok(i32::MIN as i64)
    } else {
        Ok(-magnitude)
    }
}
fn coordinate(previous: i64, delta: i64, max: u32) -> Result<i64> {
    let value = previous
        .checked_add(delta)
        .ok_or(SymbolError::Invalid("mapping coordinate overflow"))?;
    if value < 0 || value > max as i64 {
        return Err(SymbolError::Invalid("mapping coordinate bounds"));
    }
    Ok(value)
}
fn mappings<F>(map: &SourceMap, limits: &SymbolLimits, mut publish: F) -> Result<(u32, u32)>
where
    F: FnMut(u32, u32, Segment) -> Result<()>,
{
    let mut source = 0i64;
    let mut original_line = 0i64;
    let mut original_column = 0i64;
    let mut name = 0i64;
    let mut count = 0usize;
    let mut line_count = 0;
    for (line, group) in map.mappings.split(';').enumerate() {
        if line >= limits.max_generated_lines {
            return Err(SymbolError::Invalid("generated line limit"));
        }
        line_count = line as u32 + 1;
        let mut generated_column = 0i64;
        if group.is_empty() {
            continue;
        }
        for raw in group.split(',') {
            if count == limits.max_segments || raw.is_empty() {
                return Err(SymbolError::Invalid("segment limit or empty segment"));
            }
            let mut fields = [0i64; 5];
            let mut length = 0;
            let mut position = 0;
            while position < raw.len() {
                if length == 5 {
                    return Err(SymbolError::Invalid("mapping segment fields"));
                }
                fields[length] = vlq(raw.as_bytes(), &mut position)?;
                length += 1;
            }
            if ![1, 4, 5].contains(&length) {
                return Err(SymbolError::Invalid("mapping segment fields"));
            }
            generated_column = coordinate(generated_column, fields[0], limits.max_coordinate)?;
            let mut segment = Segment {
                source: None,
                original_line: 0,
                original_column: 0,
                name: None,
            };
            if length >= 4 {
                source = coordinate(source, fields[1], u32::MAX)?;
                if source >= map.sources.0.len() as i64 {
                    return Err(SymbolError::Invalid("source index"));
                }
                original_line = coordinate(original_line, fields[2], limits.max_coordinate)?;
                original_column = coordinate(original_column, fields[3], limits.max_coordinate)?;
                segment.source = Some(source as u32);
                segment.original_line = original_line as u32;
                segment.original_column = original_column as u32;
                if length == 5 {
                    name = coordinate(name, fields[4], u32::MAX)?;
                    if name >= map.names.0.len() as i64 {
                        return Err(SymbolError::Invalid("name index"));
                    }
                    segment.name = Some(name as u32);
                }
            }
            publish(line as u32, generated_column as u32, segment)?;
            count += 1;
        }
    }
    Ok((count as u32, line_count))
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Usage {
    artifacts: u64,
    bytes: u64,
}
pub struct SymbolStore {
    db: Database,
    limits: SymbolLimits,
}
impl SymbolStore {
    /// Caller must authorize and load the session and frames from the same
    /// stored error. This helper cannot establish event/session membership.
    /// The HTTP resolver loads typed Event frames under the engine erasure gate.
    pub fn resolve_frames(
        &self,
        session: &SessionView,
        frames: &SymbolFrameSet,
    ) -> Result<Vec<SymbolLookup>> {
        session.scope.validate().map_err(SymbolError::Invalid)?;
        session.start.validate().map_err(SymbolError::Invalid)?;
        let mut resolved = Vec::with_capacity(frames.frames.len());
        for frame in &frames.frames {
            let unresolved = |reason| SymbolLookup::Unresolved { reason };
            if !matches!(
                session.start.platform,
                Platform::Web | Platform::ReactNative
            ) {
                resolved.push(unresolved(UnresolvedReason::UnsupportedPlatform));
                continue;
            }
            let (Some(artifact_id), Some(line), Some(column)) = (
                &frame.artifact_id,
                frame.generated_line,
                frame.generated_column,
            ) else {
                resolved.push(unresolved(UnresolvedReason::FrameMetadataMissing));
                continue;
            };
            if line as usize >= self.limits.max_generated_lines
                || column > self.limits.max_coordinate
            {
                resolved.push(unresolved(UnresolvedReason::PositionOutOfBounds));
                continue;
            }
            resolved.push(self.lookup(
                &session.scope,
                &ArtifactBinding {
                    platform: session.start.platform,
                    application: session.start.application.clone(),
                    release: session.start.release.clone(),
                    build_id: session.start.build_id.clone(),
                    artifact_id: artifact_id.clone(),
                    architecture: frame.architecture.clone(),
                },
                line,
                column,
            )?);
        }
        Ok(resolved)
    }

    pub fn open(path: &Path, limits: SymbolLimits) -> Result<Self> {
        limits.validate()?;
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        let created = match builder.create(path) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(error) => return Err(storage(error)),
        };
        #[cfg(unix)]
        let directory: File = rustix::fs::open(
            path,
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(storage)?
        .into();
        #[cfg(not(unix))]
        let directory = {
            if fs::symlink_metadata(path)
                .map_err(storage)?
                .file_type()
                .is_symlink()
            {
                return Err(SymbolError::Invalid("symbol directory type"));
            }
            File::open(path).map_err(storage)?
        };
        let metadata = directory.metadata().map_err(storage)?;
        if !metadata.is_dir() {
            return Err(SymbolError::Invalid("symbol directory type"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if metadata.permissions().mode() & 0o077 != 0
                || metadata.uid() != rustix::process::geteuid().as_raw()
            {
                return Err(SymbolError::Invalid("symbol directory permissions"));
            }
        }
        #[cfg(unix)]
        let file: File = rustix::fs::openat(
            &directory,
            "symbols.redb",
            rustix::fs::OFlags::RDWR
                | rustix::fs::OFlags::CREATE
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::NONBLOCK
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )
        .map_err(storage)?
        .into();
        #[cfg(not(unix))]
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.join("symbols.redb"))
            .map_err(storage)?;
        let metadata = file.metadata().map_err(storage)?;
        if !metadata.is_file() {
            return Err(SymbolError::Invalid("symbol database type"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if metadata.permissions().mode() & 0o077 != 0
                || metadata.uid() != rustix::process::geteuid().as_raw()
                || metadata.nlink() != 1
            {
                return Err(SymbolError::Invalid("symbol database permissions"));
            }
        }
        let db = Database::builder()
            .set_cache_size(CACHE_BYTES)
            .create_with_backend(redb::backends::FileBackend::new(file).map_err(storage)?)
            .map_err(storage)?;
        let tx = db.begin_write().map_err(storage)?;
        {
            let mut table = tx.open_table(ROWS).map_err(storage)?;
            let marker = table
                .get("_format")
                .map_err(storage)?
                .map(|value| value.value().to_vec());
            match marker.as_deref() {
                Some(b"flat_v3.1") => (),
                Some(_) => return Err(SymbolError::Unsupported),
                None => {
                    table
                        .insert("_format", b"flat_v3.1".as_slice())
                        .map_err(storage)?;
                }
            }
        }
        tx.commit().map_err(storage)?;
        directory.sync_all().map_err(storage)?;
        if created {
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            File::open(parent)
                .and_then(|parent| parent.sync_all())
                .map_err(storage)?;
        }
        Ok(Self { db, limits })
    }
    pub fn artifact(
        &self,
        scope: &Scope,
        binding: &ArtifactBinding,
    ) -> Result<Option<SymbolArtifact>> {
        let prefix = artifact_prefix(scope, binding)?;
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        let item = table
            .get(format!("a:{prefix}").as_str())
            .map_err(storage)?
            .map(|v| decode::<SymbolArtifact>(v.value()))
            .transpose()?;
        if item.as_ref().is_some_and(|v| v.binding != *binding) {
            return Err(SymbolError::Storage);
        }
        Ok(item)
    }
    pub fn upload(
        &self,
        scope: &Scope,
        binding: &ArtifactBinding,
        body: &[u8],
    ) -> Result<SymbolUpload> {
        let prefix = artifact_prefix(scope, binding)?;
        if body.len() > self.limits.max_upload_bytes {
            return Err(SymbolError::Invalid("upload byte limit"));
        }
        let map: SourceMap = serde_json::from_slice(body)
            .map_err(|_| SymbolError::Invalid("flat source-map JSON"))?;
        if map.version != 3 || map.sections.is_some() {
            return Err(SymbolError::Unsupported);
        }
        if map.sources.0.len() > self.limits.max_sources
            || map.names.0.len() > self.limits.max_names
        {
            return Err(SymbolError::Invalid("source or name count"));
        }
        if map
            .names
            .0
            .iter()
            .any(|name| name.len() > MAX_NAME || name.chars().any(char::is_control))
        {
            return Err(SymbolError::Invalid("private symbol name"));
        }
        let digest = hex(&Sha256::digest(body));
        let tx = self.db.begin_write().map_err(storage)?;
        let artifact;
        {
            let mut table = tx.open_table(ROWS).map_err(storage)?;
            let ak = format!("a:{prefix}");
            if let Some(value) = table.get(ak.as_str()).map_err(storage)? {
                let existing: SymbolArtifact = decode(value.value())?;
                if existing.binding != *binding {
                    return Err(SymbolError::Storage);
                }
                if existing.sha256 != digest {
                    return Err(SymbolError::Conflict);
                }
                return Ok(SymbolUpload {
                    artifact: existing,
                    duplicate: true,
                });
            }
            let project_usage_key = format!("u:{}", scope_prefix(scope)?);
            let mut project_usage: Usage = table
                .get(project_usage_key.as_str())
                .map_err(storage)?
                .map(|v| decode(v.value()))
                .transpose()?
                .unwrap_or_default();
            let mut global_usage: Usage = table
                .get("_usage")
                .map_err(storage)?
                .map(|v| decode(v.value()))
                .transpose()?
                .unwrap_or_default();
            if project_usage.artifacts >= self.limits.max_artifacts_per_project
                || global_usage.artifacts >= self.limits.max_artifacts
            {
                return Err(SymbolError::Quota);
            }
            let remaining = self
                .limits
                .max_project_bytes
                .saturating_sub(project_usage.bytes)
                .min(
                    self.limits
                        .max_store_bytes
                        .saturating_sub(global_usage.bytes),
                );
            let mut charge = 0u64;
            let mut put = |key: String, value: Vec<u8>| -> Result<()> {
                charge = charge
                    .checked_add((key.len() + value.len()) as u64)
                    .ok_or(SymbolError::Quota)?;
                if charge > remaining {
                    return Err(SymbolError::Quota);
                }
                if table.get(key.as_str()).map_err(storage)?.is_some() {
                    return Err(SymbolError::Invalid("duplicate generated position"));
                }
                table
                    .insert(key.as_str(), value.as_slice())
                    .map_err(storage)?;
                Ok(())
            };
            for (index, value) in map.sources.0.iter().enumerate() {
                let label = value
                    .as_ref()
                    .map(|raw| source_label(raw, index))
                    .transpose()?;
                put(format!("s:{prefix}{index:010}"), encode(&label)?)?;
            }
            for (index, value) in map.names.0.iter().enumerate() {
                put(format!("n:{prefix}{index:010}"), encode(value)?)?;
            }
            let (segments, generated_lines) =
                mappings(&map, &self.limits, |line, column, segment| {
                    put(
                        format!("m:{prefix}{line:010}:{column:010}"),
                        encode(&segment)?,
                    )
                })?;
            artifact = SymbolArtifact {
                binding: binding.clone(),
                sha256: digest,
                sources: map.sources.0.len() as u32,
                names: map.names.0.len() as u32,
                segments,
                generated_lines,
                logical_bytes: 0,
            };
            let mut encoded = artifact.clone();
            loop {
                let size = charge
                    .checked_add((ak.len() + encode(&encoded)?.len()) as u64)
                    .ok_or(SymbolError::Quota)?;
                if size > remaining {
                    return Err(SymbolError::Quota);
                }
                if size == encoded.logical_bytes {
                    break;
                }
                encoded.logical_bytes = size;
            }
            table
                .insert(ak.as_str(), encode(&encoded)?.as_slice())
                .map_err(storage)?;
            project_usage.artifacts = project_usage
                .artifacts
                .checked_add(1)
                .ok_or(SymbolError::Quota)?;
            global_usage.artifacts = global_usage
                .artifacts
                .checked_add(1)
                .ok_or(SymbolError::Quota)?;
            project_usage.bytes = project_usage
                .bytes
                .checked_add(encoded.logical_bytes)
                .ok_or(SymbolError::Quota)?;
            global_usage.bytes = global_usage
                .bytes
                .checked_add(encoded.logical_bytes)
                .ok_or(SymbolError::Quota)?;
            table
                .insert(
                    project_usage_key.as_str(),
                    encode(&project_usage)?.as_slice(),
                )
                .map_err(storage)?;
            table
                .insert("_usage", encode(&global_usage)?.as_slice())
                .map_err(storage)?;
        }
        tx.commit().map_err(storage)?;
        Ok(SymbolUpload {
            artifact: self.artifact(scope, binding)?.ok_or(SymbolError::Storage)?,
            duplicate: false,
        })
    }
    pub fn lookup(
        &self,
        scope: &Scope,
        binding: &ArtifactBinding,
        line: u32,
        column: u32,
    ) -> Result<SymbolLookup> {
        let prefix = artifact_prefix(scope, binding)?;
        if line as usize >= self.limits.max_generated_lines || column > self.limits.max_coordinate {
            return Err(SymbolError::Invalid("generated lookup position"));
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        let Some(metadata) = table.get(format!("a:{prefix}").as_str()).map_err(storage)? else {
            return Ok(SymbolLookup::Unresolved {
                reason: UnresolvedReason::ArtifactMissing,
            });
        };
        let artifact: SymbolArtifact = decode(metadata.value())?;
        if artifact.binding != *binding {
            return Err(SymbolError::Storage);
        }
        let start = format!("m:{prefix}{line:010}:");
        let stop = format!("{start}{column:010}");
        let row = table
            .range(start.as_str()..=stop.as_str())
            .map_err(storage)?
            .next_back()
            .transpose()
            .map_err(storage)?;
        let Some((key, bytes)) = row else {
            return Ok(SymbolLookup::Unresolved {
                reason: UnresolvedReason::NoSegmentOnLine,
            });
        };
        let segment: Segment = decode(bytes.value())?;
        let Some(index) = segment.source else {
            return Ok(SymbolLookup::Unresolved {
                reason: UnresolvedReason::UnmappedSegment,
            });
        };
        if index >= artifact.sources {
            return Err(SymbolError::Storage);
        }
        let label: Option<String> = decode(
            table
                .get(format!("s:{prefix}{index:010}").as_str())
                .map_err(storage)?
                .ok_or(SymbolError::Storage)?
                .value(),
        )?;
        let Some(source_label) = label else {
            return Ok(SymbolLookup::Unresolved {
                reason: UnresolvedReason::SourceUnavailable,
            });
        };
        let name = if let Some(name) = segment.name {
            if name >= artifact.names {
                return Err(SymbolError::Storage);
            }
            let name: String = decode(
                table
                    .get(format!("n:{prefix}{name:010}").as_str())
                    .map_err(storage)?
                    .ok_or(SymbolError::Storage)?
                    .value(),
            )?;
            (!name.is_empty()).then_some(name)
        } else {
            None
        };
        Ok(SymbolLookup::Resolved {
            artifact_sha256: artifact.sha256,
            source_index: index,
            source_label,
            original_line: segment.original_line,
            original_column: segment.original_column,
            name,
            mapping_match: if key.value() == stop {
                MappingMatch::Exact
            } else {
                MappingMatch::GreatestLowerBound
            },
        })
    }
}
