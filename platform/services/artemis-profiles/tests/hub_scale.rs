//! Hub-scale profile ingest: ~43 profiles/s (the Artemis hub's rate, M2
//! 2026-11-26) of agent- and Alloy-shaped profiles over a simulated window,
//! with sealing, hourly merges and queries over blocks and head. Prints RSS
//! per simulated hour, bytes on disk per profile and query times; checks
//! that RSS does not grow with the profiles retained.
//!
//! Short by default (a few simulated minutes). The long run:
//!
//!   ARTEMIS_HUB_SCALE_HOURS=24 cargo test --release -p artemis-profiles \
//!     --test hub_scale -- --nocapture

use std::{path::Path, time::Instant};

use artemis_profiles::{
    engine::{Engine, Label, Limits, ProfileData},
    pprof::{Function, Line, Location, Mapping, Profile, Sample, ValueType},
    query::{MAX_SERIES_PROFILES, Range, Selection},
};
use prost::Message;

const RATE: usize = 43;
const PUSH_EVERY_S: usize = 15;
/// One series per profiled target and type: 43/s at one profile each 15 s.
const SERIES: usize = RATE * PUSH_EVERY_S;
const NODES: usize = 20;
const HOUR_NS: i64 = 3_600_000_000_000;
const BASE_NS: i64 = 1_793_491_200_000_000_000; // 2026-11-01T00:00:00Z

/// Deterministic xorshift, so every run stores the same profiles.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

struct Series {
    labels: Vec<Label>,
    target: Target,
}

fn label(name: &str, value: &str) -> Label {
    Label {
        name: name.into(),
        value: value.into(),
    }
}

/// A profiled target: its functions and a pool of 200 stacks (depth 8-60,
/// one in twenty ~290 frames, the hub's deepest). Each profile takes 40-120
/// of them and carries only the functions, locations and strings those use,
/// as real producers emit, so string tables differ between profiles.
struct Target {
    types: &'static [(&'static str, &'static str)],
    names: Vec<String>,
    files: Vec<String>,
    binary: String,
    build: String,
    pool: Vec<Vec<usize>>,
}

impl Target {
    fn new(rng: &mut Rng, service: usize, kind: usize) -> Self {
        let types: &[(&str, &str)] = match kind {
            0 | 1 => &[("cpu", "nanoseconds")],
            2 => &[("alloc_space", "bytes"), ("inuse_space", "bytes")],
            _ => &[("goroutine", "count")],
        };
        let functions = 300 + rng.below(300);
        Self {
            types,
            names: (0..functions)
                .map(|id| {
                    format!(
                        "github.com/demo/svc{service}/internal/pkg{}.(*Handler{}).Method{id}",
                        id % 17,
                        id % 5
                    )
                })
                .collect(),
            files: (0..functions)
                .map(|id| {
                    format!(
                        "/src/svc{service}/internal/pkg{}/file{}.go",
                        id % 17,
                        id % 9
                    )
                })
                .collect(),
            binary: format!("/app/svc{service}"),
            build: format!("{:040x}", service * 7919),
            pool: (0..200)
                .map(|index| {
                    let depth = if index % 20 == 0 {
                        290
                    } else {
                        8 + rng.below(52)
                    };
                    // Shared roots (main, server loop), varied leaves.
                    (0..depth)
                        .map(|level| {
                            if level + 6 >= depth {
                                level % 8
                            } else {
                                rng.below(functions)
                            }
                        })
                        .collect()
                })
                .collect(),
        }
    }

    fn profile(&self, rng: &mut Rng, time_nanos: i64) -> Vec<u8> {
        let mut strings = vec![String::new()];
        let mut index = std::collections::HashMap::<String, i64>::new();
        let mut string = |text: &str| {
            *index.entry(text.to_owned()).or_insert_with(|| {
                strings.push(text.to_owned());
                strings.len() as i64 - 1
            })
        };
        let sample_type: Vec<ValueType> = self
            .types
            .iter()
            .map(|(name, unit)| ValueType {
                r#type: string(name),
                unit: string(unit),
            })
            .collect();
        let mut ids = std::collections::BTreeMap::<usize, u64>::new();
        let mut sample = Vec::new();
        for _ in 0..40 + rng.below(80) {
            let stack = &self.pool[rng.below(self.pool.len())];
            let location_id = stack
                .iter()
                .map(|function| {
                    let fresh = ids.len() as u64 + 1;
                    *ids.entry(*function).or_insert(fresh)
                })
                .collect();
            sample.push(Sample {
                location_id,
                value: (0..self.types.len())
                    .map(|_| (1 + rng.below(100)) as i64 * 10_000_000)
                    .collect(),
                label: vec![],
            });
        }
        let mut function = Vec::new();
        let mut location = Vec::new();
        for (&index, &id) in &ids {
            let name = string(&self.names[index]);
            function.push(Function {
                id,
                name,
                system_name: name,
                filename: string(&self.files[index]),
                start_line: 10,
            });
            location.push(Location {
                id,
                mapping_id: 1,
                address: 0x40_0000 + index as u64 * 64,
                line: vec![Line {
                    function_id: id,
                    line: 20 + (index % 300) as i64,
                    column: 0,
                }],
                is_folded: false,
            });
        }
        let filename = string(&self.binary);
        let build_id = string(&self.build);
        Profile {
            period_type: Some(sample_type[0].clone()),
            sample_type,
            sample,
            mapping: vec![Mapping {
                id: 1,
                memory_start: 0x40_0000,
                memory_limit: 0x80_0000,
                filename,
                build_id,
                has_functions: true,
                ..Default::default()
            }],
            location,
            function,
            string_table: strings,
            time_nanos,
            period: 10_000_000,
            duration_nanos: PUSH_EVERY_S as i64 * 1_000_000_000,
            ..Default::default()
        }
        .encode_to_vec()
    }
}

