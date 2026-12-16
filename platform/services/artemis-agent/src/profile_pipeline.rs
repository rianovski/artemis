use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};

#[cfg(unix)]
use artemis_config::ProfileKind;
use artemis_config::{ProfileTarget, ProfilesConfig};
#[cfg(unix)]
use artemis_protocol::pprof::{MAX_PROFILE_BYTES, Profile};
use artemis_protocol::{response_bytes, retry_delay, retryable};
use bytes::Bytes;
use reqwest::{Client, StatusCode, header};
use serde::Deserialize;
use tokio::{
    sync::watch,
    task::{JoinError, JoinHandle, JoinSet},
};

use crate::telemetry::{
    exporter::{bearer_header, verified_client},
    pipeline::InitError,
};

#[derive(Clone)]
pub struct ProfileStatus(Arc<Stats>);

struct Stats {
    targets_ready: Vec<AtomicBool>,
    captured: AtomicU64,
    capture_failures: AtomicU64,
    exported: AtomicU64,
    export_failures: AtomicU64,
    retries: AtomicU64,
}

impl ProfileStatus {
    pub(crate) fn ready(&self) -> bool {
        self.0.targets_ready.iter().all(|ready| ready.load(Relaxed))
    }

    pub(crate) fn metrics(&self) -> String {
        let stats = &self.0;
        format!(
            "artemis_profile_captured_total {}\n\
             artemis_profile_capture_failures_total {}\n\
             artemis_profile_exported_total {}\n\
             artemis_profile_export_failures_total {}\n\
             artemis_profile_export_retries_total {}\n",
            stats.captured.load(Relaxed),
            stats.capture_failures.load(Relaxed),
            stats.exported.load(Relaxed),
            stats.export_failures.load(Relaxed),
            stats.retries.load(Relaxed),
        )
    }
}

pub struct ProfilePipeline {
    pub status: ProfileStatus,
    stop: watch::Sender<bool>,
    task: JoinHandle<Result<(), JoinError>>,
}

impl ProfilePipeline {
    pub fn start(config: ProfilesConfig) -> Result<Self, InitError> {
        config.validate()?;
        let client = verified_client(2_000, config.exporter_ca_file.as_deref())?;
        let authorization =
            bearer_header(Some(&config.exporter_token_env))?.ok_or(InitError::Credentials)?;
        let stats = Arc::new(Stats {
            targets_ready: config
                .target
                .iter()
                .map(|_| AtomicBool::new(true))
                .collect(),
            captured: AtomicU64::new(0),
            capture_failures: AtomicU64::new(0),
            exported: AtomicU64::new(0),
            export_failures: AtomicU64::new(0),
            retries: AtomicU64::new(0),
        });
        let status = ProfileStatus(stats.clone());
        let (stop, receiver) = watch::channel(false);
        let task = tokio::spawn(async move {
            let mut tasks = JoinSet::new();
            for (index, target) in config.target.into_iter().enumerate() {
                let mut endpoint = config.exporter_url.clone();
                endpoint
                    .query_pairs_mut()
                    .append_pair("name", target.kind.profile_name())
                    .append_pair("service_name", &target.service_name);
                let exporter = Exporter {
                    endpoint,
                    client: client.clone(),
                    authorization: authorization.clone(),
                };
                tasks.spawn(run_target(
                    index,
                    target,
                    exporter,
                    stats.clone(),
                    receiver.clone(),
                ));
            }
            while let Some(result) = tasks.join_next().await {
                result?;
            }
            Ok(())
        });
        Ok(Self { status, stop, task })
    }

    pub fn begin_shutdown(&self) {
        self.stop.send_replace(true);
    }

    pub async fn wait(&mut self) -> Result<(), JoinError> {
        (&mut self.task).await?
    }

    pub fn abort(&self) {
        self.task.abort();
    }
}

