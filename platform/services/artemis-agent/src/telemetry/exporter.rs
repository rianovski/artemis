use std::{
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use artemis_config::{MetricsConfig, MetricsProtocol};
use artemis_protocol::remote_write;
use bytes::Bytes;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceResponse;
use prost::Message;
use reqwest::{
    Client, StatusCode,
    header::{AUTHORIZATION, HeaderValue},
};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::{pipeline::InitError, stats::Stats};

pub use artemis_protocol::{decompress, response_bytes, retry_delay, retryable};

pub const MAX_EXPORT_RESPONSE: usize = 65_536;

pub fn client(config: &MetricsConfig) -> Result<Client, InitError> {
    verified_client(
        config.limits.export_timeout_ms,
        config.exporter_ca_file.as_deref(),
    )
}

pub(crate) fn verified_client(
    timeout_ms: u64,
    ca_file: Option<&Path>,
) -> Result<Client, InitError> {
    let mut builder = artemis_protocol::verified_client_builder(timeout_ms);
    if let Some(path) = ca_file {
        let pem = artemis_config::read_config(path).map_err(|_| InitError::Trust)?;
        let certificates =
            reqwest::Certificate::from_pem_bundle(pem.as_bytes()).map_err(|_| InitError::Trust)?;
        if certificates.is_empty() {
            return Err(InitError::Trust);
        }
        for certificate in certificates {
            builder = builder.add_root_certificate(certificate);
        }
    }
    Ok(builder.build()?)
}

pub(crate) fn bearer_header(env: Option<&str>) -> Result<Option<HeaderValue>, InitError> {
    env.map(|name| {
        let token = Zeroizing::new(std::env::var(name).map_err(|_| InitError::Credentials)?);
        artemis_auth::hash_token(token.as_bytes()).ok_or(InitError::Credentials)?;
        let source = Zeroizing::new(format!("Bearer {}", token.as_str()));
        let mut value =
            HeaderValue::from_str(source.as_str()).map_err(|_| InitError::Credentials)?;
        value.set_sensitive(true);
        Ok(value)
    })
    .transpose()
}

pub struct Exporter {
    config: MetricsConfig,
    client: Client,
    authorization: Option<HeaderValue>,
    stats: Arc<Stats>,
}

pub(super) enum Delivery {
    Final,
    Retry(Option<Duration>),
}

impl Exporter {
    pub fn new(
        config: MetricsConfig,
        client: Client,
        stats: Arc<Stats>,
    ) -> Result<Self, InitError> {
        let authorization = bearer_header(config.exporter_token_env.as_deref())?;
        Ok(Self {
            config,
            client,
            authorization,
            stats,
        })
    }

    pub(super) fn spool_identity(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(b"artemis-metrics-spool-v1\0");
        hash.update([u8::from(
            self.config.exporter_protocol == MetricsProtocol::PrometheusRemoteWrite,
        )]);
        hash.update(self.config.exporter_url.as_str().as_bytes());
        hash.update([0]);
        if let Some(header) = &self.authorization {
            hash.update(header.as_bytes());
        }
        format!("{:x}", hash.finalize())
    }

    pub async fn export(&self, bytes: Bytes, samples: usize) {
        self.deliver(bytes, samples).await;
    }

    pub(super) async fn deliver(&self, bytes: Bytes, samples: usize) -> Delivery {
        let remote = self.config.exporter_protocol == MetricsProtocol::PrometheusRemoteWrite;
        let bytes = if remote {
            match remote_write::compress(&bytes) {
                Ok(bytes) => Bytes::from(bytes),
                Err(_) => {
                    self.record_export(samples, 0);
                    return Delivery::Final;
                }
            }
        } else {
            bytes
        };
        let mut exported = None;
        let mut delivery = Delivery::Final;
        for attempt in 0..self.config.limits.export_attempts {
            delivery = Delivery::Final;
            self.stats.export_attempts.fetch_add(1, Ordering::Relaxed);
            let mut request = self
                .client
                .post(self.config.exporter_url.clone())
                .header("content-type", "application/x-protobuf")
                .body(bytes.clone());
            request = if remote {
                request
                    .header("content-encoding", "snappy")
                    .header("x-prometheus-remote-write-version", "0.1.0")
                    .header(
                        "user-agent",
                        concat!("artemis-agent/", env!("CARGO_PKG_VERSION")),
                    )
            } else {
                request.header("accept-encoding", "gzip")
            };
            if let Some(authorization) = &self.authorization {
                request = request.header(AUTHORIZATION, authorization.clone());
            }
            let response = request.send().await;
            let retry_after = match response {
                Ok(response) if remote && response.status().is_success() => {
                    exported = Some(samples);
                    break;
                }
                Ok(response) if !remote && response.status() == StatusCode::OK => {
                    let content_type = response
                        .headers()
                        .get("content-type")
                        .and_then(|value| value.to_str().ok());
                    if content_type
                        .and_then(|value| value.split(';').next())
                        .map(str::trim)
                        != Some("application/x-protobuf")
                    {
                        break;
                    }
                    match response_bytes(response, MAX_EXPORT_RESPONSE).await {
                        Ok(body) => {
                            let Ok(response) =
                                ExportMetricsServiceResponse::decode(body.as_slice())
                            else {
                                break;
                            };
                            match response.partial_success {
                                Some(partial)
                                    if partial.rejected_data_points >= 0
                                        && partial.rejected_data_points as usize <= samples =>
                                {
                                    exported =
                                        Some(samples - partial.rejected_data_points as usize);
                                    if partial.rejected_data_points > 0 {
                                        tracing::warn!(
                                            rejected_samples = partial.rejected_data_points,
                                            "downstream partially rejected batch; not retrying"
                                        );
                                    }
                                }
                                None => exported = Some(samples),
                                _ => {}
                            }
                            break;
                        }
                        Err("response transport error") => None,
                        Err(_) => break,
                    }
                }
                Ok(response)
                    if retryable(response.status())
                        || (remote && response.status().is_server_error()) =>
                {
                    response
                        .headers()
                        .get("retry-after")
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned)
                }
                Err(error)
                    if error.is_connect()
                        || error.is_timeout()
                        || error.is_request()
                        || error.is_body() =>
                {
                    None
                }
                _ => break,
            };
            delivery = Delivery::Retry(
                retry_after
                    .as_deref()
                    .and_then(artemis_protocol::retry_after),
            );
            self.stats.export_healthy.store(false, Ordering::Relaxed);
            if attempt + 1 == self.config.limits.export_attempts {
                break;
            }
            let Some(delay) = retry_delay(
                retry_after.as_deref(),
                self.config.limits.retry_backoff_ms,
                self.config.limits.retry_max_delay_ms,
                attempt,
            ) else {
                break;
            };
            self.stats.export_retries.fetch_add(1, Ordering::Relaxed);
            tokio::time::sleep(delay).await;
        }
        if matches!(delivery, Delivery::Retry(_)) && self.config.spool_dir.is_some() {
            self.stats.export_healthy.store(false, Ordering::Relaxed);
            self.stats.export_failures.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(
                pending_samples = samples,
                "metrics export unacknowledged; batch retained in spool"
            );
        } else {
            self.record_export(samples, exported.unwrap_or(0));
        }
        delivery
    }

    fn record_export(&self, samples: usize, exported: usize) {
        self.stats
            .exported_samples
            .fetch_add(exported as u64, Ordering::Relaxed);
        self.stats
            .export_healthy
            .store(exported == samples, Ordering::Relaxed);
        if exported < samples {
            self.stats
                .dropped_samples
                .fetch_add((samples - exported) as u64, Ordering::Relaxed);
            self.stats.export_failures.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(
                dropped_samples = samples - exported,
                "metrics export failed or partially rejected after retry policy"
            );
        }
    }
}
