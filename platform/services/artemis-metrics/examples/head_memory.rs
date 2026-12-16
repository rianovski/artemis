//! RSS per active series in the R4 head, with the hub's series shapes.
//!
//!   cargo run --release -p artemis-metrics --example head_memory -- \
//!     tests/hub-compare/results/hub-profile.json 1000000 120
//!
//! Arguments: profile, series, samples per series (120 = one hour at 30 s).

use std::collections::BTreeMap;

use artemis_metrics::tsdb::head::Head;
use artemis_protocol::remote_write::Label;

#[derive(serde::Deserialize)]
struct Template {
    labels: BTreeMap<String, String>,
    seed: u64,
}

fn rss_bytes() -> u64 {
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .unwrap_or(0)
        * 1024
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let templates: Vec<Template> =
        serde_json::from_slice(&std::fs::read(&args[1]).expect("profile")).expect("profile json");
    let series: u64 = args[2].parse().expect("series");
    let samples: u64 = args[3].parse().expect("samples");
    let before = rss_bytes();
    let mut head = Head::new();
    let mut ids = Vec::with_capacity(series as usize);
    for slot in 0..series {
        let template = &templates[(slot % templates.len() as u64) as usize];
        let mut labels: Vec<Label> = template
            .labels
            .iter()
            .filter(|(name, _)| *name != "instance")
            .map(|(name, value)| Label {
                name: name.clone(),
                value: value.clone(),
            })
            .collect();
        labels.push(Label {
            name: "instance".into(),
            value: format!("hubload-{slot}-0"),
        });
        labels.sort_by(|a, b| a.name.cmp(&b.name));
        ids.push((head.get_or_create(&labels), template.seed + slot));
    }
    let start = std::time::Instant::now();
    for step in 0..samples {
        for (id, seed) in &ids {
            let t = 1_700_000_000_000 + (step * 30_000 + (step * seed) % 7) as i64;
            let v = match seed % 3 {
                0 => ((1 + seed % 7) * step + seed) as f64,
                1 => ((seed * 7) % 100 + (step / 4) % 10) as f64,
                _ => 1.0,
            };
            head.append(*id, t, v).expect("append");
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    let after = rss_bytes();
    println!(
        "{{\"series\":{series},\"samples_per_series\":{samples},\"rss_mib\":{:.0},\"rss_bytes_per_series\":{:.0},\"estimated_heap_bytes_per_series\":{:.0},\"appends_per_s\":{:.0}}}",
        (after - before) as f64 / 1048576.0,
        (after - before) as f64 / series as f64,
        head.heap_bytes() as f64 / series as f64,
        (series * samples) as f64 / elapsed,
    );
}
