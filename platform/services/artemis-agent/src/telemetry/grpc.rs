use std::{
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};

use opentelemetry_proto::tonic::collector::metrics::v1::{
    ExportMetricsServiceRequest, ExportMetricsServiceResponse,
    metrics_service_server::{MetricsService, MetricsServiceServer},
};
use tokio::sync::OwnedSemaphorePermit;
use tonic::{
    Request, Response, Status,
    service::{Interceptor, interceptor::InterceptedService},
};

use super::{Ingest, model::InvalidMetrics, pipeline::AdmissionError};

fn status(error: AdmissionError) -> Status {
    match error {
        AdmissionError::Invalid(InvalidMetrics::TooLarge) => {
            Status::resource_exhausted("request exceeds metrics limits")
        }
        AdmissionError::Invalid(_) => {
            Status::invalid_argument("invalid or unsupported metric data")
        }
        AdmissionError::Cardinality => Status::resource_exhausted("active series budget exhausted"),
        AdmissionError::Overloaded => Status::unavailable("metrics buffer full or draining"),
        AdmissionError::Spool => Status::unavailable("metrics spool unavailable"),
    }
}

#[tonic::async_trait]
impl MetricsService for Ingest {
    async fn export(
        &self,
        request: Request<ExportMetricsServiceRequest>,
    ) -> Result<Response<ExportMetricsServiceResponse>, Status> {
        let _permit = request
            .extensions()
            .get::<Arc<OwnedSemaphorePermit>>()
            .cloned()
            .ok_or_else(|| Status::internal("missing metrics admission"))?;
        self.admit_request(request.into_inner())
            .await
            .map_err(status)?;
        Ok(Response::new(ExportMetricsServiceResponse::default()))
    }
}

pub(crate) fn grpc_service(
    ingest: Ingest,
) -> (
    InterceptedService<MetricsServiceServer<Ingest>, impl Interceptor + Clone>,
    Duration,
    u32,
) {
    let limits = &ingest.config().limits;
    let timeout = Duration::from_millis(limits.request_timeout_ms);
    let inflight = limits.max_inflight_requests as u32;
    let server = MetricsServiceServer::new(ingest.clone())
        .max_decoding_message_size(limits.max_request_bytes)
        .max_encoding_message_size(4096)
        .accept_compressed(tonic::codec::CompressionEncoding::Gzip);
    let service = InterceptedService::new(server, move |mut request: Request<()>| {
        if !ingest.is_admitting() {
            return Err(Status::unavailable(
                "metrics pipeline unavailable or draining",
            ));
        }
        let permit = ingest.request_permit().map_err(|error| {
            ingest.stats().overloaded_requests.fetch_add(1, Relaxed);
            status(error)
        })?;
        request.extensions_mut().insert(Arc::new(permit));
        Ok(request)
    });
    (service, timeout, inflight)
}
