use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use artemis_config::{AgentConfig, MetricsConfig};
use artemis_storage::StorageError;
use bytes::Bytes;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use thiserror::Error;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, watch};

use crate::runtime_config::RuntimeConfig;

use super::{
    exporter::{self, Delivery, Exporter},
    model::{self, InvalidMetrics},
    scraper,
    spool::Spool,
    stats::Stats,
};

#[derive(Debug, Error)]
pub enum InitError {
    #[error(transparent)]
    Config(#[from] artemis_config::ConfigError),
    #[error("could not initialize verified HTTP client")]
    Client(#[from] reqwest::Error),
    #[error("exporter bearer credential is missing or invalid")]
    Credentials,
    #[error("exporter CA bundle is unreadable or invalid")]
    Trust,
    #[error("could not open metrics spool: {0}")]
    Spool(#[from] StorageError),
    #[error("could not open log spool: {0}")]
    LogSpool(StorageError),
    #[error("could not open trace spool: {0}")]
    TraceSpool(StorageError),
}

#[derive(Debug, Error)]
pub enum AdmissionError {
    #[error(transparent)]
    Invalid(#[from] InvalidMetrics),
    #[error("metrics buffer is full or pipeline is draining")]
    Overloaded,
    #[error("active series count or byte budget exhausted")]
    Cardinality,
    #[error("metrics spool cannot commit this batch")]
    Spool,
}

struct SeriesIndex {
    entries: BTreeMap<Vec<u8>, Instant>,
    bytes: usize,
}

struct Shared {
    config: MetricsConfig,
    runtime: RuntimeConfig,
    stats: Arc<Stats>,
    bytes: Arc<Semaphore>,
    requests: Arc<Semaphore>,
    series: Mutex<SeriesIndex>,
    admitting: AtomicBool,
    stopped: Notify,
    durable: Option<Durable>,
}

struct Durable {
    spool: Mutex<Spool>,
    items: Arc<Semaphore>,
    writes: Arc<Semaphore>,
}

impl Shared {
    fn spool_failed(&self, error: &StorageError) {
        self.stats.spool_failures.fetch_add(1, Ordering::Relaxed);
        self.admitting.store(false, Ordering::Release);
        tracing::error!(%error, "metrics spool requires restart");
    }
}

struct Buffered {
    bytes: Bytes,
    samples: usize,
    _permit: OwnedSemaphorePermit,
    _item: Option<OwnedSemaphorePermit>,
    sequence: Option<u64>,
    shared: Arc<Shared>,
}

impl Buffered {
    fn new(
        shared: Arc<Shared>,
        bytes: Bytes,
        samples: usize,
        permit: OwnedSemaphorePermit,
        item: Option<OwnedSemaphorePermit>,
        sequence: Option<u64>,
    ) -> Self {
        shared
            .stats
            .buffered_bytes
            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
        shared
            .stats
            .buffered_samples
            .fetch_add(samples as u64, Ordering::Relaxed);
        Self {
            bytes,
            samples,
            _permit: permit,
            _item: item,
            sequence,
            shared,
        }
    }
}

impl Drop for Buffered {
    fn drop(&mut self) {
        self.shared
            .stats
            .buffered_bytes
            .fetch_sub(self.bytes.len() as u64, Ordering::Relaxed);
        self.shared
            .stats
            .buffered_samples
            .fetch_sub(self.samples as u64, Ordering::Relaxed);
    }
}

#[derive(Clone)]
pub struct Ingest {
    shared: Arc<Shared>,
    sender: mpsc::Sender<Buffered>,
}

impl Ingest {
    pub fn config(&self) -> &MetricsConfig {
        &self.shared.config
    }
    pub fn stats(&self) -> &Stats {
        &self.shared.stats
    }
    pub fn is_admitting(&self) -> bool {
        self.shared.admitting.load(Ordering::Acquire) && !self.sender.is_closed()
    }
    pub fn is_ready(&self) -> bool {
        self.is_admitting()
            && self.shared.stats.export_healthy.load(Ordering::Relaxed)
            && self.sender.capacity() > 0
            && self.shared.bytes.available_permits() > 0
            && self
                .shared
                .durable
                .as_ref()
                .is_none_or(|state| state.items.available_permits() > 0)
    }
    pub fn request_permit(&self) -> Result<OwnedSemaphorePermit, AdmissionError> {
        self.shared
            .requests
            .clone()
            .try_acquire_owned()
            .map_err(|_| AdmissionError::Overloaded)
    }
    pub fn stop_admission(&self) {
        self.shared.admitting.store(false, Ordering::Release);
    }

    pub(crate) async fn admit_request(
        &self,
        request: ExportMetricsServiceRequest,
    ) -> Result<usize, AdmissionError> {
        let Some(durable) = &self.shared.durable else {
            return self.admit(request);
        };
        let Ok(permit) = durable.writes.clone().try_acquire_owned() else {
            self.stats()
                .overloaded_requests
                .fetch_add(1, Ordering::Relaxed);
            return Err(AdmissionError::Overloaded);
        };
        let ingest = self.clone();
        match tokio::task::spawn_blocking(move || {
            let _permit = permit;
            ingest.admit(request)
        })
        .await
        {
            Ok(result) => result,
            Err(_) => {
                self.shared.spool_failed(&StorageError::Poisoned);
                Err(AdmissionError::Spool)
            }
        }
    }

    pub fn admit(&self, request: ExportMetricsServiceRequest) -> Result<usize, AdmissionError> {
        let result = self.admit_inner(request);
        match &result {
            Err(AdmissionError::Overloaded) => {
                self.stats()
                    .overloaded_requests
                    .fetch_add(1, Ordering::Relaxed);
            }
            Err(AdmissionError::Cardinality) => {
                self.stats()
                    .cardinality_rejected_requests
                    .fetch_add(1, Ordering::Relaxed);
            }
            Err(AdmissionError::Invalid(_)) => {
                self.stats()
                    .rejected_requests
                    .fetch_add(1, Ordering::Relaxed);
            }
            Ok(_) | Err(AdmissionError::Spool) => {}
        }
        result
    }

    fn admit_inner(&self, request: ExportMetricsServiceRequest) -> Result<usize, AdmissionError> {
        if !self.is_admitting() {
            return Err(AdmissionError::Overloaded);
        }
        let config = self.shared.runtime.snapshot();
        let normalized =
            model::normalize(request, config.metrics.as_ref().unwrap_or(self.config()))?;
        if normalized.samples == 0 {
            self.stats()
                .filtered_samples
                .fetch_add(normalized.filtered as u64, Ordering::Relaxed);
            return Ok(0);
        }
        let slot = self
            .sender
            .try_reserve()
            .map_err(|_| AdmissionError::Overloaded)?;
        let byte_permit = self
            .shared
            .bytes
            .clone()
            .try_acquire_many_owned(normalized.bytes.len() as u32)
            .map_err(|_| AdmissionError::Overloaded)?;
        let item_permit = self
            .shared
            .durable
            .as_ref()
            .map(|state| state.items.clone().try_acquire_owned())
            .transpose()
            .map_err(|_| AdmissionError::Overloaded)?;
        let mut index = self
            .shared
            .series
            .lock()
            .map_err(|_| AdmissionError::Overloaded)?;
        if !self.is_admitting() {
            return Err(AdmissionError::Overloaded);
        }
        let now = Instant::now();
        let ttl = Duration::from_secs(self.config().limits.series_ttl_secs);
        index
            .entries
            .retain(|_, seen| now.duration_since(*seen) < ttl);
        index.bytes = index.entries.keys().map(Vec::len).sum();
        let new_keys: Vec<_> = normalized
            .series
            .iter()
            .filter(|key| !index.entries.contains_key(*key))
            .collect();
        let extra_bytes: usize = new_keys.iter().map(|key| key.len()).sum();
        if index.entries.len() + new_keys.len() > self.config().limits.max_active_series
            || index.bytes + extra_bytes > self.config().limits.max_series_bytes
        {
            return Err(AdmissionError::Cardinality);
        }
        let bytes = Bytes::from(normalized.bytes);
        let sequence = match &self.shared.durable {
            Some(state) => {
                let result = state
                    .spool
                    .lock()
                    .map_err(|_| StorageError::Poisoned)
                    .and_then(|mut spool| spool.push(normalized.samples, bytes.clone()));
                match result {
                    Ok(sequence) => Some(sequence),
                    Err(error) => {
                        self.shared.spool_failed(&error);
                        return Err(AdmissionError::Spool);
                    }
                }
            }
            None => None,
        };
        for key in normalized.series {
            index.entries.insert(key, now);
        }
        index.bytes += extra_bytes;
        self.stats()
            .active_series
            .store(index.entries.len() as u64, Ordering::Relaxed);
        self.stats()
            .series_bytes
            .store(index.bytes as u64, Ordering::Relaxed);
        self.stats()
            .accepted_samples
            .fetch_add(normalized.samples as u64, Ordering::Relaxed);
        self.stats()
            .filtered_samples
            .fetch_add(normalized.filtered as u64, Ordering::Relaxed);
        self.stats()
            .aggregated_samples
            .fetch_add(normalized.aggregated as u64, Ordering::Relaxed);
        slot.send(Buffered::new(
            self.shared.clone(),
            bytes,
            normalized.samples,
            byte_permit,
            item_permit,
            sequence,
        ));
        Ok(normalized.samples)
    }
}

pub struct Pipeline {
    pub ingest: Ingest,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    stop: watch::Sender<bool>,
}

impl Pipeline {
    pub fn start(config: MetricsConfig) -> Result<Self, InitError> {
        let runtime = RuntimeConfig::new(AgentConfig {
            metrics: Some(config.clone()),
            ..AgentConfig::default()
        });
        Self::start_config(config, runtime)
    }

    pub fn start_with_runtime(runtime: &RuntimeConfig) -> Result<Option<Self>, InitError> {
        runtime
            .snapshot()
            .metrics
            .clone()
            .map(|config| Self::start_config(config, runtime.clone()))
            .transpose()
    }

    fn start_config(config: MetricsConfig, runtime: RuntimeConfig) -> Result<Self, InitError> {
        config.validate()?;
        let client = exporter::client(&config)?;
        let stats = Arc::new(Stats::default());
        stats.export_healthy.store(true, Ordering::Relaxed);
        let exporter = Exporter::new(config.clone(), client.clone(), stats.clone())?;
        let spool = config
            .spool_dir
            .as_ref()
            .map(|path| Spool::open(path.clone(), &exporter.spool_identity(), &config.limits))
            .transpose()?;
        let replay: Vec<_> = spool
            .as_ref()
            .map(|spool| spool.replay().collect())
            .unwrap_or_default();
        let (sender, receiver) = mpsc::channel(config.limits.queue_items);
        let (stop, stop_rx) = watch::channel(false);
        let shared = Arc::new(Shared {
            bytes: Arc::new(Semaphore::new(config.limits.queue_bytes)),
            requests: Arc::new(Semaphore::new(config.limits.max_inflight_requests)),
            config: config.clone(),
            runtime,
            stats,
            series: Mutex::new(SeriesIndex {
                entries: BTreeMap::new(),
                bytes: 0,
            }),
            admitting: AtomicBool::new(true),
            stopped: Notify::new(),
            durable: spool.map(|spool| Durable {
                spool: Mutex::new(spool),
                items: Arc::new(Semaphore::new(config.limits.queue_items)),
                writes: Arc::new(Semaphore::new(config.limits.max_inflight_requests)),
            }),
        });
        let ingest = Ingest { shared, sender };
        if let Some(durable) = &ingest.shared.durable {
            let capacity_error =
                || StorageError::Limit("configured queue cannot hold recovered metrics");
            for (id, samples, bytes) in replay {
                let item = durable
                    .items
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| capacity_error())?;
                let permit = ingest
                    .shared
                    .bytes
                    .clone()
                    .try_acquire_many_owned(bytes.len() as u32)
                    .map_err(|_| capacity_error())?;
                let entry = Buffered::new(
                    ingest.shared.clone(),
                    bytes,
                    samples,
                    permit,
                    Some(item),
                    Some(id),
                );
                ingest
                    .sender
                    .try_send(entry)
                    .map_err(|_| capacity_error())?;
                ingest
                    .stats()
                    .recovered_samples
                    .fetch_add(samples as u64, Ordering::Relaxed);
            }
        }
        let scrape_client = if !config.scrape.is_empty() && config.exporter_ca_file.is_some() {
            artemis_protocol::verified_client(config.limits.export_timeout_ms)?
        } else {
            client
        };
        let mut tasks = vec![if ingest.shared.durable.is_some() {
            tokio::spawn(durable_worker(
                receiver,
                stop_rx.clone(),
                exporter,
                ingest.shared.clone(),
            ))
        } else {
            tokio::spawn(worker(
                receiver,
                stop_rx.clone(),
                exporter,
                ingest.shared.clone(),
            ))
        }];
        for target in config.scrape {
            tasks.push(tokio::spawn(scraper::run(
                ingest.clone(),
                scrape_client.clone(),
                target,
                stop_rx.clone(),
            )));
        }
        Ok(Self {
            ingest,
            tasks,
            stop,
        })
    }

    pub async fn worker_stopped(&self) {
        self.ingest.shared.stopped.notified().await;
    }

    pub fn begin_shutdown(&self) {
        self.ingest.stop_admission();
        let _ = self.stop.send(true);
    }

    pub async fn shutdown(&mut self) -> Result<(), tokio::task::JoinError> {
        self.begin_shutdown();
        for task in &mut self.tasks {
            task.await?;
        }
        Ok(())
    }

    pub async fn abort(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        for task in &mut self.tasks {
            if !task.is_finished() {
                let _ = task.await;
            }
        }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.ingest.stop_admission();
        for task in &self.tasks {
            task.abort();
        }
    }
}

struct WorkerGuard(Arc<Shared>);
impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.0.stopped.notify_one();
    }
}

async fn durable_worker(
    mut receiver: mpsc::Receiver<Buffered>,
    mut stop: watch::Receiver<bool>,
    exporter: Exporter,
    shared: Arc<Shared>,
) {
    let _guard = WorkerGuard(shared.clone());
    let limits = &shared.config.limits;
    let maximum_ms = limits.retry_max_delay_ms.max(100);
    loop {
        let item = tokio::select! {
            biased;
            _ = stop.changed() => return,
            item = receiver.recv() => match item {
                Some(item) => item,
                None => return,
            },
        };
        let mut round = 0usize;
        loop {
            let delivery = tokio::select! {
                biased;
                _ = stop.changed() => return,
                result = exporter.deliver(item.bytes.clone(), item.samples) => result,
            };
            let Delivery::Retry(retry_after) = delivery else {
                break;
            };
            let delay = retry_after
                .map(|hint| hint.clamp(Duration::from_millis(100), Duration::from_secs(86_400)))
                .or_else(|| exporter::retry_delay(None, limits.retry_backoff_ms, maximum_ms, round))
                .expect("local exponential delay is bounded");
            tokio::select! {
                biased;
                _ = stop.changed() => return,
                _ = tokio::time::sleep(delay) => {}
            }
            shared.stats.export_retries.fetch_add(1, Ordering::Relaxed);
            round = round.saturating_add(1);
        }
        let owner = shared.clone();
        let id = item.sequence.expect("journal sequence on durable batch");
        let result = tokio::task::spawn_blocking(move || {
            owner
                .durable
                .as_ref()
                .expect("durable worker requires spool")
                .spool
                .lock()
                .map_err(|_| StorageError::Poisoned)?
                .acknowledge(id)
        })
        .await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                shared.spool_failed(&error);
                return;
            }
            Err(_) => {
                shared.spool_failed(&StorageError::Poisoned);
                return;
            }
        }
    }
}

