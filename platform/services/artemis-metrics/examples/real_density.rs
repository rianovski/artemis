//! Disk density on real data: reads a VictoriaMetrics `/api/v1/export`
//! stream (JSON lines) on stdin, writes it as one TSDB block, and prints the
//! bytes per sample of the block's chunks file next to Gorilla alone (the
//! chunk lengths before the zstd frames), and the time to read it all back. The index is also given per series, because a short export
//! inflates its share: a 24-hour block spreads it over many more samples.
//!
//!   gunzip -c export.json.gz | cargo run --release -p artemis-metrics --example real_density -- NAME

use std::io::{self, BufRead};

use artemis_metrics::tsdb::block::{self, SeriesData};
use artemis_protocol::remote_write::Label;
use serde_json::{Value, json};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let name = std::env::args().nth(1).unwrap_or_else(|| "sample".into());
    let mut series = Vec::new();
    let mut samples = 0u64;
    for line in io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let row: Value = serde_json::from_str(&line)?;
        let mut labels: Vec<Label> = row["metric"]
            .as_object()
            .ok_or("no metric")?
            .iter()
            .map(|(k, v)| Label {
                name: k.clone(),
                value: v.as_str().unwrap_or_default().to_owned(),
            })
            .collect();
        labels.sort_by(|a, b| a.name.cmp(&b.name));
        let times = row["timestamps"].as_array().ok_or("no timestamps")?;
        let values = row["values"].as_array().ok_or("no values")?;
        let mut points: Vec<(i64, f64)> = times
            .iter()
            .zip(values)
            .filter_map(|(t, v)| {
                let value = match v {
                    Value::Number(n) => n.as_f64(),
                    Value::String(s) => s.parse().ok(),
                    _ => None,
                };
                Some((t.as_i64()?, value?))
            })
            .collect();
        points.sort_by_key(|p| p.0);
        points.dedup_by_key(|p| p.0);
        samples += points.len() as u64;
        series.push(SeriesData {
            labels,
            samples: points,
        });
    }
    let count = series.len() as u64;
    let dir = tempfile::tempdir()?;
    let block = block::write(dir.path(), "density", 1, series)?.ok_or("empty export")?;
    let size = |file: &str| std::fs::metadata(block.join(file)).map_or(0, |m| m.len());
    let (chunks, index) = (size("chunks"), size("index"));
    // Gorilla alone: the chunk lengths the index lists, before the frames.
    let opened = block::Block::open(&block)?;
    let mut gorilla = 0u64;
    let started = std::time::Instant::now();
    for offset in opened.all_series()? {
        let (_, metas) = opened.series(offset)?;
        gorilla += metas.iter().map(|m| u64::from(m.len)).sum::<u64>();
        opened.samples(&metas, i64::MIN, i64::MAX)?;
    }
    let read_all = started.elapsed();
    let per = |bytes: u64| bytes as f64 / samples.max(1) as f64;
    println!(
        "{}",
        json!({
            "name": name,
            "block_version": opened.meta().version,
            "series": count,
            "samples": samples,
            "samples_per_series": samples as f64 / count.max(1) as f64,
            "gorilla_bytes_per_sample": per(gorilla),
            "chunks_bytes_per_sample": per(chunks),
            "chunks_bytes": chunks,
            "index_bytes_per_series": index as f64 / count.max(1) as f64,
            "read_all_ms": read_all.as_secs_f64() * 1000.0,
        })
    );
    Ok(())
}
