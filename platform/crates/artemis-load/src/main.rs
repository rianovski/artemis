//! Hub-scale load driver (R4): Prometheus remote-write 1.0 traffic shaped
//! like the Artemis hub's, sent unchanged to one or more targets.
//!
//! A profile (written by `tests/hub-compare/hub_profile.py` from the hub's
//! query corpus) lists series templates. The driver repeats them until it has
//! `--series` slots and writes each slot every `series / rate` seconds. Every
//! slot lives `series / churn-per-hour` hours under one identity, its phase
//! spread over that lifetime, so exactly `--churn-per-hour` new series appear
//! each hour without keeping any state. `--speedup` runs data time faster
//! than wall time (accelerated retention tests); it then ends at now.
//!
//!   artemis-hub-load --profile p.json --target URL [--header 'K: V'] ...
//!     [--series 1190000] [--rate 156000] [--churn-per-hour 150000]
//!     [--duration-secs 600] [--speedup 1] [--workers 16]
//!     [--batch-samples 10000] [--report out.json]

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use artemis_protocol::remote_write::{Label, Sample, TimeSeries, WriteRequest};
use prost::Message;
use serde::Deserialize;

#[derive(Deserialize)]
struct Template {
    labels: BTreeMap<String, String>,
    kind: String,
    seed: u64,
}

struct Target {
    url: String,
    headers: Vec<(String, String)>,
    stats: Stats,
}

#[derive(Default)]
struct Stats {
    requests: AtomicU64,
    failures: AtomicU64,
    samples: AtomicU64,
    /// Latency histogram, 1 ms buckets up to 60 s.
    latency_ms: Vec<AtomicU64>,
    statuses: std::sync::Mutex<BTreeMap<String, u64>>,
}

struct Options {
    profile: String,
    targets: Vec<Target>,
    series: u64,
    rate: f64,
    churn_per_hour: f64,
    duration_secs: f64,
    speedup: f64,
    workers: u64,
    batch_samples: usize,
    report: Option<String>,
}

fn usage(message: &str) -> ! {
    eprintln!("artemis-hub-load: {message}");
    eprintln!(
        "usage: artemis-hub-load --profile FILE --target URL [--header 'Name: value'] ... \
         [--series N] [--rate SAMPLES_PER_S] [--churn-per-hour N] [--duration-secs S] \
         [--speedup K] [--workers N] [--batch-samples N] [--report FILE]"
    );
    std::process::exit(2)
}

fn options() -> Options {
    let mut args = std::env::args().skip(1);
    let mut o = Options {
        profile: String::new(),
        targets: vec![],
        series: 1_190_000,
        rate: 156_000.0,
        churn_per_hour: 150_000.0,
        duration_secs: 600.0,
        speedup: 1.0,
        workers: 16,
        batch_samples: 10_000,
        report: None,
    };
    let number = |v: Option<String>, name: &str| -> f64 {
        v.and_then(|v| v.parse().ok())
            .filter(|n: &f64| n.is_finite() && *n >= 0.0)
            .unwrap_or_else(|| usage(&format!("{name} needs a number")))
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--profile" => o.profile = args.next().unwrap_or_else(|| usage("--profile")),
            "--target" => o.targets.push(Target {
                url: args.next().unwrap_or_else(|| usage("--target")),
                headers: vec![],
                stats: Stats {
                    latency_ms: (0..=60_000).map(|_| AtomicU64::new(0)).collect(),
                    ..Default::default()
                },
            }),
            "--header" => {
                let value = args.next().unwrap_or_else(|| usage("--header"));
                let (name, value) = value
                    .split_once(':')
                    .unwrap_or_else(|| usage("--header takes 'Name: value'"));
                o.targets
                    .last_mut()
                    .unwrap_or_else(|| usage("--header follows its --target"))
                    .headers
                    .push((name.trim().into(), value.trim().into()));
            }
            "--series" => o.series = number(args.next(), "--series") as u64,
            "--rate" => o.rate = number(args.next(), "--rate"),
            "--churn-per-hour" => o.churn_per_hour = number(args.next(), "--churn-per-hour"),
            "--duration-secs" => o.duration_secs = number(args.next(), "--duration-secs"),
            "--speedup" => o.speedup = number(args.next(), "--speedup"),
            "--workers" => o.workers = number(args.next(), "--workers") as u64,
            "--batch-samples" => o.batch_samples = number(args.next(), "--batch-samples") as usize,
            "--report" => o.report = args.next(),
            _ => usage(&format!("unknown argument {arg}")),
        }
    }
    if o.profile.is_empty() || o.targets.is_empty() {
        usage("--profile and at least one --target are required");
    }
    if o.series == 0 || o.rate <= 0.0 || o.speedup <= 0.0 || o.workers == 0 || o.batch_samples == 0
    {
        usage("series, rate, speedup, workers and batch-samples must be positive");
    }
    o
}

