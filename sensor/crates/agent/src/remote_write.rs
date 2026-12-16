//! Prometheus remote write 2.0 (H2): the agent's metrics straight into the
//! hub's Prometheus, without the hub's OTLP-to-Prometheus bridge. 2.0 sends
//! every label string once per request (a symbol table), so a request is
//! about as small as the gzipped OTLP it replaces; 1.0 repeats them and
//! allows only snappy.
//!
//! Every series is written with the labels it gets today through the
//! bridge, so it keeps its identity and its history:
//!
//! - the datapoint attributes (`Identity::common`, then the series' own);
//! - the resource attributes with dots as underscores (`service_name`,
//!   `service_instance_id`), as `resource_to_telemetry_conversion` does;
//! - `exported_job`/`exported_instance` from `service.name` and
//!   `service.instance.id`: the bridge exposes them as `job`/`instance`, and
//!   Prometheus renames them when it scrapes;
//! - `otel_scope_name` (not `otel_scope_version`: a release must not start new series);
//! - the scrape's own labels, `job`, `instance` and `collector_hub`
//!   (`ARTEMIS_REMOTE_WRITE_LABELS`).
//!
//! Plus the bridge's `target_info` series, and minus what the bridge
//! drops: a series whose own label repeats one the bridge adds (a module's
//! `otel_scope_*`, the profiler's per-target `service_name`). Counters go
//! as their samples, as
//! today (the bridge saw them as gauges too).

use crate::model::Out;
use crate::otlp::Identity;
use prost::Message;
use std::collections::HashMap;

/// Today's scrape labels: hub Prometheus's `unified-agent` job.
pub const HUB_LABELS: &str = "job=unified-agent,instance=127.0.0.1:19091,collector_hub=artemis-hub";

/// A request stays under this many uncompressed bytes; Prometheus decodes a
/// request whole.
const MAX_REQUEST: usize = 4 << 20;

#[derive(Clone, PartialEq, Message)]
pub struct Sample {
    #[prost(double, tag = "1")]
    pub value: f64,
    #[prost(int64, tag = "2")]
    pub timestamp: i64,
}

/// `io.prometheus.write.v2.TimeSeries`: labels as pairs of symbol refs.
#[derive(Clone, PartialEq, Message)]
pub struct TimeSeries {
    #[prost(uint32, repeated, tag = "1")]
    pub labels_refs: Vec<u32>,
    #[prost(message, repeated, tag = "2")]
    pub samples: Vec<Sample>,
}

/// `io.prometheus.write.v2.Request`, which the series and symbols are
/// encoded into field by field (read back in tests).
#[cfg(test)]
#[derive(Clone, PartialEq, Message)]
pub struct Request {
    #[prost(string, repeated, tag = "4")]
    pub symbols: Vec<String>,
    #[prost(message, repeated, tag = "5")]
    pub timeseries: Vec<TimeSeries>,
}

/// An OTel attribute key as a Prometheus label name.
fn sanitize(key: &str) -> String {
    let mut s: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if s.starts_with(|c: char| c.is_ascii_digit()) {
        s.insert_str(0, "key_");
    }
    s
}

/// `name=value,...` pairs.
pub fn parse_labels(s: &str) -> Vec<(String, String)> {
    s.split(',')
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            Some((k.trim().to_string(), v.trim().to_string()))
        })
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

/// Builds a cycle's write requests family by family, like `otlp::Encoder`.
pub struct Encoder {
    /// Labels every series carries, before its own.
    base: Vec<(String, String)>,
    /// Labels the bridge adds itself; a series carrying one is dropped.
    reserved: Vec<String>,
    timestamp: i64,
    /// The current request's symbol table; the first symbol is "".
    symbols: Vec<String>,
    refs: HashMap<String, u32>,
    symbol_bytes: usize,
    series: Vec<u8>,
    done: Vec<Vec<u8>>,
}

