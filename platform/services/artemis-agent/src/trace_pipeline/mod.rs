use std::{
    sync::{
        Arc, Mutex,
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use artemis_config::{AgentConfig, TraceConfig};
use artemis_protocol::otlp_traces;
use artemis_storage::StorageError;
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use prost::Message;
use tokio::{
    sync::{Notify, OwnedSemaphorePermit, Semaphore},
    task::{JoinError, JoinHandle},
};

use crate::{
    otlp_export::{OtlpExporter, Retry},
    runtime_config::RuntimeConfig,
    telemetry::{
        exporter::{bearer_header, verified_client},
        pipeline::InitError,
    },
};

mod buffer;
mod model;
mod spool;
mod transport;
pub(crate) use transport::{grpc_service, router};

#[derive(Default)]
struct Stats {
    admitted: AtomicU64,
    filtered: AtomicU64,
    sampled_out: AtomicU64,
    exported: AtomicU64,
    export_dropped: AtomicU64,
    export_retries: AtomicU64,
    rejected: AtomicU64,
    buffered_bytes: AtomicU64,
    buffered_items: AtomicU64,
    pending_traces: AtomicU64,
    recovered_spans: AtomicU64,
    spool_failures: AtomicU64,
    spool_syncs: AtomicU64,
}

struct Shared {
    config: TraceConfig,
    runtime: RuntimeConfig,
    queue: Mutex<spool::Queue>,
    clock: Clock,
    requests: Arc<Semaphore>,
    wake: Notify,
    closing: AtomicBool,
    spool_failed: AtomicBool,
    has_capacity: AtomicBool,
    export_healthy: AtomicBool,
    stats: Stats,
}

struct Clock {
    start_ms: u64,
    start: Instant,
}

impl Clock {
    fn new(durable: bool, recovered_at: u64) -> Self {
        let start_ms = if durable {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(1, |elapsed| elapsed.as_millis() as u64)
                .max(recovered_at)
                .max(1)
        } else {
            1
        };
        Self {
            start_ms,
            start: Instant::now(),
        }
    }

    fn now(&self) -> u64 {
        self.start_ms
            .saturating_add(self.start.elapsed().as_millis() as u64)
    }

    fn instant(&self, millis: u64) -> tokio::time::Instant {
        (self.start + Duration::from_millis(millis.saturating_sub(self.start_ms))).into()
    }
}

#[derive(Clone)]
pub struct TraceIngest(Arc<Shared>);

#[derive(Debug)]
enum Error {
    Busy,
    Broken,
    Storage,
    Data(otlp_traces::Error),
}

impl Shared {
    fn durable(&self) -> bool {
        self.config.spool_dir.is_some()
    }

    fn spool_error(&self, error: StorageError) -> Error {
        if !self.spool_failed.swap(true, Release) {
            self.stats.spool_failures.fetch_add(1, Relaxed);
            tracing::error!(%error, "trace spool requires restart");
            self.wake.notify_one();
        }
        Error::Storage
    }

    fn publish(&self, buffer: &buffer::Buffer) {
        self.stats
            .buffered_bytes
            .store(buffer.bytes as u64, Relaxed);
        self.stats
            .buffered_items
            .store(buffer.items as u64, Relaxed);
        self.stats
            .pending_traces
            .store(buffer.pending_traces() as u64, Relaxed);
        self.has_capacity.store(
            buffer.bytes < self.config.limits.queue_bytes
                && buffer.items < self.config.limits.queue_items
                && self
                    .config
                    .tail
                    .as_ref()
                    .is_none_or(|tail| buffer.tracked_traces() < tail.max_traces),
            Relaxed,
        );
    }

    fn operate<T>(
        &self,
        operation: impl FnOnce(&Shared, &mut spool::Queue) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if self.spool_failed.load(Acquire) {
            return Err(Error::Storage);
        }
        let mut queue = self.queue.lock().map_err(|_| Error::Broken)?;
        if self.spool_failed.load(Acquire) {
            return Err(Error::Storage);
        }
        let result = operation(self, &mut queue);
        self.publish(&queue.buffer);
        self.stats.spool_syncs.store(queue.syncs, Relaxed);
        result
    }

    async fn with_queue<T: Send + 'static>(
        self: &Arc<Self>,
        operation: impl FnOnce(&Shared, &mut spool::Queue) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        if !self.durable() {
            return self.operate(operation);
        }
        let state = self.clone();
        tokio::task::spawn_blocking(move || state.operate(operation))
            .await
            .map_err(|_| self.spool_error(StorageError::Poisoned))?
    }

    fn advance(&self, queue: &mut spool::Queue, now: u64, drain: bool) -> Result<(), Error> {
        let sampled = queue
            .advance(now, &self.config, drain)
            .map_err(|error| self.spool_error(error))?;
        self.stats.sampled_out.fetch_add(sampled as u64, Relaxed);
        Ok(())
    }
}

impl TraceIngest {
    fn request_permit(&self) -> Result<OwnedSemaphorePermit, Error> {
        if self.0.spool_failed.load(Acquire) {
            return Err(Error::Storage);
        }
        self.0
            .requests
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Busy)
    }

    async fn submit(
        &self,
        request: ExportTraceServiceRequest,
        permit: impl Send + 'static,
    ) -> Result<ExportTraceServiceResponse, Error> {
        let state = &self.0;
        let config = state.runtime.snapshot();
        let prepared = model::prepare(request, config.traces.as_ref().unwrap_or(&state.config))
            .map_err(Error::Data)?;
        let filtered = prepared.filtered;
        state
            .with_queue(move |state, queue| {
                let _permit = permit;
                if state.closing.load(Acquire) {
                    return Err(Error::Busy);
                }
                let now = state.clock.now();
                state.advance(queue, now, false)?;
                let accepted = queue
                    .submit(now, prepared, &state.config)
                    .map_err(|error| state.spool_error(error))?;
                state.wake.notify_one();
                let accepted = accepted.ok_or(Error::Busy)?;
                state
                    .stats
                    .admitted
                    .fetch_add(accepted.spans as u64, Relaxed);
                state.stats.filtered.fetch_add(filtered as u64, Relaxed);
                state
                    .stats
                    .sampled_out
                    .fetch_add(accepted.sampled_out as u64, Relaxed);
                Ok(())
            })
            .await?;
        Ok(ExportTraceServiceResponse::default())
    }

    pub(crate) fn ready(&self) -> bool {
        let state = &self.0;
        state.export_healthy.load(Relaxed)
            && !state.closing.load(Acquire)
            && !state.spool_failed.load(Acquire)
            && state.has_capacity.load(Relaxed)
    }

    fn metrics(&self) -> String {
        let state = &self.0;
        let stats = &state.stats;
        format!(
            "artemis_trace_admitted_spans_total {}\n\
             artemis_trace_filtered_spans_total {}\n\
             artemis_trace_sampled_out_spans_total {}\n\
             artemis_trace_exported_spans_total {}\n\
             artemis_trace_export_dropped_spans_total {}\n\
             artemis_trace_export_retries_total {}\n\
             artemis_trace_rejected_requests_total {}\n\
             artemis_trace_buffered_bytes {}\n\
             artemis_trace_buffered_items {}\n\
             artemis_trace_pending_traces {}\n\
             artemis_trace_spool_recovered_spans_total {}\n\
             artemis_trace_spool_failures_total {}\n\
             artemis_trace_spool_syncs_total {}\n",
            stats.admitted.load(Relaxed),
            stats.filtered.load(Relaxed),
            stats.sampled_out.load(Relaxed),
            stats.exported.load(Relaxed),
            stats.export_dropped.load(Relaxed),
            stats.export_retries.load(Relaxed),
            stats.rejected.load(Relaxed),
            stats.buffered_bytes.load(Relaxed),
            stats.buffered_items.load(Relaxed),
            stats.pending_traces.load(Relaxed),
            stats.recovered_spans.load(Relaxed),
            stats.spool_failures.load(Relaxed),
            stats.spool_syncs.load(Relaxed),
        )
    }
}

