use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use artemis_config::{
    AgentConfig, ConfigError, FileLogSource, KubernetesLogs, LogFormat, LogLimits, LogsConfig,
    kubernetes_name,
};
use artemis_storage::StorageError;
use opentelemetry_proto::tonic::{
    collector::logs::v1::{ExportLogsServiceRequest, ExportLogsServiceResponse},
    common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value::Value},
    logs::v1::{LogRecord, ResourceLogs, ScopeLogs},
    resource::v1::Resource,
};
use prost::Message;
use tokio::{
    sync::watch,
    task::{JoinError, JoinHandle, JoinSet},
    time::Instant,
};

use crate::{
    log_cri::{Cri, Invalid as InvalidCri},
    log_ebpf,
    log_journal::Journal,
    log_kubernetes::{self, Target},
    log_spool::{LogSpool, Pending, Position},
    log_tail::{Cursor, FileLine, Tail},
    otlp_export::{OtlpExporter, Retry},
    runtime_config::RuntimeConfig,
    telemetry::{
        exporter::{bearer_header, verified_client},
        pipeline::InitError,
    },
};

#[derive(Clone)]
pub struct LogStatus(Arc<Stats>);

struct Stats {
    files_ready: AtomicBool,
    export_healthy: Vec<AtomicBool>,
    file_errors: AtomicU64,
    journal_errors: AtomicU64,
    filtered: AtomicU64,
    invalid: AtomicU64,
    exported: AtomicU64,
    export_dropped: AtomicU64,
    pending: AtomicU64,
    recovered: AtomicU64,
    spool_failures: AtomicU64,
    recovery_gaps: AtomicU64,
    kubernetes_files: AtomicU64,
    kubernetes_deferred_files: AtomicU64,
    kubernetes_discovery_errors: AtomicU64,
    ebpf_capture_failures: AtomicU64,
    ebpf_incomplete_captures: AtomicU64,
}

impl Stats {
    fn new(sources: usize, recovered: u64) -> Self {
        Self {
            files_ready: AtomicBool::new(false),
            export_healthy: (0..sources).map(|_| AtomicBool::new(true)).collect(),
            file_errors: AtomicU64::new(0),
            journal_errors: AtomicU64::new(0),
            filtered: AtomicU64::new(0),
            invalid: AtomicU64::new(0),
            exported: AtomicU64::new(0),
            export_dropped: AtomicU64::new(0),
            pending: AtomicU64::new(recovered),
            recovered: AtomicU64::new(recovered),
            spool_failures: AtomicU64::new(0),
            recovery_gaps: AtomicU64::new(0),
            kubernetes_files: AtomicU64::new(0),
            kubernetes_deferred_files: AtomicU64::new(0),
            kubernetes_discovery_errors: AtomicU64::new(0),
            ebpf_capture_failures: AtomicU64::new(0),
            ebpf_incomplete_captures: AtomicU64::new(0),
        }
    }
}

impl LogStatus {
    pub fn ready(&self) -> bool {
        self.0.files_ready.load(Relaxed)
            && self
                .0
                .export_healthy
                .iter()
                .all(|ready| ready.load(Relaxed))
            && self.0.spool_failures.load(Relaxed) == 0
    }

