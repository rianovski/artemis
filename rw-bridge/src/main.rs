//! artemis-rw-bridge: the hub's remote-write entry for the metrics store.
//! A 2.0 body (the Artemis Sensor) is translated to 1.0; a 1.0 body passes
//! through untouched. The store's answer goes back to the sender as is, so
//! the agent's retry still sees every failure.
//!
//! Env: ARTEMIS_BRIDGE_LISTEN (default 0.0.0.0:8490),
//! ARTEMIS_BRIDGE_UPSTREAM (remote-write URL of the store, required),
//! ARTEMIS_BRIDGE_CONCURRENCY (requests read, translated and forwarded at
//! once, default 4; the rest wait before their body is read).

mod convert;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::header::{HeaderValue, CONTENT_ENCODING, CONTENT_TYPE};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::client::legacy::{connect::HttpConnector, Client};
use hyper_util::rt::{TokioExecutor, TokioIo};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

/// A body past this size is refused (the agent keeps a request under 4 MiB
/// uncompressed).
const MAX_BODY: usize = 64 << 20;

#[derive(Default)]
struct Stats {
    v2_requests: AtomicU64,
    v1_requests: AtomicU64,
    bad_requests: AtomicU64,
    upstream_errors: AtomicU64,
    upstream_non2xx: AtomicU64,
    series: AtomicU64,
    samples: AtomicU64,
    histograms_dropped: AtomicU64,
    exemplars_dropped: AtomicU64,
}

struct State {
    upstream: hyper::Uri,
    /// Translations at once; memory is bounded by this times a request's cost.
    slots: Arc<tokio::sync::Semaphore>,
    client: Client<HttpConnector, Full<Bytes>>,
    stats: Stats,
}

fn reply(code: StatusCode, body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    let mut r = Response::new(Full::new(body.into()));
    *r.status_mut() = code;
    r
}

fn metrics(s: &Stats) -> String {
    let mut out = String::new();
    let mut put = |name: &str, help: &str, v: &AtomicU64| {
        out.push_str(&format!(
            "# HELP {name} {help}\n# TYPE {name} counter\n{name} {}\n",
            v.load(Relaxed)
        ));
    };
    put(
        "artemis_rw_bridge_v2_requests_total",
        "Remote write 2.0 requests translated.",
        &s.v2_requests,
    );
    put(
        "artemis_rw_bridge_v1_requests_total",
        "Remote write 1.0 requests passed through.",
        &s.v1_requests,
    );
    put(
        "artemis_rw_bridge_bad_requests_total",
        "Requests refused as undecodable.",
        &s.bad_requests,
    );
    put(
        "artemis_rw_bridge_upstream_errors_total",
        "Requests the store could not be reached for.",
        &s.upstream_errors,
    );
    put(
        "artemis_rw_bridge_upstream_non2xx_total",
        "Requests the store answered with a non-2xx status.",
        &s.upstream_non2xx,
    );
    put(
        "artemis_rw_bridge_series_total",
        "Series in translated requests.",
        &s.series,
    );
    put(
        "artemis_rw_bridge_samples_total",
        "Samples in translated requests.",
        &s.samples,
    );
    put(
        "artemis_rw_bridge_histograms_dropped_total",
        "Native histogram samples remote write 1.0 cannot carry.",
        &s.histograms_dropped,
    );
    put(
        "artemis_rw_bridge_exemplars_dropped_total",
        "Exemplars remote write 1.0 to the store does not keep.",
        &s.exemplars_dropped,
    );
    out
}