impl Drop for ProfilePipeline {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn run_target(
    index: usize,
    target: ProfileTarget,
    exporter: Exporter,
    stats: Arc<Stats>,
    mut stop: watch::Receiver<bool>,
) {
    let mut ticks = tokio::time::interval(Duration::from_secs(target.interval_secs));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => return,
            _ = ticks.tick() => {}
        }
        let frame = tokio::select! {
            biased;
            _ = stop.changed() => return,
            result = capture(&target) => result,
        };
        let frame = match frame {
            Ok(frame) => frame,
            Err(reason) => {
                stats.targets_ready[index].store(false, Relaxed);
                stats.capture_failures.fetch_add(1, Relaxed);
                tracing::warn!(target_index = index, reason, "profile capture failed");
                continue;
            }
        };
        stats.captured.fetch_add(1, Relaxed);
        let delivered = exporter.send(frame, &stats.retries).await;
        stats.targets_ready[index].store(delivered, Relaxed);
        if delivered {
            stats.exported.fetch_add(1, Relaxed);
        } else {
            stats.export_failures.fetch_add(1, Relaxed);
            tracing::warn!(target_index = index, "profile export failed");
        }
    }
}

#[cfg(unix)]
async fn capture(target: &ProfileTarget) -> Result<Bytes, &'static str> {
    use tokio::{io::AsyncReadExt, net::UnixStream, time::timeout};

    let bytes = timeout(Duration::from_secs(target.capture_timeout_secs), async {
        let socket = UnixStream::connect(&target.socket)
            .await
            .map_err(|_| "collector socket unavailable")?;
        let mut frame = Vec::new();
        socket
            .take((MAX_PROFILE_BYTES + 1) as u64)
            .read_to_end(&mut frame)
            .await
            .map_err(|_| "collector socket read failed")?;
        Ok::<_, &'static str>(frame)
    })
    .await
    .map_err(|_| "collector deadline exceeded")??;
    validate_frame(&bytes, target.kind)?;
    Ok(Bytes::from(bytes))
}

#[cfg(not(unix))]
async fn capture(_: &ProfileTarget) -> Result<Bytes, &'static str> {
    Err("collector requires a Unix socket")
}

#[cfg(unix)]
fn validate_frame(bytes: &[u8], kind: ProfileKind) -> Result<(), &'static str> {
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return Err("collector did not return gzip pprof");
    }
    let (_, profile) = Profile::parse(bytes)?;
    let [count, time] = profile.sample_type.as_slice() else {
        return Err("collector returned unexpected pprof sample types");
    };
    if profile.value_type(count)? != ("samples", "count")
        || profile.value_type(time)? != (kind.sample_type(), "nanoseconds")
        || profile.sample.is_empty()
        || profile.time_nanos == 0
        || profile.duration_nanos == 0
    {
        return Err("collector returned an empty or mismatched profile");
    }
    Ok(())
}

struct Exporter {
    endpoint: url::Url,
    client: Client,
    authorization: header::HeaderValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ack {
    inserted: u8,
}

impl Exporter {
    async fn send(&self, frame: Bytes, retries: &AtomicU64) -> bool {
        for attempt in 0..3 {
            let response = self
                .client
                .post(self.endpoint.clone())
                .header(header::AUTHORIZATION, self.authorization.clone())
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .body(frame.clone())
                .send()
                .await;
            let retry_after = match response {
                Ok(response) if response.status() == StatusCode::OK => {
                    match response_bytes(response, 256).await {
                        Ok(bytes) => {
                            return serde_json::from_slice::<Ack>(&bytes)
                                .is_ok_and(|ack| ack.inserted <= 1);
                        }
                        Err("response transport error") => None,
                        Err(_) => return false,
                    }
                }
                Ok(response) if retryable(response.status()) => response
                    .headers()
                    .get(header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned),
                Err(error) if error.is_connect() || error.is_timeout() || error.is_request() => {
                    None
                }
                _ => return false,
            };
            if attempt == 2 {
                break;
            }
            let Some(delay) = retry_delay(retry_after.as_deref(), 100, 1_000, attempt) else {
                break;
            };
            retries.fetch_add(1, Relaxed);
            tokio::time::sleep(delay).await;
        }
        false
    }
}
