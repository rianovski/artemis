use std::{sync::atomic::Ordering, time::Duration};

use artemis_config::MetricsProtocol;
use axum::{
    Router,
    body::{Bytes, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use opentelemetry_proto::tonic::collector::metrics::v1::{
    ExportMetricsServiceRequest, ExportMetricsServiceResponse,
};
use prost::Message;

use super::{
    exporter::decompress,
    model::InvalidMetrics,
    pipeline::{AdmissionError, Ingest},
};

pub use artemis_protocol::RpcStatus;

fn protobuf(status: StatusCode, bytes: Vec<u8>) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/x-protobuf")],
        bytes,
    )
        .into_response()
}

pub fn error(status: StatusCode, message: &'static str) -> Response {
    protobuf(
        status,
        RpcStatus {
            code: 0,
            message: message.into(),
        }
        .encode_to_vec(),
    )
}

pub fn admission_error(cause: AdmissionError) -> Response {
    match cause {
        AdmissionError::Invalid(InvalidMetrics::TooLarge) => error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request exceeds metrics limits",
        ),
        AdmissionError::Invalid(_) => error(
            StatusCode::BAD_REQUEST,
            "invalid or unsupported metric data",
        ),
        AdmissionError::Cardinality => error(
            StatusCode::TOO_MANY_REQUESTS,
            "active series budget exhausted",
        ),
        AdmissionError::Overloaded => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "metrics buffer full or draining",
        ),
        AdmissionError::Spool => {
            error(StatusCode::SERVICE_UNAVAILABLE, "metrics spool unavailable")
        }
    }
}

pub(crate) fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, ()> {
    if headers.get_all(name).iter().count() > 1 {
        return Err(());
    }
    headers
        .get(name)
        .map(|value| value.to_str().map_err(|_| ()))
        .transpose()
}

async fn receive(State(ingest): State<Ingest>, request: Request) -> Response {
    let _permit = match ingest.request_permit() {
        Ok(permit) => permit,
        Err(cause) => {
            ingest
                .stats()
                .overloaded_requests
                .fetch_add(1, Ordering::Relaxed);
            return admission_error(cause);
        }
    };
    let (parts, body) = request.into_parts();
    let content_type = header_text(&parts.headers, "content-type");
    if content_type
        .ok()
        .flatten()
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        != Some("application/x-protobuf")
    {
        ingest
            .stats()
            .rejected_requests
            .fetch_add(1, Ordering::Relaxed);
        return error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "only binary OTLP protobuf is supported",
        );
    }
    let encoding = match header_text(&parts.headers, "content-encoding") {
        Ok(None) => None,
        Ok(Some(value @ ("identity" | "gzip"))) => Some(value),
        _ => {
            ingest
                .stats()
                .rejected_requests
                .fetch_add(1, Ordering::Relaxed);
            return error(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported content encoding",
            );
        }
    };
    let limit = ingest.config().limits.max_request_bytes;
    let body: Bytes = match tokio::time::timeout(
        Duration::from_millis(ingest.config().limits.request_timeout_ms),
        to_bytes(body, limit),
    )
    .await
    {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => {
            ingest
                .stats()
                .rejected_requests
                .fetch_add(1, Ordering::Relaxed);
            return error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request body exceeds byte limit",
            );
        }
        Err(_) => {
            ingest
                .stats()
                .rejected_requests
                .fetch_add(1, Ordering::Relaxed);
            return error(StatusCode::REQUEST_TIMEOUT, "request body timeout");
        }
    };
    let decoded = match decompress(&body, encoding, limit) {
        Ok(body) => body,
        Err(message) => {
            ingest
                .stats()
                .rejected_requests
                .fetch_add(1, Ordering::Relaxed);
            return error(
                if message == "body exceeds byte limit" {
                    StatusCode::PAYLOAD_TOO_LARGE
                } else {
                    StatusCode::BAD_REQUEST
                },
                message,
            );
        }
    };
    let request = match ExportMetricsServiceRequest::decode(decoded.as_slice()) {
        Ok(request) => request,
        Err(_) => {
            ingest
                .stats()
                .rejected_requests
                .fetch_add(1, Ordering::Relaxed);
            return error(StatusCode::BAD_REQUEST, "malformed OTLP protobuf");
        }
    };
    match ingest.admit_request(request).await {
        Ok(_) => protobuf(
            StatusCode::OK,
            ExportMetricsServiceResponse::default().encode_to_vec(),
        ),
        Err(cause) => admission_error(cause),
    }
}

async fn metrics(State(ingest): State<Ingest>) -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        ingest.stats().render(),
    )
}

pub fn router(ingest: Ingest) -> Router {
    let mut router = Router::new().route("/metrics", get(metrics));
    if ingest.config().exporter_protocol == MetricsProtocol::OtlpHttp {
        router = router.route("/v1/metrics", post(receive));
    }
    router.with_state(ingest)
}
