use std::{
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};

use artemis_protocol::{PROTOBUF, decompress, otlp_traces};
use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::{StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTraceServiceRequest, ExportTraceServiceResponse,
    trace_service_server::{TraceService, TraceServiceServer},
};
use prost::Message;
use tonic::{
    Status,
    service::{Interceptor, interceptor::InterceptedService},
};

use super::{Error, TraceIngest};
use crate::telemetry::http::{error, header_text};

fn reject(ingest: &TraceIngest, status: StatusCode, message: &'static str) -> Response {
    ingest.0.stats.rejected.fetch_add(1, Relaxed);
    error(status, message)
}

fn reject_admission(ingest: &TraceIngest, error: Error) -> Response {
    let (status, message) = match error {
        Error::Busy => (
            StatusCode::SERVICE_UNAVAILABLE,
            "trace pipeline busy or draining",
        ),
        Error::Storage => (StatusCode::SERVICE_UNAVAILABLE, "trace spool unavailable"),
        Error::Broken => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "trace pipeline unavailable",
        ),
        Error::Data(otlp_traces::Error::Invalid(message)) => (StatusCode::BAD_REQUEST, message),
        Error::Data(otlp_traces::Error::Limit(message)) => (StatusCode::PAYLOAD_TOO_LARGE, message),
    };
    reject(ingest, status, message)
}

fn grpc_admission(error: Error) -> Status {
    match error {
        Error::Busy => Status::unavailable("trace pipeline busy or draining"),
        Error::Storage => Status::unavailable("trace spool unavailable"),
        Error::Broken => Status::internal("trace pipeline unavailable"),
        Error::Data(otlp_traces::Error::Invalid(message)) => Status::invalid_argument(message),
        Error::Data(otlp_traces::Error::Limit(message)) => Status::out_of_range(message),
    }
}

async fn receive(State(ingest): State<TraceIngest>, request: Request) -> Response {
    let permit = match ingest.request_permit() {
        Ok(permit) => permit,
        Err(error) => return reject_admission(&ingest, error),
    };
    let (parts, body) = request.into_parts();
    if header_text(&parts.headers, "content-type")
        .ok()
        .flatten()
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        != Some(PROTOBUF)
    {
        return reject(
            &ingest,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "expected binary OTLP protobuf",
        );
    }
    let encoding = match header_text(&parts.headers, "content-encoding") {
        Ok(value @ (None | Some("identity" | "gzip"))) => value,
        _ => {
            return reject(
                &ingest,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported encoding",
            );
        }
    };
    let limits = &ingest.0.config.limits;
    let limit = limits.max_request_bytes;
    let body = match tokio::time::timeout(
        Duration::from_millis(limits.request_timeout_ms),
        to_bytes(body, limit),
    )
    .await
    {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => {
            return reject(
                &ingest,
                StatusCode::PAYLOAD_TOO_LARGE,
                "trace request body limit",
            );
        }
        Err(_) => {
            return reject(
                &ingest,
                StatusCode::REQUEST_TIMEOUT,
                "trace request body timeout",
            );
        }
    };
    let decoded = match decompress(&body, encoding, limit) {
        Ok(decoded) => decoded,
        Err(message) => {
            return reject(
                &ingest,
                if message == "body exceeds byte limit" {
                    StatusCode::PAYLOAD_TOO_LARGE
                } else {
                    StatusCode::BAD_REQUEST
                },
                message,
            );
        }
    };
    let request = match ExportTraceServiceRequest::decode(decoded.as_slice()) {
        Ok(request) => request,
        Err(_) => {
            return reject(
                &ingest,
                StatusCode::BAD_REQUEST,
                "malformed OTLP trace protobuf",
            );
        }
    };
    match ingest.submit(request, permit).await {
        Ok(response) => ([(CONTENT_TYPE, PROTOBUF)], response.encode_to_vec()).into_response(),
        Err(error) => reject_admission(&ingest, error),
    }
}

async fn metrics(State(ingest): State<TraceIngest>) -> impl IntoResponse {
    (
        [(CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")],
        ingest.metrics(),
    )
}

pub(crate) fn router(ingest: TraceIngest) -> Router {
    Router::new()
        .route("/v1/traces", post(receive))
        .route("/traces/metrics", get(metrics))
        .with_state(ingest)
}

#[tonic::async_trait]
impl TraceService for TraceIngest {
    async fn export(
        &self,
        request: tonic::Request<ExportTraceServiceRequest>,
    ) -> Result<tonic::Response<ExportTraceServiceResponse>, Status> {
        let permit = request
            .extensions()
            .get::<Arc<tokio::sync::OwnedSemaphorePermit>>()
            .cloned()
            .ok_or_else(|| Status::internal("missing trace admission"))?;
        let result = self.submit(request.into_inner(), permit).await;
        match result {
            Ok(response) => Ok(tonic::Response::new(response)),
            Err(error) => {
                self.0.stats.rejected.fetch_add(1, Relaxed);
                Err(grpc_admission(error))
            }
        }
    }
}

pub(crate) fn grpc_service(
    ingest: TraceIngest,
) -> (
    InterceptedService<TraceServiceServer<TraceIngest>, impl Interceptor + Clone>,
    Duration,
    u32,
) {
    let limits = &ingest.0.config.limits;
    let timeout = Duration::from_millis(limits.request_timeout_ms);
    let inflight = limits.max_inflight_requests as u32;
    let service = TraceServiceServer::new(ingest.clone())
        .max_decoding_message_size(limits.max_request_bytes)
        .max_encoding_message_size(4096)
        .accept_compressed(tonic::codec::CompressionEncoding::Gzip);
    let service = InterceptedService::new(service, move |mut request: tonic::Request<()>| {
        let permit = ingest.request_permit().map_err(|error| {
            ingest.0.stats.rejected.fetch_add(1, Relaxed);
            grpc_admission(error)
        })?;
        request.extensions_mut().insert(Arc::new(permit));
        Ok(request)
    });
    (service, timeout, inflight)
}