async fn handle(
    state: Arc<State>,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, std::convert::Infallible> {
    match (req.method(), req.uri().path()) {
        (&Method::GET, "/health") => return Ok(reply(StatusCode::OK, "ok\n")),
        (&Method::GET, "/metrics") => return Ok(reply(StatusCode::OK, metrics(&state.stats))),
        (&Method::POST, "/api/v1/write") => {}
        _ => return Ok(reply(StatusCode::NOT_FOUND, "not found\n")),
    }
    let v2 = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("io.prometheus.write.v2.Request"));
    // The slot is taken before the body is read and held until the store
    // answers: a request waiting for its turn holds only its connection, so
    // memory is bounded by the slots (each at most MAX_BODY plus its
    // translation), however many agents send at once. Reading first and
    // queueing after let every waiting body pile up and the bridge was
    // OOM-killed whenever the store slowed down.
    // A 1.0 body passed through takes a slot too: it is read whole as well.
    let _slot = state
        .slots
        .clone()
        .acquire_owned()
        .await
        .expect("semaphore closed");
    let body = match Limited::new(req.into_body(), MAX_BODY).collect().await {
        Ok(b) => b.to_bytes(),
        Err(e) => {
            state.stats.bad_requests.fetch_add(1, Relaxed);
            return Ok(reply(StatusCode::BAD_REQUEST, format!("body: {e}\n")));
        }
    };
    let mut counts = None;
    let body = if v2 {
        let done = tokio::task::spawn_blocking(move || convert::translate_lean(&body))
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
        match done {
            Ok((b, c)) => {
                counts = Some(c);
                Bytes::from(b)
            }
            Err(e) => {
                state.stats.bad_requests.fetch_add(1, Relaxed);
                eprintln!("{{\"level\":\"warn\",\"msg\":\"undecodable remote write 2.0 body\",\"err\":{e:?}}}");
                return Ok(reply(StatusCode::BAD_REQUEST, format!("{e}\n")));
            }
        }
    } else {
        body
    };
    let mut up = Request::new(Full::new(body));
    *up.method_mut() = Method::POST;
    *up.uri_mut() = state.upstream.clone();
    let h = up.headers_mut();
    h.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-protobuf"),
    );
    h.insert(CONTENT_ENCODING, HeaderValue::from_static("snappy"));
    h.insert(
        "X-Prometheus-Remote-Write-Version",
        HeaderValue::from_static("0.1.0"),
    );
    let res = match tokio::time::timeout(Duration::from_secs(30), state.client.request(up)).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            state.stats.upstream_errors.fetch_add(1, Relaxed);
            eprintln!(
                "{{\"level\":\"warn\",\"msg\":\"store unreachable\",\"err\":{:?}}}",
                e.to_string()
            );
            return Ok(reply(
                StatusCode::SERVICE_UNAVAILABLE,
                "store unreachable\n",
            ));
        }
        Err(_) => {
            state.stats.upstream_errors.fetch_add(1, Relaxed);
            return Ok(reply(StatusCode::GATEWAY_TIMEOUT, "store timed out\n"));
        }
    };
    let status = res.status();
    let text = res
        .into_body()
        .collect()
        .await
        .map(|b| b.to_bytes())
        .unwrap_or_default();
    if !status.is_success() {
        state.stats.upstream_non2xx.fetch_add(1, Relaxed);
        return Ok(reply(status, text));
    }
    let mut ok = reply(StatusCode::NO_CONTENT, Bytes::new());
    match counts {
        Some(c) => {
            let s = &state.stats;
            s.v2_requests.fetch_add(1, Relaxed);
            s.series.fetch_add(c.series, Relaxed);
            s.samples.fetch_add(c.samples, Relaxed);
            s.histograms_dropped.fetch_add(c.histograms, Relaxed);
            s.exemplars_dropped.fetch_add(c.exemplars, Relaxed);
            let h = ok.headers_mut();
            h.insert(
                "X-Prometheus-Remote-Write-Samples-Written",
                HeaderValue::from(c.samples),
            );
            h.insert(
                "X-Prometheus-Remote-Write-Histograms-Written",
                HeaderValue::from(0u64),
            );
            h.insert(
                "X-Prometheus-Remote-Write-Exemplars-Written",
                HeaderValue::from(0u64),
            );
        }
        None => {
            state.stats.v1_requests.fetch_add(1, Relaxed);
        }
    }
    Ok(ok)
}

fn main() {
    let slots: usize = std::env::var("ARTEMIS_BRIDGE_CONCURRENCY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);
    // As many blocking threads as translations, so their freed buffers are reused.
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(slots)
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(serve(slots));
}

async fn serve(slots: usize) {
    let listen = std::env::var("ARTEMIS_BRIDGE_LISTEN").unwrap_or_else(|_| "0.0.0.0:8490".into());
    let upstream: hyper::Uri = std::env::var("ARTEMIS_BRIDGE_UPSTREAM")
        .expect("ARTEMIS_BRIDGE_UPSTREAM is required")
        .parse()
        .expect("ARTEMIS_BRIDGE_UPSTREAM is not a URL");
    let mut connector = HttpConnector::new();
    connector.set_keepalive(Some(Duration::from_secs(60)));
    let client = Client::builder(TokioExecutor::new())
        .pool_idle_timeout(Duration::from_secs(60))
        .build(connector);
    let state = Arc::new(State {
        upstream,
        slots: Arc::new(tokio::sync::Semaphore::new(slots)),
        client,
        stats: Stats::default(),
    });
    let listener = tokio::net::TcpListener::bind(&listen)
        .await
        .expect("cannot listen");
    eprintln!("{{\"level\":\"info\",\"msg\":\"listening\",\"addr\":{listen:?}}}");
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(s) => s,
            Err(_) => continue,
        };
        let state = state.clone();
        tokio::spawn(async move {
            let svc = hyper::service::service_fn(move |req| handle(state.clone(), req));
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await;
        });
    }
}
