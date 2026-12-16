use std::{
    convert::Infallible,
    future::Future,
    io,
    net::SocketAddr,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    http::Request,
    response::{IntoResponse, Response},
};
use tokio::{net::TcpListener, sync::watch};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Status, body::Body, server::NamedService, transport::Server};
use tower::Service;

use crate::{
    telemetry::{Ingest, grpc},
    trace_pipeline::{self, TraceIngest},
};

pub struct Listeners {
    metrics: Option<TcpListener>,
    traces: Option<TcpListener>,
    shared: bool,
}

impl Listeners {
    pub async fn bind(metrics: Option<SocketAddr>, traces: Option<SocketAddr>) -> io::Result<Self> {
        let shared = metrics.is_some() && metrics == traces;
        Ok(Self {
            metrics: bind(metrics.filter(|_| !shared)).await?,
            traces: bind(traces).await?,
            shared,
        })
    }

    pub async fn serve(
        self,
        metrics: Option<Ingest>,
        traces: Option<TraceIngest>,
        stop: watch::Receiver<bool>,
    ) -> Result<(), tonic::transport::Error> {
        if self.shared {
            return serve(self.traces, metrics, traces, stop).await;
        }
        tokio::try_join!(
            serve(self.metrics, metrics, None, stop.clone()),
            serve(self.traces, None, traces, stop),
        )?;
        Ok(())
    }
}

async fn bind(address: Option<SocketAddr>) -> io::Result<Option<TcpListener>> {
    match address {
        Some(address) => Ok(Some(TcpListener::bind(address).await?)),
        None => Ok(None),
    }
}

async fn serve(
    listener: Option<TcpListener>,
    metrics: Option<Ingest>,
    traces: Option<TraceIngest>,
    mut stop: watch::Receiver<bool>,
) -> Result<(), tonic::transport::Error> {
    let shutdown = async move {
        let _ = stop.changed().await;
    };
    let Some(listener) = listener else {
        shutdown.await;
        return Ok(());
    };
    let metrics = metrics.map(grpc::grpc_service);
    let traces = traces.map(trace_pipeline::grpc_service);
    let streams = metrics.as_ref().map_or(0, |(_, _, count)| *count)
        + traces.as_ref().map_or(0, |(_, _, count)| *count);
    Server::builder()
        .max_concurrent_streams(streams)
        .add_optional_service(metrics.map(|(service, timeout, _)| Deadline { service, timeout }))
        .add_optional_service(traces.map(|(service, timeout, _)| Deadline { service, timeout }))
        .serve_with_incoming_shutdown(TcpListenerStream::new(listener), shutdown)
        .await
}

#[derive(Clone)]
struct Deadline<S> {
    service: S,
    timeout: Duration,
}

impl<S: NamedService> NamedService for Deadline<S> {
    const NAME: &'static str = S::NAME;
}

impl<S> Service<Request<Body>> for Deadline<S>
where
    S: Service<Request<Body>, Error = Infallible, Future: Send + 'static>,
    S::Response: IntoResponse,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        self.service.poll_ready(cx)
    }

    fn call(&mut self, request: Request<Body>) -> Self::Future {
        let call = tokio::time::timeout(self.timeout, self.service.call(request));
        Box::pin(async move {
            let response = match call.await {
                Ok(result) => result?.into_response(),
                Err(_) => Status::deadline_exceeded("OTLP request deadline exceeded")
                    .into_http::<Body>()
                    .into_response(),
            };
            Ok(response)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower::{ServiceExt, service_fn};

    #[tokio::test]
    async fn service_deadline_returns_grpc_status_before_body_processing_completes() {
        let deadline = Deadline {
            service: service_fn(|_| async {
                std::future::pending::<Result<Response, Infallible>>().await
            }),
            timeout: Duration::from_millis(10),
        };
        let response = deadline.oneshot(Request::new(Body::empty())).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["grpc-status"], "4");
    }
}