pub struct TracePipeline {
    pub ingest: TraceIngest,
    worker: JoinHandle<()>,
}

impl TracePipeline {
    pub fn start(config: TraceConfig) -> Result<Self, InitError> {
        let runtime = RuntimeConfig::new(AgentConfig {
            traces: Some(config.clone()),
            ..AgentConfig::default()
        });
        Self::start_config(config, runtime)
    }

    pub fn start_with_runtime(runtime: &RuntimeConfig) -> Result<Option<Self>, InitError> {
        runtime
            .snapshot()
            .traces
            .clone()
            .map(|config| Self::start_config(config, runtime.clone()))
            .transpose()
    }

    fn start_config(config: TraceConfig, runtime: RuntimeConfig) -> Result<Self, InitError> {
        config.validate_pipeline()?;
        let limits = &config.limits;
        let exporter = OtlpExporter {
            client: verified_client(limits.export_timeout_ms, config.exporter_ca_file.as_deref())?,
            endpoint: config.exporter_url.clone(),
            authorization: bearer_header(config.exporter_token_env.as_deref())?,
            retry: Retry {
                attempts: limits.export_attempts,
                backoff_ms: limits.retry_backoff_ms,
                max_delay_ms: limits.retry_max_delay_ms,
            },
        };
        let queue = config
            .spool_dir
            .as_ref()
            .map(|path| spool::Queue::open(path.clone(), &config, exporter.authorization.as_ref()))
            .transpose()
            .map_err(InitError::TraceSpool)?
            .unwrap_or_default();
        let clock = Clock::new(config.spool_dir.is_some(), queue.last_at);
        let recovered_spans = queue
            .buffer
            .ready
            .iter()
            .chain(
                queue
                    .buffer
                    .pending
                    .values()
                    .flat_map(|pending| &pending.frames),
            )
            .map(|frame| frame.spans as u64)
            .sum();
        let stats = Stats {
            recovered_spans: AtomicU64::new(recovered_spans),
            ..Stats::default()
        };
        let state = Arc::new(Shared {
            requests: Arc::new(Semaphore::new(limits.max_inflight_requests)),
            config,
            runtime,
            queue: Mutex::new(queue),
            clock,
            wake: Notify::new(),
            closing: AtomicBool::new(false),
            spool_failed: AtomicBool::new(false),
            has_capacity: AtomicBool::new(true),
            export_healthy: AtomicBool::new(true),
            stats,
        });
        state
            .operate(|_, _| Ok(()))
            .expect("new trace queue is accessible");
        let worker = tokio::spawn({
            let state = state.clone();
            async move {
                if let Err(Error::Storage) = run(&state, exporter).await {
                    loop {
                        let notice = state.wake.notified();
                        if state.closing.load(Acquire) {
                            break;
                        }
                        notice.await;
                    }
                }
            }
        });
        Ok(Self {
            ingest: TraceIngest(state),
            worker,
        })
    }

