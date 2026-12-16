use std::{hint::black_box, io, process::Command, time::Instant};

use artemis_metrics::engine::{Engine, Limits};
use artemis_protocol::remote_write::{Label, Sample, TimeSeries, WriteRequest};
use artemis_storage::{Journal, Options, Source};
use serde_json::json;
use sha2::{Digest, Sha256};

#[derive(Clone, Copy)]
enum Codec {
    Raw,
    Lz4,
    Zstd,
}
impl Codec {
    fn name(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Lz4 => "lz4_flex_0.14.0_block",
            Self::Zstd => "zstd_0.14.3_level_3",
        }
    }
    fn encode(self, bytes: &[u8]) -> io::Result<Vec<u8>> {
        match self {
            Self::Raw => Ok(bytes.to_vec()),
            Self::Lz4 => Ok(lz4_flex::block::compress_prepend_size(bytes)),
            Self::Zstd => zstd::stream::encode_all(bytes, 3),
        }
    }
    fn decode(self, bytes: &[u8]) -> io::Result<Vec<u8>> {
        match self {
            Self::Raw => Ok(bytes.to_vec()),
            Self::Lz4 => {
                lz4_flex::block::decompress_size_prepended(bytes).map_err(io::Error::other)
            }
            Self::Zstd => zstd::stream::decode_all(bytes),
        }
    }
}
fn label(name: &str, value: impl ToString) -> Label {
    Label {
        name: name.into(),
        value: value.to_string(),
    }
}

fn corpus(pattern: &str) -> Result<Vec<Vec<u8>>, Box<dyn std::error::Error>> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().join("metrics");
    let mut engine = Engine::open(&root, &["compression".into()], Limits::default())?;
    let mut random = 0x1234_5678_9abc_def0u64;
    for offset in (0..192).step_by(16) {
        let mut timeseries = Vec::new();
        for series in 0..256 {
            let mut samples = Vec::new();
            for step in offset..offset + 16 {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                let value = match pattern {
                    "counters" => (series * 10_000 + step) as f64,
                    "gauges" => ((series * 17 + step * 7) % 1024) as f64 / 7.0,
                    _ => f64::from_bits(random),
                };
                samples.push(Sample {
                    value: Some(value),
                    timestamp: 1_700_000_000_000 + step as i64 * 1_000,
                });
            }
            timeseries.push(TimeSeries {
                labels: vec![
                    label("__name__", format!("benchmark_{pattern}")),
                    label("instance", format!("host-{}", series / 8)),
                    label("job", "codec-comparison"),
                    label("region", format!("region-{}", series % 4)),
                    label("series", series),
                ],
                samples,
                exemplars: vec![],
                histograms: vec![],
            });
        }
        assert_eq!(
            engine.remote_write(
                "compression",
                WriteRequest {
                    timeseries,
                    metadata: vec![]
                }
            )?,
            4096
        );
    }
    assert_eq!(engine.accounting("compression")?.points, 49_152);
    engine.checkpoint()?;
    drop(engine);
    let mut blocks = Vec::new();
    let _journal = Journal::open(root, "metrics", Options::default(), |record| {
        if matches!(record.source, Source::Snapshot { .. }) {
            blocks.push(record.payload.to_vec());
        }
        Ok(())
    })?;
    assert!(!blocks.is_empty());
    Ok(blocks)
}

fn cpu_ticks() -> Option<u64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let fields: Vec<_> = stat.rsplit_once(") ")?.1.split_whitespace().collect();
    Some(fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?)
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let iterations = 100usize;
    let mut results = Vec::new();
    for pattern in ["counters", "gauges", "float_bits"] {
        let blocks = corpus(pattern)?;
        let raw_bytes: usize = blocks.iter().map(Vec::len).sum();
        let mut hash = Sha256::new();
        for block in &blocks {
            hash.update((block.len() as u64).to_le_bytes());
            hash.update(block);
        }
        let checksum = format!("{:x}", hash.finalize());
        for codec in [Codec::Raw, Codec::Lz4, Codec::Zstd] {
            let encoded = blocks
                .iter()
                .map(|block| codec.encode(block))
                .collect::<Result<Vec<_>, _>>()?;
            for (block, encoded) in blocks.iter().zip(&encoded) {
                assert_eq!(codec.decode(encoded)?, *block);
            }
            let encoded_bytes: usize = encoded.iter().map(Vec::len).sum();
            for trial in 0..5 {
                let encode_cpu = cpu_ticks();
                let start = Instant::now();
                for _ in 0..iterations {
                    for block in &blocks {
                        black_box(codec.encode(black_box(block))?);
                    }
                }
                let encode_wall_ns = start.elapsed().as_nanos();
                let encode_cpu_ticks = cpu_ticks().zip(encode_cpu).map(|(end, start)| end - start);
                let decode_cpu = cpu_ticks();
                let start = Instant::now();
                for _ in 0..iterations {
                    for block in &encoded {
                        black_box(codec.decode(black_box(block))?);
                    }
                }
                let decode_wall_ns = start.elapsed().as_nanos();
                let decode_cpu_ticks = cpu_ticks().zip(decode_cpu).map(|(end, start)| end - start);
                results.push(json!({"pattern":pattern,"codec":codec.name(),"trial":trial,"iterations":iterations,"blocks":blocks.len(),"points":49152,"raw_bytes":raw_bytes,"encoded_bytes":encoded_bytes,"corpus_sha256":checksum,"encode_wall_ns":encode_wall_ns,"decode_wall_ns":decode_wall_ns,"encode_cpu_ticks":encode_cpu_ticks,"decode_cpu_ticks":decode_cpu_ticks}));
            }
        }
    }
    let compiler = Command::new("rustc").arg("--version").output()?;
    let clock = Command::new("getconf").arg("CLK_TCK").output()?;
    println!(
        "{}",
        serde_json::to_string(
            &json!({"rustc":String::from_utf8_lossy(&compiler.stdout).trim(),"clock_ticks_per_second":String::from_utf8_lossy(&clock.stdout).trim(),"dataset":"actual metrics application checkpoint payloads replayed through Journal","codec_roundtrip":"verified before timing","results":results})
        )?
    );
    Ok(())
}