    pub(crate) fn metrics(&self) -> String {
        let stats = &self.0;
        format!(
            "artemis_log_file_errors_total {}\n\
             artemis_log_journal_errors_total {}\n\
             artemis_log_filtered_records_total {}\n\
             artemis_log_invalid_records_total {}\n\
             artemis_log_exported_records_total {}\n\
             artemis_log_export_dropped_records_total {}\n\
             artemis_log_spool_pending_records {}\n\
             artemis_log_spool_recovered_records_total {}\n\
             artemis_log_spool_failures_total {}\n\
             artemis_log_recovery_gaps_total {}\n\
             artemis_log_kubernetes_files {}\n\
             artemis_log_kubernetes_deferred_files {}\n\
             artemis_log_kubernetes_discovery_errors_total {}\n\
             artemis_log_ebpf_capture_failures_total {}\n\
             artemis_log_ebpf_incomplete_captures_total {}\n",
            stats.file_errors.load(Relaxed),
            stats.journal_errors.load(Relaxed),
            stats.filtered.load(Relaxed),
            stats.invalid.load(Relaxed),
            stats.exported.load(Relaxed),
            stats.export_dropped.load(Relaxed),
            stats.pending.load(Relaxed),
            stats.recovered.load(Relaxed),
            stats.spool_failures.load(Relaxed),
            stats.recovery_gaps.load(Relaxed),
            stats.kubernetes_files.load(Relaxed),
            stats.kubernetes_deferred_files.load(Relaxed),
            stats.kubernetes_discovery_errors.load(Relaxed),
            stats.ebpf_capture_failures.load(Relaxed),
            stats.ebpf_incomplete_captures.load(Relaxed),
        )
    }
}

pub struct LogPipeline {
    pub status: LogStatus,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl LogPipeline {
    pub fn start(config: LogsConfig) -> Result<Self, InitError> {
        let runtime = RuntimeConfig::new(AgentConfig {
            logs: Some(config.clone()),
            ..AgentConfig::default()
        });
        Self::start_config(config, runtime)
    }

    pub fn start_with_runtime(runtime: &RuntimeConfig) -> Result<Option<Self>, InitError> {
        runtime
            .snapshot()
            .logs
            .clone()
            .map(|config| Self::start_config(config, runtime.clone()))
            .transpose()
    }

    fn start_config(config: LogsConfig, runtime: RuntimeConfig) -> Result<Self, InitError> {
        config.validate()?;
        let node_name = config
            .kubernetes
            .as_ref()
            .and_then(|source| source.node_name_env.as_ref())
            .map(|name| {
                std::env::var(name)
                    .ok()
                    .filter(|value| kubernetes_name(value))
                    .ok_or(ConfigError::Logs)
            })
            .transpose()?;
        let exporter = OtlpExporter {
            client: verified_client(2_000, config.exporter_ca_file.as_deref())?,
            endpoint: config.exporter_url.clone(),
            authorization: bearer_header(config.exporter_token_env.as_deref())?,
            retry: Retry {
                attempts: 3,
                backoff_ms: 100,
                max_delay_ms: 1_000,
            },
        };
        let spool = config
            .spool_dir
            .as_ref()
            .map(|dir| {
                LogSpool::open(
                    dir.clone(),
                    &config,
                    exporter.authorization.as_ref(),
                    node_name.as_deref(),
                )
            })
            .transpose()
            .map_err(InitError::LogSpool)?;
        let sources = config.source_slots();
        let recovered = spool.as_ref().map_or(0, |spool| {
            (0..sources)
                .filter_map(|index| spool.get(index)?.pending.as_ref())
                .map(|batch| batch.count)
                .sum()
        });
        let status = LogStatus(Arc::new(Stats::new(sources, recovered)));
        let (stop, receiver) = watch::channel(false);
        let stats = status.0.clone();
        let task = tokio::spawn(async move {
            let mut stop = receiver;
            let mut delivery = BatchExporter {
                exporter,
                stats,
                spool,
                retry_at: vec![None; sources],
            };
            if let Err(error) = run(config, runtime, &mut delivery, &mut stop, node_name).await {
                delivery.stats.spool_failures.fetch_add(1, Relaxed);
                tracing::error!(%error, "log spool write failed, collection stopped");
                if !*stop.borrow() {
                    let _ = stop.changed().await;
                }
            }
        });
        Ok(Self { status, stop, task })
    }

    pub fn begin_shutdown(&self) {
        self.stop.send_replace(true);
    }

    pub async fn wait(&mut self) -> Result<(), JoinError> {
        (&mut self.task).await
    }

    pub fn abort(&self) {
        self.task.abort();
    }
}

impl Drop for LogPipeline {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) fn attribute(key: String, value: Value) -> KeyValue {
    KeyValue {
        key,
        value: Some(AnyValue { value: Some(value) }),
        ..Default::default()
    }
}

fn keep(text: &str, include: Option<&str>, exclude: Option<&str>) -> bool {
    include.is_none_or(|part| text.contains(part))
        && exclude.is_none_or(|part| !text.contains(part))
}

pub(crate) fn record(
    text: String,
    timestamp: u64,
    attributes: Vec<KeyValue>,
) -> Result<LogRecord, ()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ())?;
    let now = u64::try_from(now.as_nanos()).map_err(|_| ())?;
    Ok(LogRecord {
        time_unix_nano: timestamp,
        observed_time_unix_nano: now,
        body: Some(AnyValue {
            value: Some(Value::StringValue(text)),
        }),
        attributes,
        ..Default::default()
    })
}