/// The slot's identity generation at a data time, and when it began.
fn generation(slot: u64, lifetime_ms: f64, series: u64, at_ms: i64) -> (u64, f64) {
    if !lifetime_ms.is_finite() {
        return (0, f64::NEG_INFINITY);
    }
    let offset = lifetime_ms * slot as f64 / series as f64;
    let g = ((at_ms as f64 + offset) / lifetime_ms).floor();
    (g as u64, g * lifetime_ms - offset)
}

fn value(kind: &str, seed: u64, steps: u64) -> f64 {
    match kind {
        "info" => 1.0,
        "counter" | "histogram" => ((1 + seed % 7) * steps + seed) as f64,
        _ => ((seed * 7) % 100 + (steps / 4) % 10) as f64,
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

async fn send(
    client: reqwest::Client,
    targets: Arc<Vec<Target>>,
    index: usize,
    body: bytes::Bytes,
    samples: u64,
) {
    let target = &targets[index];
    let mut request = client
        .post(&target.url)
        .header("Content-Type", "application/x-protobuf")
        .header("Content-Encoding", "snappy")
        .header("X-Prometheus-Remote-Write-Version", "0.1.0");
    for (name, value) in &target.headers {
        request = request.header(name, value);
    }
    let started = Instant::now();
    let outcome = request.body(body).send().await;
    let ms = started.elapsed().as_millis().min(60_000) as usize;
    target.stats.latency_ms[ms].fetch_add(1, Ordering::Relaxed);
    target.stats.requests.fetch_add(1, Ordering::Relaxed);
    let status = match outcome {
        Ok(response) if response.status().is_success() => {
            target.stats.samples.fetch_add(samples, Ordering::Relaxed);
            return;
        }
        Ok(response) => response.status().as_u16().to_string(),
        Err(e) if e.is_timeout() => "timeout".into(),
        Err(_) => "connect".into(),
    };
    target.stats.failures.fetch_add(1, Ordering::Relaxed);
    *target
        .stats
        .statuses
        .lock()
        .expect("status lock")
        .entry(status)
        .or_default() += 1;
}

struct Plan {
    templates: Vec<Template>,
    series: u64,
    interval_ms: f64,
    lifetime_ms: f64,
    start_ms: i64,
    steps: u64,
    speedup: f64,
    batch_samples: usize,
}

/// One worker: slots `worker, worker + workers, …`, step after step, paced
/// so that step k is sent when wall time reaches it.
async fn worker(
    worker: u64,
    workers: u64,
    plan: Arc<Plan>,
    targets: Arc<Vec<Target>>,
    client: reqwest::Client,
    lag_ms: Arc<AtomicU64>,
    began: Instant,
) {
    let templates = plan.templates.len() as u64;
    let mut encoder = snap::raw::Encoder::new();
    for step in 0..plan.steps {
        let due = Duration::from_secs_f64(step as f64 * plan.interval_ms / 1000.0 / plan.speedup);
        let elapsed = began.elapsed();
        if elapsed < due {
            tokio::time::sleep(due - elapsed).await;
        } else {
            lag_ms.fetch_max((elapsed - due).as_millis() as u64, Ordering::Relaxed);
        }
        let mut batch = WriteRequest::default();
        let mut count = 0usize;
        let mut slot = worker;
        while slot < plan.series {
            let phase = plan.interval_ms * slot as f64 / plan.series as f64;
            let at = plan.start_ms + (step as f64 * plan.interval_ms + phase) as i64;
            let (generation, born) = generation(slot, plan.lifetime_ms, plan.series, at);
            let template = &plan.templates[(slot % templates) as usize];
            let mut labels: Vec<Label> = template
                .labels
                .iter()
                .map(|(name, value)| Label {
                    name: name.clone(),
                    value: if name == "instance" {
                        format!("hubload-{slot}-{generation}")
                    } else {
                        value.clone()
                    },
                })
                .collect();
            if !template.labels.contains_key("instance") {
                labels.push(Label {
                    name: "instance".into(),
                    value: format!("hubload-{slot}-{generation}"),
                });
                labels.sort_by(|a, b| a.name.cmp(&b.name));
            }
            let age_steps = if born.is_finite() {
                ((at as f64 - born) / plan.interval_ms).max(0.0) as u64
            } else {
                step
            };
            batch.timeseries.push(TimeSeries {
                labels,
                samples: vec![Sample {
                    value: Some(value(&template.kind, template.seed + slot, age_steps)),
                    timestamp: at,
                }],
                ..Default::default()
            });
            count += 1;
            slot += workers;
            if count >= plan.batch_samples || slot >= plan.series {
                let raw = batch.encode_to_vec();
                let body = bytes::Bytes::from(encoder.compress_vec(&raw).expect("snappy"));
                let mut sends = tokio::task::JoinSet::new();
                for index in 0..targets.len() {
                    sends.spawn(send(
                        client.clone(),
                        targets.clone(),
                        index,
                        body.clone(),
                        count as u64,
                    ));
                }
                sends.join_all().await;
                batch.timeseries.clear();
                count = 0;
            }
        }
    }
}

fn percentile(histogram: &[u64], total: u64, q: f64) -> u64 {
    let rank = (total as f64 * q).ceil() as u64;
    let mut seen = 0;
    for (ms, count) in histogram.iter().enumerate() {
        seen += count;
        if seen >= rank.max(1) {
            return ms as u64;
        }
    }
    histogram.len() as u64
}

#[tokio::main]
async fn main() {
    artemis_protocol::install_crypto_provider();
    let o = options();
    let templates: Vec<Template> = serde_json::from_slice(
        &std::fs::read(&o.profile).unwrap_or_else(|e| usage(&format!("reading profile: {e}"))),
    )
    .unwrap_or_else(|e| usage(&format!("profile: {e}")));
    if templates.is_empty() {
        usage("profile has no series");
    }
    let interval_ms = o.series as f64 / o.rate * 1000.0;
    let lifetime_ms = if o.churn_per_hour > 0.0 {
        o.series as f64 / o.churn_per_hour * 3_600_000.0
    } else {
        f64::INFINITY
    };
    let data_ms = o.duration_secs * o.speedup * 1000.0;
    let steps = (data_ms / interval_ms).ceil().max(1.0) as u64;
    let start_ms = if o.speedup > 1.0 {
        now_ms() - data_ms as i64
    } else {
        now_ms()
    };
    let plan = Arc::new(Plan {
        templates,
        series: o.series,
        interval_ms,
        lifetime_ms,
        start_ms,
        steps,
        speedup: o.speedup,
        batch_samples: o.batch_samples,
    });
    let targets = Arc::new(o.targets);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .pool_max_idle_per_host(o.workers as usize)
        .build()
        .expect("http client");
    let lag = Arc::new(AtomicU64::new(0));
    let began = Instant::now();
    eprintln!(
        "artemis-hub-load: {} series from {} templates, {:.1} s interval, {} steps, churn lifetime {:.1} h",
        o.series,
        plan.templates.len(),
        interval_ms / 1000.0,
        steps,
        lifetime_ms / 3_600_000.0
    );
    let tasks: Vec<_> = (0..o.workers)
        .map(|w| {
            tokio::spawn(worker(
                w,
                o.workers,
                plan.clone(),
                targets.clone(),
                client.clone(),
                lag.clone(),
                began,
            ))
        })
        .collect();
    for task in tasks {
        task.await.expect("worker");
    }
    let wall = began.elapsed().as_secs_f64();
    let report = serde_json::json!({
        "series": o.series,
        "templates": plan.templates.len(),
        "target_rate": o.rate,
        "interval_s": interval_ms / 1000.0,
        "churn_per_hour": o.churn_per_hour,
        "speedup": o.speedup,
        "data_hours": data_ms / 3_600_000.0,
        "wall_s": wall,
        "max_lag_ms": lag.load(Ordering::Relaxed),
        "targets": targets.iter().map(|t| {
            let histogram: Vec<u64> = t.stats.latency_ms.iter().map(|c| c.load(Ordering::Relaxed)).collect();
            let requests = t.stats.requests.load(Ordering::Relaxed);
            let samples = t.stats.samples.load(Ordering::Relaxed);
            serde_json::json!({
                "url": t.url,
                "requests": requests,
                "failures": t.stats.failures.load(Ordering::Relaxed),
                "failure_kinds": *t.stats.statuses.lock().expect("status lock"),
                "samples_accepted": samples,
                "accepted_per_s": samples as f64 / wall,
                "latency_ms": {
                    "p50": percentile(&histogram, requests, 0.5),
                    "p99": percentile(&histogram, requests, 0.99),
                    "max": percentile(&histogram, requests, 1.0),
                },
            })
        }).collect::<Vec<_>>(),
    });
    let text = serde_json::to_string_pretty(&report).expect("report");
    println!("{text}");
    if let Some(path) = o.report {
        std::fs::write(&path, text + "\n").unwrap_or_else(|e| usage(&format!("report: {e}")));
    }
}