async fn flush(items: &mut Vec<Buffered>, exporter: &Exporter) {
    if items.is_empty() {
        return;
    }
    // Each encoded item contains only the repeated top-level field of its
    // wire format. Concatenating items merges those lists before compression.
    let samples = items.iter().map(|item| item.samples).sum();
    let mut bytes = Vec::with_capacity(items.iter().map(|item| item.bytes.len()).sum());
    for item in items.iter() {
        bytes.extend_from_slice(&item.bytes);
    }
    exporter.export(bytes.into(), samples).await;
    items.clear();
}

async fn worker(
    mut receiver: mpsc::Receiver<Buffered>,
    mut stop: watch::Receiver<bool>,
    exporter: Exporter,
    shared: Arc<Shared>,
) {
    let _guard = WorkerGuard(shared.clone());
    let limits = &shared.config.limits;
    let mut ticker = tokio::time::interval(Duration::from_millis(limits.flush_interval_ms));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ticker.tick().await;
    let mut items = Vec::new();
    let mut samples = 0;
    let mut bytes = 0;
    let mut draining = false;
    loop {
        tokio::select! {
            biased;
            _ = stop.changed(), if !draining => { receiver.close(); draining = true; }
            _ = ticker.tick(), if !items.is_empty() => { flush(&mut items, &exporter).await; samples = 0; bytes = 0; }
            next = receiver.recv() => {
                let Some(next) = next else { break; };
                if samples + next.samples > limits.batch_samples || bytes + next.bytes.len() > limits.batch_bytes {
                    flush(&mut items, &exporter).await;
                    samples = 0;
                    bytes = 0;
                }
                samples += next.samples;
                bytes += next.bytes.len();
                items.push(next);
                if samples == limits.batch_samples || bytes == limits.batch_bytes {
                    flush(&mut items, &exporter).await;
                    samples = 0;
                    bytes = 0;
                }
            }
        }
    }
    flush(&mut items, &exporter).await;
}