struct FileInput<'a> {
    path: &'a Path,
    scope: Option<&'a Path>,
    from_beginning: bool,
    format: LogFormat,
    include: Option<&'a str>,
    exclude: Option<&'a str>,
    json_attributes: &'a [String],
}

impl<'a> From<&'a FileLogSource> for FileInput<'a> {
    fn from(source: &'a FileLogSource) -> Self {
        Self {
            path: &source.path,
            scope: None,
            from_beginning: source.from_beginning,
            format: source.format,
            include: source.include.as_deref(),
            exclude: source.exclude.as_deref(),
            json_attributes: &source.json_attributes,
        }
    }
}

fn line_record(
    source: &FileInput<'_>,
    mut text: String,
    timestamp: u64,
    stream: Option<&'static str>,
) -> Result<Option<LogRecord>, ()> {
    if stream.is_none() && text.ends_with('\r') {
        text.pop();
    }
    if !keep(&text, source.include, source.exclude) {
        return Ok(None);
    }
    let mut attributes = Vec::new();
    if let Some(stream) = stream {
        attributes.push(attribute(
            "log.iostream".into(),
            Value::StringValue(stream.into()),
        ));
    }
    if source.format == LogFormat::Json {
        let json: serde_json::Value = serde_json::from_str(&text).map_err(|_| ())?;
        let fields = json.as_object().ok_or(())?;
        for name in source.json_attributes {
            use serde_json::Value as Json;
            let value = match fields.get(name) {
                Some(Json::String(value)) if value.len() <= 256 => {
                    Value::StringValue(value.clone())
                }
                Some(Json::Bool(value)) => Value::BoolValue(*value),
                Some(Json::Number(value)) if value.is_i64() => {
                    Value::IntValue(value.as_i64().ok_or(())?)
                }
                Some(Json::Number(value)) if value.is_f64() => {
                    Value::DoubleValue(value.as_f64().ok_or(())?)
                }
                _ => continue,
            };
            attributes.push(attribute(format!("json.{name}"), value));
        }
    }
    record(text, timestamp, attributes).map(Some)
}