fn catalog(rng: &mut Rng) -> Vec<Series> {
    let names = ["process_cpu", "process_cpu", "memory", "goroutine"];
    (0..SERIES)
        .map(|index| {
            let kind = index % names.len();
            let service = index / names.len();
            let node = index % NODES;
            // Agent labels, and Alloy's dotted ones (sanitized on ingest).
            let mut labels = vec![
                label("__name__", names[kind]),
                label("__delta__", "false"),
                label("service_name", &format!("demo/svc-{service}")),
                label("namespace", &format!("ns-{}", service % 12)),
                label("node", &format!("itsodw{node:02}")),
                label("pod", &format!("svc-{service}-7d9c{index:04}")),
                label("cluster", "artemis"),
            ];
            if index % 3 == 0 {
                labels.push(label("k8s.container.name", &format!("svc-{service}")));
                labels.push(label("service.version", "1.4.2"));
            }
            Series {
                labels,
                target: Target::new(rng, service, kind),
            }
        })
        .collect()
}

fn rss_mib() -> f64 {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<f64>()
        .unwrap_or(0.0)
        / 1024.0
}

fn disk_bytes(path: &Path) -> u64 {
    std::fs::read_dir(path)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| match entry.file_type() {
                    Ok(kind) if kind.is_dir() => disk_bytes(&entry.path()),
                    _ => entry.metadata().map_or(0, |meta| meta.len()),
                })
                .sum()
        })
        .unwrap_or(0)
}

