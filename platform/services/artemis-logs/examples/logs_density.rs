//! Disk density on real log lines: reads Loki `query_range` answers (JSON,
//! one per line, fetched with `X-Loki-Response-Encoding-Flags:
//! categorize-labels` so structured metadata stays per event) on stdin, puts
//! them through the engine as the server would (ingest, a seal per data
//! 30 s, then the hourly merge), and prints bytes per line of the sealed
//! blocks and of the merged ones (the `blocks` directory: the journal is
//! bounded, blocks are what retention keeps), and the whole data directory.
//!
//!   gunzip -c sample.jsonl.gz | cargo run --release -p artemis-logs --example logs_density
//!
//! A short sample is pessimistic for the merge: in production a merged frame
//! holds up to an hour of one stream, here at most the sample's length.

use std::{
    collections::BTreeMap,
    io::{self, BufRead},
    path::Path,
};

use artemis_logs::{
    engine::{Engine, Limits},
    model::{Event, Label, Stream},
};
use serde_json::{Value, json};

const MINUTE_NS: u64 = 60_000_000_000;
/// The server seals a head at three quarters of its 200 k event limit,
/// (events or bytes); with the hub's metadata that is every few seconds.
const SEAL_NS: u64 = 10_000_000_000;

fn size(dir: &Path, skip: &str) -> u64 {
    let mut total = 0;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().contains(skip))
        {
            continue;
        }
        let meta = entry.metadata().expect("metadata");
        total += if meta.is_dir() {
            size(&path, skip)
        } else {
            meta.len()
        };
    }
    total
}

