//! Replays a copied log's samples through a fresh TSDB again and again, each
//! lap shifted later in time, with the head window the hub uses, and prints
//! live heap bytes (counted here) and RSS every simulated hour. Memory that
//! keeps rising lap after lap is held outside the head's window.
//!
//!   cargo run --release -p artemis-metrics --example head_soak -- \
//!     <copied wal dir> <scratch dir> <laps>

use std::{collections::HashMap, path::Path};

use artemis_metrics::{
    engine::{Batch, Limits, Point, Series, StorageKind, Timestamp, Value},
    tsdb::{
        store::Store,
        wal::{Record, Wal},
    },
};
use artemis_protocol::remote_write::Label;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const HOUR: i64 = 3_600_000;

fn rss_mib() -> u64 {
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .unwrap_or(0)
        / 1024
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (source, scratch, laps) = (
        &args[1],
        Path::new(&args[2]),
        args[3].parse::<i64>().unwrap(),
    );
    let limits = Limits {
        storage: StorageKind::Tsdb,
        max_batch_series: 100_000,
        max_batch_points: 100_000,
        max_batch_bytes: 33_554_432,
        max_tenant_series: 4_000_000,
        max_total_series: 4_000_000,
        max_tenant_points: 2_000_000_000,
        max_total_points: 2_000_000_000,
        max_tenant_state_bytes: 5_368_709_120,
        max_total_state_bytes: 5_368_709_120,
        max_wal_bytes: 268_435_456,
        head_block_secs: 3_600,
        head_lag_secs: 1_800,
        ..Limits::default()
    };
    let mut store = Store::open(scratch, &["artemis".into()]).expect("store");
    store.set_head_window(HOUR, HOUR / 2);
    let mut labels: HashMap<u32, Vec<Label>> = HashMap::new();
    let mut hour = i64::MIN;
    for lap in 0..laps {
        let shift = lap * 2 * HOUR;
        Wal::open_with(source, |record| {
            match record {
                Record::Series { id, labels: l, .. } => {
                    labels.entry(id).or_insert(l);
                }
                Record::Samples { samples, .. } => {
                    let mut by_id: HashMap<u32, Vec<Point>> = HashMap::new();
                    for (id, t, v) in samples {
                        by_id.entry(id).or_default().push(Point::new(
                            Timestamp::milliseconds(t + shift),
                            Value::float(v),
                        ));
                    }
                    let mut newest = i64::MIN;
                    let series = by_id
                        .into_iter()
                        .filter_map(|(id, points)| {
                            newest = newest.max(points.last()?.timestamp?.millis);
                            Some(Series {
                                labels: labels.get(&id)?.clone(),
                                points,
                            })
                        })
                        .collect();
                    let batch = Batch {
                        tenant: "artemis".into(),
                        series,
                        metadata: vec![],
                    };
                    let _ = store.ingest(batch, &limits);
                    if newest.div_euclid(HOUR) > hour {
                        hour = newest.div_euclid(HOUR);
                        let report: HashMap<_, _> = store
                            .head_report("artemis")
                            .unwrap_or_default()
                            .into_iter()
                            .collect();
                        println!(
                            "lap {lap} hour {:>3} rss_mib {:>6} head_mib {:>6} series {:>7} slots {:>8} symbols {:>7} closed {:>8}",
                            hour % 1000,
                            rss_mib(),
                            report.get("estimated_heap").copied().unwrap_or(0) >> 20,
                            report.get("series").copied().unwrap_or(0),
                            report.get("series_slots").copied().unwrap_or(0),
                            report.get("symbols").copied().unwrap_or(0),
                            report.get("closed_chunks").copied().unwrap_or(0),
                        );
                    }
                }
                Record::Chunk { .. } => {}
            }
            Ok(())
        })
        .expect("replay");
    }
    let report: Vec<_> = store.head_report("artemis").unwrap_or_default();
    println!("{report:?}");
}