impl Encoder {
    pub fn new(id: &Identity, hub: &[(String, String)], now_ms: i64) -> Encoder {
        let mut base: Vec<(String, String)> = Vec::new();
        let mut put = |k: String, v: String| {
            if !v.is_empty() && !base.iter().any(|(n, _)| *n == k) {
                base.push((k, v));
            }
        };
        for (k, v) in &id.common {
            put(sanitize(k), v.clone());
        }
        for (k, v) in &id.resource {
            put(sanitize(k), v.clone());
        }
        let attr = |key: &str| {
            id.resource
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        put("exported_job".into(), attr("service.name"));
        put("exported_instance".into(), attr("service.instance.id"));
        put("otel_scope_name".into(), "artemis-sensor".into());
        // No otel_scope_version: the agent's version in every series' labels
        // started new series at each release, and increase() over a range that
        // spans one counted a counter's whole value again (a database showed
        // 32 deadlocks that never happened). The version is on target_info.
        let mut reserved: Vec<String> = id.resource.iter().map(|(k, _)| sanitize(k)).collect();
        reserved.extend(["otel_scope_name".into(), "otel_scope_version".into()]);
        let mut e = Encoder {
            base,
            reserved,
            timestamp: now_ms,
            symbols: vec![String::new()],
            refs: HashMap::from([(String::new(), 0)]),
            symbol_bytes: 0,
            series: Vec::new(),
            done: Vec::new(),
        };
        // The scrape's labels win over the series' own, as with
        // honor_labels: false.
        for (k, v) in hub {
            e.base.retain(|(n, _)| n != k);
            e.base.push((k.clone(), v.clone()));
        }
        let mut info: Vec<(String, String)> = e
            .base
            .iter()
            .filter(|(k, _)| {
                hub.iter().any(|(h, _)| h == k) || k == "exported_job" || k == "exported_instance"
            })
            .cloned()
            .collect();
        info.push(("__name__".into(), "target_info".into()));
        e.write(info, 1.0);
        e
    }

    fn symbol(&mut self, s: &str) -> u32 {
        if let Some(&r) = self.refs.get(s) {
            return r;
        }
        let r = self.symbols.len() as u32;
        self.symbols.push(s.to_string());
        self.refs.insert(s.to_string(), r);
        self.symbol_bytes += s.len() + 2;
        r
    }

    fn write(&mut self, mut labels: Vec<(String, String)>, value: f64) {
        labels.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut labels_refs = Vec::with_capacity(labels.len() * 2);
        for (name, value) in &labels {
            labels_refs.push(self.symbol(name));
            labels_refs.push(self.symbol(value));
        }
        let ts = TimeSeries {
            labels_refs,
            samples: vec![Sample {
                value,
                timestamp: self.timestamp,
            }],
        };
        // Request field 5, one TimeSeries at a time.
        prost::encoding::message::encode(5, &ts, &mut self.series);
        if self.series.len() + self.symbol_bytes >= MAX_REQUEST {
            self.flush();
        }
    }

    /// Closes the current request: its symbols (field 4), then its series.
    fn flush(&mut self) {
        let mut body = Vec::with_capacity(self.symbol_bytes + self.series.len());
        for s in &self.symbols {
            prost::encoding::string::encode(4, s, &mut body);
        }
        body.append(&mut self.series);
        self.done.push(body);
        self.symbols.truncate(1);
        self.refs.clear();
        self.refs.insert(String::new(), 0);
        self.symbol_bytes = 0;
    }

    pub fn add(&mut self, out: Out) {
        for (name, family) in out.flattened().families {
            for (labels, value) in family.points {
                // The bridge's exporter drops a series whose own label
                // repeats one it adds itself (a module's `otel_scope_name`,
                // the profiler's per-target `service_name`): duplicate
                // label names. The hub has never had them.
                if labels
                    .iter()
                    .any(|(k, _)| self.reserved.iter().any(|r| r == k))
                {
                    continue;
                }
                let mut all = self.base.clone();
                for (k, v) in labels.iter().filter(|(_, v)| !v.is_empty()) {
                    // A series label wins over a common one, but not over
                    // the scrape's.
                    if let Some(slot) = all.iter_mut().find(|(n, _)| n == k) {
                        if !HUB_KEYS.contains(&slot.0.as_str()) {
                            slot.1 = v.clone();
                        }
                    } else {
                        all.push((k.to_string(), v.clone()));
                    }
                }
                all.push(("__name__".into(), name.clone()));
                self.write(all, value);
            }
        }
    }

    /// The snappy-compressed request bodies.
    pub fn finish(mut self) -> Vec<Vec<u8>> {
        if !self.series.is_empty() {
            self.flush();
        }
        self.done
            .into_iter()
            .map(|b| {
                snap::raw::Encoder::new()
                    .compress_vec(&b)
                    .unwrap_or_default()
            })
            .collect()
    }
}

const HUB_KEYS: [&str; 3] = ["job", "instance", "collector_hub"];

/// Where a cycle's metrics go: OTLP to the hub's bridge, or remote write
/// (`ARTEMIS_METRICS_WRITE=remote`, to `ARTEMIS_REMOTE_WRITE_ENDPOINT`).
pub enum Batch<'a> {
    Otlp(crate::otlp::Encoder<'a>),
    Remote(Encoder),
}

impl<'a> Batch<'a> {
    /// `remote`: the scrape labels to write with, when writing remotely.
    pub fn new(
        id: &'a Identity,
        remote: Option<&[(String, String)]>,
        now_ns: u64,
        start_ns: u64,
    ) -> Batch<'a> {
        match remote {
            Some(hub) => Batch::Remote(Encoder::new(id, hub, (now_ns / 1_000_000) as i64)),
            None => Batch::Otlp(crate::otlp::Encoder::new(id, now_ns, start_ns)),
        }
    }