    pub fn begin_shutdown(&self) {
        let state = &self.ingest.0;
        state.closing.store(true, Release);
        state.requests.close();
        state.wake.notify_one();
    }

    pub async fn wait(&mut self) -> Result<(), JoinError> {
        (&mut self.worker).await
    }

    pub fn abort(&self) {
        self.worker.abort();
    }
}

impl Drop for TracePipeline {
    fn drop(&mut self) {
        self.begin_shutdown();
        self.worker.abort();
    }
}

async fn run(state: &Arc<Shared>, exporter: OtlpExporter) -> Result<(), Error> {
    let mut retry_at: Option<tokio::time::Instant> = None;
    let initial_delay =
        Duration::from_millis(state.config.limits.retry_backoff_ms).max(Duration::from_secs(1));
    let max_delay =
        Duration::from_millis(state.config.limits.retry_max_delay_ms).max(initial_delay);
    let mut delay = initial_delay;
    let mut completion = None;
    loop {
        let notice = state.wake.notified();
        let (frame, next, flush_at, closed) = state
            .with_queue(move |state, queue| {
                let closed = state.closing.load(Acquire);
                let now = state.clock.now();
                if let Some((spans, accepted)) = completion {
                    queue.complete(now);
                    state.stats.exported.fetch_add(accepted, Relaxed);
                    state
                        .stats
                        .export_dropped
                        .fetch_add(spans - accepted, Relaxed);
                }
                state.advance(queue, now, closed)?;
                queue
                    .flush_completed(now, closed)
                    .map_err(|error| state.spool_error(error))?;
                let can_export = retry_at.is_none_or(|at| tokio::time::Instant::now() >= at);
                let frame = can_export.then(|| queue.front()).flatten();
                Ok((
                    frame,
                    queue.buffer.next_event(),
                    queue.completion_deadline(),
                    closed,
                ))
            })
            .await?;
        completion = None;
        if let Some(frame) = frame {
            let spans = frame.spans as u64;
            let delivery = exporter.send(frame.body, spans, |body| {
                ExportTraceServiceResponse::decode(body)
                    .ok()
                    .map(|response| {
                        response
                            .partial_success
                            .map_or(0, |partial| partial.rejected_spans)
                    })
            });
            tokio::pin!(delivery);
            let outcome = if let Some(at) = flush_at {
                tokio::select! {
                    outcome = &mut delivery => outcome,
                    _ = tokio::time::sleep_until(state.clock.instant(at)) => {
                        state.with_queue(|state, queue| {
                            queue.flush_completed(state.clock.now(), false)
                                .map_err(|error| state.spool_error(error))
                        }).await?;
                        delivery.await
                    }
                }
            } else {
                delivery.await
            };
            state
                .stats
                .export_retries
                .fetch_add(outcome.retries, Relaxed);
            state
                .export_healthy
                .store(outcome.accepted == spans, Relaxed);
            if let Some(retry_after) = outcome.deferred.filter(|_| state.durable()) {
                state.stats.export_retries.fetch_add(1, Relaxed);
                let pause = delay.max(retry_after.min(Duration::from_secs(300)));
                retry_at = Some(tokio::time::Instant::now() + pause);
                delay = (delay * 2).min(max_delay);
                continue;
            }
            completion = Some((spans, outcome.accepted));
            delay = initial_delay;
            retry_at = None;
        } else if closed {
            return Ok(());
        } else if let Some(at) = next
            .into_iter()
            .chain(flush_at)
            .map(|at| state.clock.instant(at))
            .chain(retry_at)
            .min()
        {
            tokio::select! {
                _ = notice => {}
                _ = tokio::time::sleep_until(at) => {}
            }
        } else {
            notice.await;
        }
    }
}
