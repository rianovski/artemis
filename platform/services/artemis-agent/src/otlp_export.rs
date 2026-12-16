use bytes::Bytes;
use reqwest::{
    Client, StatusCode,
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue},
};
use std::time::Duration;

use crate::telemetry::exporter::{response_bytes, retry_delay, retryable};

const MAX_RESPONSE_BYTES: usize = 65_536;

pub(crate) struct Retry {
    pub(crate) attempts: usize,
    pub(crate) backoff_ms: u64,
    pub(crate) max_delay_ms: u64,
}

pub(crate) struct OtlpExporter {
    pub(crate) client: Client,
    pub(crate) endpoint: url::Url,
    pub(crate) authorization: Option<HeaderValue>,
    pub(crate) retry: Retry,
}

#[derive(Default)]
pub(crate) struct Outcome {
    pub(crate) accepted: u64,
    pub(crate) retries: u64,
    pub(crate) deferred: Option<Duration>,
}

impl OtlpExporter {
    pub(crate) async fn send(
        &self,
        body: Bytes,
        count: u64,
        rejected: impl Fn(&[u8]) -> Option<i64>,
    ) -> Outcome {
        let mut outcome = Outcome::default();
        for attempt in 0..self.retry.attempts {
            let mut request = self
                .client
                .post(self.endpoint.clone())
                .header(CONTENT_TYPE, artemis_protocol::PROTOBUF)
                .header("accept-encoding", "gzip")
                .body(body.clone());
            if let Some(authorization) = &self.authorization {
                request = request.header(AUTHORIZATION, authorization.clone());
            }
            let retry_after = match request.send().await {
                Ok(response) if response.status() == StatusCode::OK => {
                    let content_type = response
                        .headers()
                        .get(CONTENT_TYPE)
                        .and_then(|value| value.to_str().ok());
                    if content_type
                        .and_then(|value| value.split(';').next())
                        .map(str::trim)
                        != Some(artemis_protocol::PROTOBUF)
                    {
                        break;
                    }
                    match response_bytes(response, MAX_RESPONSE_BYTES).await {
                        Ok(bytes) => {
                            outcome.accepted = rejected(&bytes)
                                .and_then(|value| u64::try_from(value).ok())
                                .and_then(|value| count.checked_sub(value))
                                .unwrap_or(0);
                            break;
                        }
                        Err("response transport error") => None,
                        Err(_) => break,
                    }
                }
                Ok(response) if retryable(response.status()) => response
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned),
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
            let deferred = || {
                retry_after
                    .as_deref()
                    .and_then(artemis_protocol::retry_after)
                    .unwrap_or_default()
            };
            if attempt + 1 == self.retry.attempts {
                outcome.deferred = Some(deferred());
                break;
            }
            let Some(delay) = retry_delay(
                retry_after.as_deref(),
                self.retry.backoff_ms,
                self.retry.max_delay_ms,
                attempt,
            ) else {
                outcome.deferred = Some(deferred());
                break;
            };
            outcome.retries += 1;
            tokio::time::sleep(delay).await;
        }
        outcome
    }
}