fn request(
    name: &str,
    records: Vec<LogRecord>,
    kubernetes: Option<(&Target, Option<&str>)>,
    scope: &str,
) -> ExportLogsServiceRequest {
    let mut attributes = vec![attribute(
        "service.name".into(),
        Value::StringValue(name.into()),
    )];
    if let Some((target, node_name)) = kubernetes {
        for (key, value) in [
            ("service.namespace", target.namespace.as_str()),
            ("k8s.namespace.name", target.namespace.as_str()),
            ("k8s.pod.name", target.pod.as_str()),
            ("k8s.pod.uid", target.uid.as_str()),
            ("k8s.container.name", target.container.as_str()),
        ]
        .into_iter()
        .chain(node_name.map(|value| ("k8s.node.name", value)))
        {
            attributes.push(attribute(key.into(), Value::StringValue(value.into())));
        }
        attributes.push(attribute(
            "k8s.container.restart_count".into(),
            Value::IntValue(i64::from(target.restart)),
        ));
    }
    ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes,
                ..Default::default()
            }),
            scope_logs: vec![ScopeLogs {
                scope: Some(InstrumentationScope {
                    name: scope.into(),
                    ..Default::default()
                }),
                log_records: records,
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
}

struct BatchExporter {
    exporter: OtlpExporter,
    stats: Arc<Stats>,
    spool: Option<LogSpool>,
    retry_at: Vec<Option<Instant>>,
}

impl BatchExporter {
    fn position(&self, index: usize) -> Option<&Position> {
        Some(&self.spool.as_ref()?.get(index)?.position)
    }

    fn has_pending(&self, index: usize) -> bool {
        self.spool
            .as_ref()
            .and_then(|spool| spool.get(index))
            .is_some_and(|saved| saved.pending.is_some())
    }

    async fn replay(&mut self, index: usize) -> Result<bool, StorageError> {
        let Some(entry) = self.spool.as_ref().and_then(|spool| spool.get(index)) else {
            return Ok(false);
        };
        let Some(pending) = entry.pending.clone() else {
            return Ok(false);
        };
        if self.retry_at[index].is_none_or(|time| Instant::now() >= time) {
            self.export(index, pending, Some(entry.position.clone()))
                .await?;
        }
        Ok(true)
    }

    async fn flush(
        &mut self,
        index: usize,
        name: &str,
        records: Vec<LogRecord>,
        position: Option<Position>,
        kubernetes: Option<(&Target, Option<&str>)>,
    ) -> Result<(), StorageError> {
        let pending = pending(name, records, kubernetes, "artemis.file_logs");
        self.deliver(index, pending, position).await
    }

    async fn deliver(
        &mut self,
        index: usize,
        pending: Option<Pending>,
        position: Option<Position>,
    ) -> Result<(), StorageError> {
        if let Some(position) = &position {
            LogSpool::save(&mut self.spool, index, position.clone(), pending.clone()).await?;
            if let Some(batch) = &pending {
                self.stats.pending.fetch_add(batch.count, Relaxed);
            }
        }
        if let Some(pending) = pending {
            self.export(index, pending, position).await?;
        }
        Ok(())
    }

    async fn export(
        &mut self,
        index: usize,
        pending: Pending,
        position: Option<Position>,
    ) -> Result<(), StorageError> {
        let outcome = self
            .exporter
            .send(pending.body, pending.count, |body| {
                ExportLogsServiceResponse::decode(body)
                    .ok()
                    .map(|response| {
                        response
                            .partial_success
                            .map_or(0, |partial| partial.rejected_log_records)
                    })
            })
            .await;
        self.stats.export_healthy[index].store(outcome.accepted == pending.count, Relaxed);
        if let Some(position) = position {
            if let Some(delay) = outcome.deferred {
                self.retry_at[index] = Some(
                    Instant::now() + delay.clamp(Duration::from_secs(1), Duration::from_secs(300)),
                );
                return Ok(());
            }
            LogSpool::save(&mut self.spool, index, position, None).await?;
            self.retry_at[index] = None;
            self.stats.pending.fetch_sub(pending.count, Relaxed);
        }
        self.stats.exported.fetch_add(outcome.accepted, Relaxed);
        self.stats
            .export_dropped
            .fetch_add(pending.count - outcome.accepted, Relaxed);
        Ok(())
    }
}

fn pending(
    name: &str,
    records: Vec<LogRecord>,
    kubernetes: Option<(&Target, Option<&str>)>,
    scope: &str,
) -> Option<Pending> {
    (!records.is_empty()).then(|| Pending {
        count: records.len() as u64,
        body: request(name, records, kubernetes, scope)
            .encode_to_vec()
            .into(),
    })
}

struct FileReader {
    tail: Tail,
    cri: Cri,
}

impl FileReader {
    fn new(durable: bool, position: Option<(&Cursor, &Cri)>) -> Self {
        let (tail, cri) = match position {
            Some((cursor, cri)) => (Tail::durable(cursor.clone()), cri.clone()),
            None if durable => (Tail::durable(Cursor::default()), Cri::default()),
            None => (Tail::default(), Cri::default()),
        };
        Self { tail, cri }
    }

    async fn read(
        &mut self,
        source: FileInput<'_>,
        limits: &LogLimits,
        stats: &Stats,
        index: usize,
    ) -> io::Result<(Vec<LogRecord>, bool)> {
        let batch = self
            .tail
            .read(
                source.path,
                source.scope,
                source.from_beginning,
                limits.max_line_bytes,
                limits.batch_records,
            )
            .await?;
        if batch.recovery_gap {
            stats.recovery_gaps.fetch_add(1, Relaxed);
            tracing::warn!(
                source_index = index,
                "could not resume file at saved position"
            );
        }
        if batch.read_error {
            stats.file_errors.fetch_add(1, Relaxed);
        }
        let mut records = Vec::new();
        for line in batch.lines {
            let line = match line {
                FileLine::Data(bytes) => match String::from_utf8(bytes) {
                    Ok(line) => line,
                    Err(_) => {
                        stats.invalid.fetch_add(1 + self.cri.clear(), Relaxed);
                        continue;
                    }
                },
                FileLine::Discarded => {
                    stats.invalid.fetch_add(1 + self.cri.clear(), Relaxed);
                    continue;
                }
                FileLine::Truncated => {
                    stats.invalid.fetch_add(self.cri.clear(), Relaxed);
                    continue;
                }
            };
            let (text, timestamp, stream) = if source.format == LogFormat::Cri {
                match self.cri.read(&line, limits.max_line_bytes) {
                    Ok(Some(record)) => (record.text, record.timestamp, Some(record.stream)),
                    Ok(None) => continue,
                    Err(InvalidCri::Header) => {
                        stats.invalid.fetch_add(1 + self.cri.clear(), Relaxed);
                        continue;
                    }
                    Err(InvalidCri::Size) => {
                        stats.invalid.fetch_add(1, Relaxed);
                        continue;
                    }
                }
            } else {
                (line, 0, None)
            };
            match line_record(&source, text, timestamp, stream) {
                Ok(Some(record)) => records.push(record),
                Ok(None) => {
                    stats.filtered.fetch_add(1, Relaxed);
                }
                Err(()) => {
                    stats.invalid.fetch_add(1, Relaxed);
                }
            }
        }
        Ok((records, !batch.read_error))
    }
}

const KUBERNETES_FILES_PER_TICK: usize = 32;

struct KubernetesFile {
    target: Target,
    path: PathBuf,
    reader: FileReader,
    present: bool,
    active: bool,
    healthy: bool,
}

impl KubernetesFile {
    fn new(target: Target, root: &Path, reader: FileReader, present: bool) -> Self {
        let path = target.path(root);
        Self {
            target,
            path,
            reader,
            present,
            active: true,
            healthy: true,
        }
    }

    fn position(&self) -> Position {
        Position::Kubernetes {
            target: self.target.clone(),
            cursor: self.reader.tail.cursor(),
            cri: self.reader.cri.clone(),
        }
    }

    async fn poll(
        &mut self,
        index: usize,
        source: &KubernetesLogs,
        limits: &LogLimits,
        node_name: Option<&str>,
        exporter: &mut BatchExporter,
    ) -> Result<(), StorageError> {
        if exporter.replay(index).await? {
            return Ok(());
        }
        let input = FileInput {
            path: &self.path,
            scope: Some(&source.root),
            from_beginning: source.from_beginning,
            format: LogFormat::Cri,
            include: source.include.as_deref(),
            exclude: source.exclude.as_deref(),
            json_attributes: &[],
        };
        match self
            .reader
            .read(input, limits, &exporter.stats, index)
            .await
        {
            Ok((records, healthy)) => {
                self.healthy = healthy;
                let position = exporter.spool.is_some().then(|| self.position());
                exporter
                    .flush(
                        index,
                        &self.target.container,
                        records,
                        position,
                        Some((&self.target, node_name)),
                    )
                    .await?;
            }
            Err(_) if self.present || self.reader.tail.has_open_file() => {
                self.healthy = false;
                exporter.stats.file_errors.fetch_add(1, Relaxed);
            }
            Err(_) => {}
        }
        if !self.present && !self.reader.tail.has_open_file() && !exporter.has_pending(index) {
            self.active = false;
            self.healthy = true;
            exporter.stats.export_healthy[index].store(true, Relaxed);
        }
        Ok(())
    }
}

struct KubernetesDiscovery {
    slots: Vec<Option<KubernetesFile>>,
    offset: usize,
    next_slot: usize,
    next_scan: Instant,
    scan_healthy: bool,
    node_name: Option<String>,
}

impl KubernetesDiscovery {
    fn new(
        source: &KubernetesLogs,
        offset: usize,
        node_name: Option<String>,
        exporter: &BatchExporter,
    ) -> Self {
        let slots = (offset..offset + source.max_files)
            .map(|index| {
                let Some(Position::Kubernetes {
                    target,
                    cursor,
                    cri,
                }) = exporter.position(index)
                else {
                    return None;
                };
                let reader = FileReader::new(true, Some((cursor, cri)));
                Some(KubernetesFile::new(
                    target.clone(),
                    &source.root,
                    reader,
                    false,
                ))
            })
            .collect();
        Self {
            slots,
            offset,
            next_slot: 0,
            next_scan: Instant::now(),
            scan_healthy: false,
            node_name,
        }
    }

    async fn refresh(
        &mut self,
        source: &KubernetesLogs,
        exporter: &mut BatchExporter,
    ) -> Result<(), StorageError> {
        let tracked = self
            .slots
            .iter()
            .flatten()
            .map(|file| file.target.clone())
            .collect::<BTreeSet<_>>();
        let scanner = source.clone();
        let result = tokio::task::spawn_blocking(move || log_kubernetes::scan(&scanner, &tracked))
            .await
            .map_err(io::Error::other)
            .and_then(std::convert::identity);
        self.next_scan = Instant::now() + Duration::from_millis(source.discovery_interval_ms);
        let scan = match result {
            Ok(scan) => scan,
            Err(error) => {
                self.scan_healthy = false;
                exporter
                    .stats
                    .kubernetes_discovery_errors
                    .fetch_add(1, Relaxed);
                tracing::warn!(%error, "Kubernetes log discovery failed");
                return Ok(());
            }
        };
        for file in self.slots.iter_mut().flatten() {
            file.present = scan.tracked.contains(&file.target);
            file.active |= file.present;
        }
        let mut available = self
            .slots
            .iter_mut()
            .enumerate()
            .filter(|(_, slot)| slot.as_ref().is_none_or(|file| !file.active));
        for target in scan.candidates {
            let Some((slot_number, slot)) = available.next() else {
                break;
            };
            let index = self.offset + slot_number;
            let file = KubernetesFile::new(
                target,
                &source.root,
                FileReader::new(exporter.spool.is_some(), None),
                true,
            );
            // A reused slot must publish its new identity before another slot can
            // be assigned the old path again.
            if exporter.position(index).is_some() {
                LogSpool::save(&mut exporter.spool, index, file.position(), None).await?;
            }
            *slot = Some(file);
        }
        let assigned = self
            .slots
            .iter()
            .flatten()
            .filter(|file| file.present)
            .count();
        let deferred = scan.total.saturating_sub(assigned);
        self.scan_healthy = deferred == 0;
        exporter
            .stats
            .kubernetes_files
            .store(assigned as u64, Relaxed);
        exporter
            .stats
            .kubernetes_deferred_files
            .store(deferred as u64, Relaxed);
        Ok(())
    }

    async fn poll(
        &mut self,
        source: &KubernetesLogs,
        limits: &LogLimits,
        exporter: &mut BatchExporter,
        stop: &watch::Receiver<bool>,
    ) -> Result<bool, StorageError> {
        if Instant::now() >= self.next_scan {
            self.refresh(source, exporter).await?;
        }
        let mut polled = 0;
        for _ in 0..self.slots.len() {
            if *stop.borrow() || polled == KUBERNETES_FILES_PER_TICK {
                break;
            }
            let slot = self.next_slot;
            self.next_slot = (slot + 1) % self.slots.len();
            if let Some(file) = self.slots[slot].as_mut().filter(|file| file.active) {
                file.poll(
                    self.offset + slot,
                    source,
                    limits,
                    self.node_name.as_deref(),
                    exporter,
                )
                .await?;
                polled += 1;
            }
        }
        Ok(self.scan_healthy && self.slots.iter().flatten().all(|file| file.healthy))
    }
}

async fn run(
    config: LogsConfig,
    runtime: RuntimeConfig,
    exporter: &mut BatchExporter,
    stop: &mut watch::Receiver<bool>,
    node_name: Option<String>,
) -> Result<(), StorageError> {
    let mut files: Vec<_> = config
        .file
        .iter()
        .enumerate()
        .map(|(index, _)| {
            let position = match exporter.position(index) {
                Some(Position::File { cursor, cri }) => Some((cursor, cri)),
                _ => None,
            };
            FileReader::new(exporter.spool.is_some(), position)
        })
        .collect();
    let mut journals: Vec<_> = config
        .journal
        .iter()
        .enumerate()
        .map(
            |(index, _)| match exporter.position(config.file.len() + index) {
                Some(Position::Journal(position)) => Journal::durable(position.clone()),
                _ if exporter.spool.is_some() => Journal::durable(None),
                _ => Journal::default(),
            },
        )
        .collect();
    let stats = exporter.stats.clone();
    let mut kubernetes = config.kubernetes.as_ref().map(|source| {
        KubernetesDiscovery::new(
            source,
            config.file.len() + config.journal.len(),
            node_name,
            exporter,
        )
    });
    let ebpf_start = config.ebpf_start_slot();
    let mut captures = JoinSet::new();
    let mut ebpf = vec![(Instant::now(), false, false); config.ebpf.len()];
    let mut ticks = tokio::time::interval(Duration::from_millis(config.limits.poll_interval_ms));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => return Ok(()),
            _ = ticks.tick() => {}
        }
        let snapshot = runtime.snapshot();
        let config = snapshot.logs.as_ref().unwrap_or(&config);
        let mut healthy = true;
        for (index, (source, reader)) in config.file.iter().zip(&mut files).enumerate() {
            if *stop.borrow() {
                return Ok(());
            }
            if exporter.replay(index).await? {
                continue;
            }
            let (records, source_healthy) = match reader
                .read(source.into(), &config.limits, &stats, index)
                .await
            {
                Ok(batch) => batch,
                Err(_) => {
                    stats.file_errors.fetch_add(1, Relaxed);
                    healthy = false;
                    continue;
                }
            };
            healthy &= source_healthy;
            let position = exporter.spool.is_some().then(|| Position::File {
                cursor: reader.tail.cursor(),
                cri: reader.cri.clone(),
            });
            exporter
                .flush(index, &source.name, records, position, None)
                .await?;
        }
        for (index, (source, journal)) in config.journal.iter().zip(&mut journals).enumerate() {
            let index = config.file.len() + index;
            if *stop.borrow() {
                return Ok(());
            }
            if exporter.replay(index).await? {
                continue;
            }
            if exporter.spool.is_some() && !source.from_beginning && journal.position().is_none() {
                let micros = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .and_then(|time| u64::try_from(time.as_micros()).ok())
                    .filter(|micros| *micros > 0)
                    .ok_or(StorageError::Corrupt("journal start time is unavailable"))?;
                let position = crate::log_journal::Position::Since(micros);
                LogSpool::save(
                    &mut exporter.spool,
                    index,
                    Position::Journal(Some(position.clone())),
                    None,
                )
                .await?;
                *journal = Journal::durable(Some(position));
            }
            let batch = match journal
                .read(
                    source,
                    config.limits.max_line_bytes,
                    config.limits.batch_records,
                )
                .await
            {
                Ok(batch) => batch,
                Err(_) => {
                    stats.journal_errors.fetch_add(1, Relaxed);
                    healthy = false;
                    continue;
                }
            };
            if batch.disconnected {
                stats.journal_errors.fetch_add(1, Relaxed);
                healthy = false;
            }
            stats.invalid.fetch_add(batch.discarded, Relaxed);
            let mut records = Vec::new();
            for entry in batch.entries {
                let Some(timestamp) = entry.timestamp_ns() else {
                    stats.invalid.fetch_add(1, Relaxed);
                    continue;
                };
                let Some(message) = entry.message else {
                    stats.invalid.fetch_add(1, Relaxed);
                    continue;
                };
                if !keep(
                    &message,
                    source.include.as_deref(),
                    source.exclude.as_deref(),
                ) {
                    stats.filtered.fetch_add(1, Relaxed);
                    continue;
                }
                let mut attributes = vec![attribute(
                    "log.systemd_unit".into(),
                    Value::StringValue(source.unit.clone()),
                )];
                if let Some(priority) = entry
                    .priority
                    .and_then(|value| value.parse::<u8>().ok())
                    .filter(|value| *value <= 7)
                {
                    attributes.push(attribute(
                        "log.priority".into(),
                        Value::IntValue(i64::from(priority)),
                    ));
                }
                match record(message, timestamp, attributes) {
                    Ok(record) => records.push(record),
                    Err(()) => {
                        stats.invalid.fetch_add(1, Relaxed);
                    }
                }
            }
            let position = exporter
                .spool
                .is_some()
                .then(|| Position::Journal(journal.position().cloned()));
            exporter
                .flush(index, &source.name, records, position, None)
                .await?;
        }
        if let Some((state, source)) = kubernetes.as_mut().zip(config.kubernetes.as_ref()) {
            healthy &= state.poll(source, &config.limits, exporter, stop).await?;
        }
        while let Some(completed) = captures.try_join_next() {
            let (slot, result): (usize, Result<log_ebpf::Capture, &'static str>) =
                completed.map_err(|_| StorageError::Corrupt("eBPF capture task failed"))?;
            let (_, running, ready) = &mut ebpf[slot];
            *running = false;
            match result {
                Ok(capture) => {
                    *ready = true;
                    if capture.incomplete {
                        stats.ebpf_incomplete_captures.fetch_add(1, Relaxed);
                    }
                    let source = &config.ebpf[slot];
                    let batch =
                        pending(&source.service_name, capture.records, None, "artemis.ebpf");
                    let position = exporter.spool.is_some().then_some(Position::Ebpf);
                    exporter.deliver(ebpf_start + slot, batch, position).await?;
                }
                Err(reason) => {
                    *ready = false;
                    stats.ebpf_capture_failures.fetch_add(1, Relaxed);
                    tracing::warn!(source_index = slot, reason, "eBPF log capture failed");
                }
            }
        }
        for (slot, (source, (next, running, ready))) in
            config.ebpf.iter().zip(&mut ebpf).enumerate()
        {
            healthy &= *ready;
            if *stop.borrow() {
                return Ok(());
            }
            if !*running && !exporter.replay(ebpf_start + slot).await? && Instant::now() >= *next {
                *next = Instant::now() + Duration::from_secs(source.interval_secs);
                *running = true;
                let source = source.clone();
                captures.spawn(async move { (slot, log_ebpf::collect(source).await) });
            }
        }
        stats.files_ready.store(healthy, Relaxed);
    }
}
