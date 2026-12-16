use std::{
    sync::atomic::Ordering,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use artemis_config::ScrapeTarget;
use reqwest::Client;
use tokio::sync::watch;

use super::{exporter::response_bytes, pipeline::Ingest, prometheus};

pub async fn run(
    ingest: Ingest,
    client: Client,
    target: ScrapeTarget,
    mut stop: watch::Receiver<bool>,
) {
    let mut interval = tokio::time::interval(Duration::from_millis(target.interval_ms));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let instance = match target.url.port_or_known_default() {
        Some(port) => format!("{}:{port}", target.url.host_str().unwrap_or_default()),
        None => return,
    };
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            _ = interval.tick() => {}
        }
        let scrape = async {
            let _permit = ingest
                .request_permit()
                .map_err(|_| "inflight request budget exhausted")?;
            let response = client
                .get(target.url.clone())
                .header("accept", "text/plain;version=0.0.4;escaping=underscores")
                .header("accept-encoding", "gzip")
                .send()
                .await
                .map_err(|_| "scrape transport failure")?;
            if response.status() != reqwest::StatusCode::OK {
                return Err("scrape returned non-200 status");
            }
            let kind = response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .ok_or("missing scrape content type")?;
            if kind.split(';').next().map(str::trim) != Some("text/plain") {
                return Err("unsupported scrape format");
            }
            let bytes = response_bytes(response, ingest.config().limits.max_request_bytes).await?;
            let text = std::str::from_utf8(&bytes).map_err(|_| "scrape is not UTF-8")?;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| "clock precedes epoch")?
                .as_nanos();
            let now = u64::try_from(now).map_err(|_| "clock exceeds OTLP timestamp range")?;
            let request = prometheus::parse_with_relabel(
                text,
                now,
                &target.job,
                &instance,
                ingest.config().limits.batch_samples,
                &target.metric_relabel_configs,
            )
            .map_err(|_| "invalid or unsupported scrape payload")?;
            ingest
                .admit_request(request)
                .await
                .map_err(|_| "scrape batch rejected by pipeline")?;
            Ok::<(), &str>(())
        };
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            result = tokio::time::timeout(Duration::from_millis(ingest.config().limits.request_timeout_ms), scrape) => {
                if !matches!(result, Ok(Ok(()))) {
                    ingest.stats().scrape_failures.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!("scrape failed validation, transport, timeout, or admission");
                }
            }
        }
    }
}