#[test]
fn hub_rate_over_a_long_window_keeps_memory_bounded() {
    let hours: f64 = std::env::var("ARTEMIS_HUB_SCALE_HOURS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0.05);
    let steps = (hours * 3600.0 / PUSH_EVERY_S as f64).ceil() as usize;
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("profiles");
    let tenants = ["hub".to_owned()];
    let mut engine = Engine::open(&storage, &tenants, Limits::default()).unwrap();
    let mut rng = Rng(0x5eed_1234_abcd_0001);
    let series = catalog(&mut rng);
    let started = Instant::now();
    let rss_start = rss_mib();
    let mut stored = 0usize;
    let mut raw_bytes = 0usize;
    let mut rss = Vec::new();
    let mut next_report = HOUR_NS;
    println!(
        "{SERIES} series, {RATE} profiles/s, {hours} h simulated ({} profiles)",
        steps * SERIES
    );
    println!("hour  profiles  rss_mib  head  blocks  index_kib  disk_mib  wall_s");
    for step in 0..steps {
        let push_time = BASE_NS + (step * PUSH_EVERY_S) as i64 * 1_000_000_000;
        // One push per node per 15 s, its targets spread over the interval.
        for node in 0..NODES {
            let rows: Vec<ProfileData> = series
                .iter()
                .enumerate()
                .filter(|(index, _)| index % NODES == node)
                .map(|(index, series)| {
                    let time = push_time + (index % PUSH_EVERY_S) as i64 * 1_000_000_000;
                    let pprof = series.target.profile(&mut rng, time);
                    raw_bytes += pprof.len();
                    ProfileData {
                        labels: series.labels.clone(),
                        pprof: pprof.into(),
                    }
                })
                .collect();
            stored += engine.ingest("hub", rows, i64::MAX).unwrap();
        }
        // Maintenance once a simulated minute: merge what is settled.
        if step % 4 == 3 {
            while let Some(job) = engine.compaction() {
                let path = job.run().unwrap();
                engine.finish_compaction(job, &path).unwrap();
            }
        }
        let elapsed = push_time - BASE_NS + PUSH_EVERY_S as i64 * 1_000_000_000;
        if elapsed >= next_report || step + 1 == steps {
            next_report += HOUR_NS;
            let footprint = engine.footprint();
            let now = rss_mib();
            rss.push(now);
            println!(
                "{:>4.1}  {stored:>8}  {now:>7.1}  {:>4}  {:>6}  {:>9}  {:>8.1}  {:>6.1}",
                elapsed as f64 / HOUR_NS as f64,
                footprint.head_profiles,
                footprint.blocks,
                footprint.block_heap_bytes / 1024,
                disk_bytes(&storage) as f64 / (1 << 20) as f64,
                started.elapsed().as_secs_f64(),
            );
        }
    }
    let wall = started.elapsed().as_secs_f64();
    assert_eq!(stored, steps * SERIES, "every profile accepted");
    let end = BASE_NS + (steps * PUSH_EVERY_S) as i64 * 1_000_000_000;
    let disk = disk_bytes(&storage);
    println!(
        "ingest: {stored} profiles in {wall:.1} s ({:.0}/s, {:.0}x real time); raw {:.1} KiB/profile, disk {:.0} B/profile ({:.1}x)",
        stored as f64 / wall,
        (steps * PUSH_EVERY_S) as f64 / wall,
        raw_bytes as f64 / stored as f64 / 1024.0,
        disk as f64 / stored as f64,
        raw_bytes as f64 / disk as f64
    );

    // Queries over the last hour and the whole window, blocks and head.
    let last_hour = Range::nanos((end - HOUR_NS).max(BASE_NS), end).unwrap();
    let whole = Range::nanos(BASE_NS, end).unwrap();
    let cpu = "process_cpu:cpu:nanoseconds:cpu:nanoseconds".to_owned();
    let timed = |what: &str, run: &mut dyn FnMut() -> usize| {
        let began = Instant::now();
        let count = run();
        println!(
            "{what}: {count} profiles in {:.0} ms",
            began.elapsed().as_secs_f64() * 1000.0
        );
        count
    };
    let merged = timed("merge, one service, last hour", &mut || {
        let selection = Selection::new(
            last_hour,
            r#"{service_name="demo/svc-3"}"#,
            cpu.clone(),
            vec![],
        )
        .unwrap();
        let snapshot = selection.snapshot(&engine, "hub").unwrap();
        let (stacks, count) = selection.merge(&snapshot).unwrap();
        assert!(stacks.total > 0);
        count
    });
    let hour_steps = (last_hour.end - last_hour.start) / (PUSH_EVERY_S as i64 * 1_000_000_000);
    // svc-3 has two process_cpu targets (kinds 0 and 1 of four).
    assert!(
        (merged as i64 - 2 * hour_steps).abs() <= 2,
        "{merged} vs {hour_steps}"
    );
    timed("series totals, all CPU, whole window", &mut || {
        let selection = Selection::new(whole, "{}", cpu.clone(), vec![]).unwrap();
        let snapshot = selection.snapshot(&engine, "hub").unwrap();
        let mut total = 0i128;
        let count = selection
            .visit(&snapshot, MAX_SERIES_PROFILES, |_, index, entry| {
                total += i128::from(entry.totals[index]);
                Ok(())
            })
            .unwrap();
        let cpu_series = series
            .iter()
            .filter(|series| series.labels[0].value == "process_cpu")
            .count();
        assert_eq!(count, cpu_series * steps);
        count
    });
    timed("discovery, whole window", &mut || {
        let snapshot = engine.snapshot("hub", whole.start, whole.end).unwrap();
        let keys = snapshot.series();
        assert_eq!(keys.len(), SERIES);
        // Dotted Alloy names arrive sanitized.
        assert!(keys.iter().any(|key| {
            key.labels
                .iter()
                .any(|label| label.name == "k8s_container_name")
        }));
        keys.len()
    });

    // Bounded memory: RSS after the first hour does not keep growing with
    // the profiles retained. Allow the block index (~80 bytes a frame and
    // its postings) and allocator noise.
    let peak = rss.iter().copied().fold(0.0, f64::max);
    println!(
        "rss: start {rss_start:.1} MiB, after first report {:.1} MiB, peak {peak:.1} MiB, end {:.1} MiB",
        rss[0],
        rss[rss.len() - 1]
    );
    assert!(
        peak < 600.0,
        "RSS {peak:.1} MiB is not below Pyroscope's 0.6 GiB"
    );
    if rss.len() >= 4 {
        let settled = rss[1];
        let last = rss[rss.len() - 1];
        assert!(
            last < settled * 1.5 + 64.0,
            "RSS grows with retained profiles: {settled:.1} -> {last:.1} MiB"
        );
    }
}
