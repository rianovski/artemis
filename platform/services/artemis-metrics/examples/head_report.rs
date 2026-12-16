//! Opens a copied metrics data directory (the one holding `tsdb/`), replays
//! its log and prints where the head's memory goes, with RSS.
//!
//!   cargo run --release -p artemis-metrics --example head_report -- <dir> <tenant>

use artemis_metrics::tsdb::store::Store;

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
    let before = rss_bytes();
    let start = std::time::Instant::now();
    let mut store = Store::open(std::path::Path::new(&args[1]), &[args[2].clone()]).expect("open");
    let elapsed = start.elapsed().as_secs_f64();
    let rss = rss_bytes() - before;
    println!("replay_s {elapsed:.1}");
    println!("rss {rss}");
    for (name, value) in store.head_report(&args[2]).expect("tenant") {
        println!("{name} {value}");
    }
    if std::env::var("CHECKPOINT").is_ok() {
        let start = std::time::Instant::now();
        store.checkpoint().expect("checkpoint");
        println!("checkpoint_s {:.1}", start.elapsed().as_secs_f64());
    }
    if let Ok(secs) = std::env::var("HOLD_S") {
        println!("pid {}", std::process::id());
        std::thread::sleep(std::time::Duration::from_secs(secs.parse().unwrap_or(60)));
    }
    drop(store);
}