    pub fn add(&mut self, out: Out) {
        match self {
            Batch::Otlp(e) => e.add(out),
            Batch::Remote(e) => e.add(out),
        }
    }

    /// The request bodies, compressed for their exporter.
    pub fn finish(self) -> Vec<Vec<u8>> {
        match self {
            Batch::Otlp(e) => vec![crate::export::gzip(&e.finish())],
            Batch::Remote(e) => e.finish(),
        }
    }
}

/// The scrape labels to write with, or None for OTLP.
pub fn mode() -> Option<Vec<(String, String)>> {
    let write = std::env::var("ARTEMIS_METRICS_WRITE").unwrap_or_default();
    (write == "remote").then(|| {
        parse_labels(
            &std::env::var("ARTEMIS_REMOTE_WRITE_LABELS").unwrap_or_else(|_| HUB_LABELS.into()),
        )
    })
}

/// The metrics exporter for `remote`: remote write or the hub's OTLP.
pub fn exporter(
    remote: bool,
    endpoint: &str,
    files: crate::export::TlsFiles,
) -> Result<crate::export::Exporter, String> {
    if remote {
        let url = std::env::var("ARTEMIS_REMOTE_WRITE_ENDPOINT").unwrap_or_else(|_| {
            format!(
                "{}/agent/prom/write",
                endpoint
                    .trim_end_matches('/')
                    .trim_end_matches("/agent/otlp")
            )
        });
        Ok(crate::export::Exporter::new(&url, "", files)?.remote_write())
    } else {
        crate::export::Exporter::new(endpoint, "/v1/metrics", files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(bodies: Vec<Vec<u8>>) -> Vec<Vec<(String, String)>> {
        bodies
            .iter()
            .flat_map(|b| {
                let raw = snap::raw::Decoder::new().decompress_vec(b).unwrap();
                let r = Request::decode(raw.as_slice()).unwrap();
                assert_eq!(r.symbols[0], "");
                r.timeseries
                    .into_iter()
                    .map(|t| {
                        t.labels_refs
                            .chunks(2)
                            .map(|p| {
                                (
                                    r.symbols[p[0] as usize].clone(),
                                    r.symbols[p[1] as usize].clone(),
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[test]
    fn series_carry_the_labels_the_bridge_gives_them() {
        let id = Identity {
            common: vec![("cluster", "lab-vm".into()), ("node", "n1".into())],
            resource: vec![
                ("service.name", "artemis-sensor".into()),
                ("service.instance.id", "n1".into()),
            ],
            typed_counters: false,
        };
        let mut e = Encoder::new(&id, &parse_labels(HUB_LABELS), 1000);
        let mut out = Out::default();
        out.counter(
            "node_cpu_seconds_total",
            crate::labels!("cpu" => "0", "mode" => "idle", "job" => "x"),
            5.0,
        );
        let mut module = Out::default();
        module.counter(
            "agent_trace_cache_hits_total",
            crate::labels!("otel_scope_name" => "pyroscope.ebpf"),
            1.0,
        );
        let mut profiler = Out::default();
        profiler.counter(
            "pyroscope_ebpf_pprofs_total",
            crate::labels!("service_name" => "ebpf/vm/java"),
            1.0,
        );
        e.add(module);
        e.add(profiler);
        e.add(out);
        let series = decode(e.finish());
        assert_eq!(series.len(), 2);
        let get = |s: &Vec<(String, String)>, k: &str| {
            s.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
        };
        let info = series
            .iter()
            .find(|s| get(s, "__name__").as_deref() == Some("target_info"))
            .unwrap();
        assert_eq!(get(info, "exported_job").as_deref(), Some("artemis-sensor"));
        assert_eq!(get(info, "cluster"), None);
        let cpu = series
            .iter()
            .find(|s| get(s, "__name__").as_deref() == Some("node_cpu_seconds_total"))
            .unwrap();
        let names: Vec<&str> = cpu.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "__name__",
                "cluster",
                "collector_hub",
                "cpu",
                "exported_instance",
                "exported_job",
                "instance",
                "job",
                "mode",
                "node",
                "otel_scope_name",
                "service_instance_id",
                "service_name",
            ]
        );
        assert_eq!(get(cpu, "job").as_deref(), Some("unified-agent"));
        assert_eq!(get(cpu, "instance").as_deref(), Some("127.0.0.1:19091"));
    }
}