fn labels(map: &serde_json::Map<String, Value>) -> Vec<Label> {
    let mut out: Vec<Label> = map
        .iter()
        .map(|(name, value)| Label {
            name: name.clone(),
            value: value.as_str().unwrap_or_default().to_owned(),
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // stream labels -> timestamp -> events
    let mut streams: BTreeMap<Vec<(String, String)>, Vec<Event>> = BTreeMap::new();
    let (mut lines, mut line_bytes, mut metadata_bytes) = (0u64, 0u64, 0u64);
    let mut too_long = 0u64;
    for doc in io::stdin().lock().lines() {
        let doc = doc?;
        if doc.trim().is_empty() {
            continue;
        }
        let doc: Value = serde_json::from_str(&doc)?;
        for result in doc["data"]["result"].as_array().ok_or("no result")? {
            let key: Vec<(String, String)> =
                labels(result["stream"].as_object().ok_or("no stream")?)
                    .into_iter()
                    // `__stream_shard__` is Loki's own, not sent by agents.
                    .filter(|l| !l.name.starts_with("__"))
                    .map(|l| (l.name, l.value))
                    .collect();
            let events = streams.entry(key).or_default();
            for value in result["values"].as_array().ok_or("no values")? {
                let timestamp_ns: u64 = value[0].as_str().ok_or("no time")?.parse()?;
                let line = value[1].as_str().ok_or("no line")?.to_owned();
                if line.len() > artemis_logs::model::MAX_LINE_BYTES {
                    too_long += 1;
                    continue;
                }
                // `detected_level` is Loki's own guess, not sent by agents.
                let metadata = value
                    .get(2)
                    .and_then(|c| c["structuredMetadata"].as_object())
                    .map(|m| {
                        let mut m = m.clone();
                        m.remove("detected_level");
                        labels(&m)
                    })
                    .unwrap_or_default();
                lines += 1;
                line_bytes += line.len() as u64;
                metadata_bytes += metadata
                    .iter()
                    .map(|l| (l.name.len() + l.value.len()) as u64)
                    .sum::<u64>();
                events.push(Event {
                    timestamp_ns,
                    line,
                    metadata,
                });
            }
        }
    }
    let mut first = u64::MAX;
    let mut last = 0;
    for events in streams.values_mut() {
        events.sort_by_key(|e| e.timestamp_ns);
        first = first.min(events[0].timestamp_ns);
        last = last.max(events[events.len() - 1].timestamp_ns);
    }

    let dir = tempfile::tempdir()?;
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )?;
    let limits = Limits {
        max_tenant_events: 200_000,
        max_total_events: 400_000,
        max_tenant_bytes: 128 << 20,
        max_total_bytes: 256 << 20,
        max_tenant_streams: 4096,
        max_total_streams: 8192,
        max_wal_bytes: 256 << 20,
        max_visited_events: 50_000_000,
        index_labels: vec![
            "cluster".into(),
            "namespace".into(),
            "service_name".into(),
            "source".into(),
            "env".into(),
        ],
        ..Limits::default()
    };
    let mut engine = Engine::open(dir.path(), &["hub".into()], limits)?;
    // Ingest SEAL_NS of data at a time, then seal it.
    let mut at = first - first % SEAL_NS;
    let mut cursors: Vec<usize> = vec![0; streams.len()];
    let mut seals = 0;
    while at <= last {
        let until = at + SEAL_NS;
        let mut batch = vec![];
        for ((key, events), cursor) in streams.iter().zip(cursors.iter_mut()) {
            let start = *cursor;
            while *cursor < events.len() && events[*cursor].timestamp_ns < until {
                *cursor += 1;
            }
            if *cursor > start {
                batch.push(Stream {
                    labels: key
                        .iter()
                        .map(|(name, value)| Label {
                            name: name.clone(),
                            value: value.clone(),
                        })
                        .collect(),
                    events: events[start..*cursor].to_vec(),
                });
            }
        }
        // Pushes as an agent sends them: under the batch limits.
        let (mut push, mut events, mut bytes) = (Vec::new(), 0usize, 0usize);
        for stream in batch {
            for part in stream.events.chunks(1000) {
                let size: usize = part
                    .iter()
                    .map(|e| {
                        e.line.len()
                            + 16
                            + e.metadata
                                .iter()
                                .map(|l| l.name.len() + l.value.len() + 8)
                                .sum::<usize>()
                    })
                    .sum();
                if !push.is_empty()
                    && (events + part.len() > 3000 || bytes + size > 600_000 || push.len() >= 200)
                {
                    engine.ingest("hub", std::mem::take(&mut push))?;
                    (events, bytes) = (0, 0);
                }
                events += part.len();
                bytes += size;
                push.push(Stream {
                    labels: stream.labels.clone(),
                    events: part.to_vec(),
                });
            }
        }
        if !push.is_empty() {
            engine.ingest("hub", push)?;
        }
        engine.seal(until)?;
        seals += 1;
        at = until;
    }
    let sealed = size(&dir.path().join("blocks"), "\0");
    let sealed_total = size(dir.path(), "\0");
    // One event three hours later settles the sample's hours for the merge.
    engine.ingest(
        "hub",
        vec![Stream {
            labels: vec![Label {
                name: "service_name".into(),
                value: "density-clock".into(),
            }],
            events: vec![Event {
                timestamp_ns: last + 3 * 60 * MINUTE_NS,
                line: "tick".into(),
                metadata: vec![],
            }],
        }],
    )?;
    let mut merges = 0;
    while let Some(job) = engine.compaction() {
        let path = job.run()?;
        engine.finish_compaction(job, &path)?;
        merges += 1;
    }
    let merged = size(&dir.path().join("blocks"), "\0");
    let per = |bytes: u64| bytes as f64 / lines.max(1) as f64;
    println!(
        "{}",
        json!({
            "streams": streams.len(),
            "lines": lines,
            "skipped_over_line_limit": too_long,
            "seconds": (last - first) as f64 / 1e9,
            "line_bytes_per_line": per(line_bytes),
            "metadata_bytes_per_line": per(metadata_bytes),
            "seals": seals,
            "sealed_bytes_per_line": per(sealed),
            "data_dir_bytes_per_line_after_seals": per(sealed_total),
            "merges": merges,
            "merged_bytes_per_line": per(merged),
            "blocks": engine.sealed_blocks(),
        })
    );
    Ok(())
}
