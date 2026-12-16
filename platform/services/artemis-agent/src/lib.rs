use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, header::CONTENT_TYPE},
    routing::get,
};
use serde::Serialize;

mod log_cri;
mod log_ebpf;
mod log_journal;
mod log_kubernetes;
mod log_pipeline;
mod log_spool;
mod log_tail;
mod otlp_export;
pub mod otlp_grpc;
mod profile_pipeline;
pub mod runtime_config;
pub mod telemetry;
pub mod trace_pipeline;
pub use log_pipeline::{LogPipeline, LogStatus};
pub use profile_pipeline::{ProfilePipeline, ProfileStatus};

#[derive(Clone)]
pub struct HealthState {
    ready: Arc<AtomicBool>,
    pipeline: Option<telemetry::Ingest>,
    logs: Option<LogStatus>,
    traces: Option<trace_pipeline::TraceIngest>,
    profiles: Option<ProfileStatus>,
}

impl Default for HealthState {
    fn default() -> Self {
        Self {
            ready: Arc::new(AtomicBool::new(false)),
            pipeline: None,
            logs: None,
            traces: None,
            profiles: None,
        }
    }
}

impl HealthState {
    pub fn with_pipeline(pipeline: telemetry::Ingest) -> Self {
        Self {
            pipeline: Some(pipeline),
            ..Self::default()
        }
    }
    pub fn set_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::Release);
    }

    pub fn with_logs(mut self, logs: LogStatus) -> Self {
        self.logs = Some(logs);
        self
    }

    pub fn with_traces(mut self, traces: trace_pipeline::TraceIngest) -> Self {
        self.traces = Some(traces);
        self
    }

    pub fn with_profiles(mut self, profiles: ProfileStatus) -> Self {
        self.profiles = Some(profiles);
        self
    }

    pub fn telemetry_enabled(&self) -> bool {
        self.pipeline.is_some()
            || self.logs.is_some()
            || self.traces.is_some()
            || self.profiles.is_some()
    }
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    service: &'static str,
    version: &'static str,
    milestone: &'static str,
    telemetry_enabled: bool,
}

fn response(status: &'static str, telemetry_enabled: bool) -> Json<HealthResponse> {
    Json(HealthResponse {
        status,
        service: "artemis-agent",
        version: env!("CARGO_PKG_VERSION"),
        milestone: "phase-1",
        telemetry_enabled,
    })
}

async fn health(State(state): State<HealthState>) -> Json<HealthResponse> {
    response("ok", state.telemetry_enabled())
}

async fn readiness(State(state): State<HealthState>) -> (StatusCode, Json<HealthResponse>) {
    if state.ready.load(Ordering::Acquire)
        && state
            .pipeline
            .as_ref()
            .is_none_or(telemetry::Ingest::is_ready)
        && state.logs.as_ref().is_none_or(LogStatus::ready)
        && state
            .traces
            .as_ref()
            .is_none_or(trace_pipeline::TraceIngest::ready)
        && state.profiles.as_ref().is_none_or(ProfileStatus::ready)
    {
        (StatusCode::OK, response("ready", state.telemetry_enabled()))
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            response("not_ready", state.telemetry_enabled()),
        )
    }
}

pub fn router(state: HealthState) -> Router {
    let pipeline = state.pipeline.clone();
    let logs = state.logs.clone();
    let traces = state.traces.clone();
    let profiles = state.profiles.clone();
    let mut router = Router::new()
        .route("/healthz", get(health))
        .route("/readyz", get(readiness))
        .with_state(state);
    if let Some(ingest) = pipeline {
        router = router.merge(telemetry::http::router(ingest));
    }
    if let Some(logs) = logs {
        router = router.merge(
            Router::new()
                .route("/logs/metrics", get(log_metrics))
                .with_state(logs),
        );
    }
    if let Some(traces) = traces {
        router = router.merge(trace_pipeline::router(traces));
    }
    if let Some(profiles) = profiles {
        router = router.merge(
            Router::new()
                .route("/profiles/metrics", get(profile_metrics))
                .with_state(profiles),
        );
    }
    router
}

async fn profile_metrics(
    State(status): State<ProfileStatus>,
) -> ([(axum::http::HeaderName, &'static str); 1], String) {
    (
        [(CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")],
        status.metrics(),
    )
}

async fn log_metrics(
    State(status): State<LogStatus>,
) -> ([(axum::http::HeaderName, &'static str); 1], String) {
    (
        [(CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")],
        status.metrics(),
    )
}
