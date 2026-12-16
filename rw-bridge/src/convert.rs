//! Prometheus remote write 2.0 to 1.0. The Artemis Sensor writes 2.0 (a symbol
//! table, so a request stays small); VictoriaMetrics reads only 1.0 and
//! answers a 2.0 body with 204 while storing nothing. Every label pair and
//! sample is carried over unchanged, and the series' metadata with it.
//! Exemplars, created timestamps and native histograms have no place in
//! 1.0 as VictoriaMetrics stores it; they are counted, never silently lost.

use prost::Message;

pub mod v2 {
    use prost::Message;

    #[derive(Clone, PartialEq, Message)]
    pub struct Request {
        #[prost(string, repeated, tag = "4")]
        pub symbols: Vec<String>,
        #[prost(message, repeated, tag = "5")]
        pub timeseries: Vec<TimeSeries>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct TimeSeries {
        #[prost(uint32, repeated, tag = "1")]
        pub labels_refs: Vec<u32>,
        #[prost(message, repeated, tag = "2")]
        pub samples: Vec<Sample>,
        /// Native histograms; only their count is read.
        #[prost(bytes = "vec", repeated, tag = "3")]
        pub histograms: Vec<Vec<u8>>,
        #[prost(bytes = "vec", repeated, tag = "4")]
        pub exemplars: Vec<Vec<u8>>,
        #[prost(message, optional, tag = "5")]
        pub metadata: Option<Metadata>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Sample {
        #[prost(double, tag = "1")]
        pub value: f64,
        #[prost(int64, tag = "2")]
        pub timestamp: i64,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Metadata {
        #[prost(int32, tag = "1")]
        pub r#type: i32,
        #[prost(uint32, tag = "3")]
        pub help_ref: u32,
        #[prost(uint32, tag = "4")]
        pub unit_ref: u32,
    }
}

pub mod v1 {
    use prost::Message;

    #[derive(Clone, PartialEq, Message)]
    pub struct WriteRequest {
        #[prost(message, repeated, tag = "1")]
        pub timeseries: Vec<TimeSeries>,
        #[prost(message, repeated, tag = "3")]
        pub metadata: Vec<MetricMetadata>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct TimeSeries {
        #[prost(message, repeated, tag = "1")]
        pub labels: Vec<Label>,
        #[prost(message, repeated, tag = "2")]
        pub samples: Vec<Sample>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Label {
        #[prost(string, tag = "1")]
        pub name: String,
        #[prost(string, tag = "2")]
        pub value: String,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Sample {
        #[prost(double, tag = "1")]
        pub value: f64,
        #[prost(int64, tag = "2")]
        pub timestamp: i64,
    }

    /// Same type numbers as 2.0's `Metadata.MetricType`.
    #[derive(Clone, PartialEq, Message)]
    pub struct MetricMetadata {
        #[prost(int32, tag = "1")]
        pub r#type: i32,
        #[prost(string, tag = "2")]
        pub metric_family_name: String,
        #[prost(string, tag = "4")]
        pub help: String,
        #[prost(string, tag = "5")]
        pub unit: String,
    }
}

/// What one request carried.
#[derive(Debug, Default, PartialEq)]
pub struct Counts {
    pub series: u64,
    pub samples: u64,
    pub histograms: u64,
    pub exemplars: u64,
}

/// Decodes a snappy-compressed 2.0 body and returns the snappy-compressed
/// 1.0 body with what it carried.
#[cfg(test)]
pub fn translate(body: &[u8]) -> Result<(Vec<u8>, Counts), String> {
    let raw = snap::raw::Decoder::new()
        .decompress_vec(body)
        .map_err(|e| format!("snappy: {e}"))?;
    let req = v2::Request::decode(raw.as_slice()).map_err(|e| format!("protobuf: {e}"))?;
    let (out, counts) = convert(req)?;
    let encoded = out.encode_to_vec();
    let compressed = snap::raw::Encoder::new()
        .compress_vec(&encoded)
        .map_err(|e| format!("snappy: {e}"))?;
    Ok((compressed, counts))
}

/// Like `translate`, but writes 1.0's protobuf straight from 2.0's symbol
/// table: no owned string per label, so a 4 MiB request costs a few times
/// its own size instead of one allocation per label.
pub fn translate_lean(body: &[u8]) -> Result<(Vec<u8>, Counts), String> {
    use prost::encoding::{encode_key, encode_varint, WireType};
    let raw = snap::raw::Decoder::new()
        .decompress_vec(body)
        .map_err(|e| format!("snappy: {e}"))?;
    let req = v2::Request::decode(raw.as_slice()).map_err(|e| format!("protobuf: {e}"))?;
    drop(raw);
    let symbols = &req.symbols;
    let sym = |r: u32| -> Result<&str, String> {
        symbols
            .get(r as usize)
            .map(String::as_str)
            .ok_or_else(|| format!("symbol {r} out of range ({} symbols)", symbols.len()))
    };
    let string_field = |tag: u32, s: &str, out: &mut Vec<u8>| {
        if !s.is_empty() {
            encode_key(tag, WireType::LengthDelimited, out);
            encode_varint(s.len() as u64, out);
            out.extend_from_slice(s.as_bytes());
        }
    };
    let string_len = |tag: u32, s: &str| -> usize {
        if s.is_empty() {
            0
        } else {
            prost::encoding::key_len(tag)
                + prost::encoding::encoded_len_varint(s.len() as u64)
                + s.len()
        }
    };
    let mut counts = Counts::default();
    let mut out = Vec::with_capacity(body.len() * 4);
    let mut series = Vec::new();
    let mut families = std::collections::HashSet::new();
    let mut metadata = Vec::new();
    for ts in &req.timeseries {
        if ts.labels_refs.len() % 2 != 0 {
            return Err("odd number of label refs".into());
        }
        counts.series += 1;
        counts.samples += ts.samples.len() as u64;
        counts.histograms += ts.histograms.len() as u64;
        counts.exemplars += ts.exemplars.len() as u64;
        let mut name = "";
        series.clear();
        for pair in ts.labels_refs.chunks_exact(2) {
            let (k, v) = (sym(pair[0])?, sym(pair[1])?);
            if k == "__name__" {
                name = v;
            }
            let len = string_len(1, k) + string_len(2, v);
            encode_key(1, WireType::LengthDelimited, &mut series);
            encode_varint(len as u64, &mut series);
            string_field(1, k, &mut series);
            string_field(2, v, &mut series);
        }
        if let Some(m) = &ts.metadata {
            if !name.is_empty() && m.r#type != 0 && families.insert(name) {
                metadata.push(v1::MetricMetadata {
                    r#type: m.r#type,
                    metric_family_name: name.to_string(),
                    help: sym(m.help_ref)?.to_string(),
                    unit: sym(m.unit_ref)?.to_string(),
                });
            }
        }
        if ts.samples.is_empty() {
            continue;
        }
        for s in &ts.samples {
            let smp = v1::Sample {
                value: s.value,
                timestamp: s.timestamp,
            };
            encode_key(2, WireType::LengthDelimited, &mut series);
            encode_varint(smp.encoded_len() as u64, &mut series);
            smp.encode_raw(&mut series);
        }
        encode_key(1, WireType::LengthDelimited, &mut out);
        encode_varint(series.len() as u64, &mut out);
        out.extend_from_slice(&series);
    }
    for m in &metadata {
        encode_key(3, WireType::LengthDelimited, &mut out);
        encode_varint(m.encoded_len() as u64, &mut out);
        m.encode_raw(&mut out);
    }
    let compressed = snap::raw::Encoder::new()
        .compress_vec(&out)
        .map_err(|e| format!("snappy: {e}"))?;
    Ok((compressed, counts))
}

#[cfg(test)]
pub fn convert(req: v2::Request) -> Result<(v1::WriteRequest, Counts), String> {
    let symbols = req.symbols;
    let sym = |r: u32| -> Result<&str, String> {
        symbols
            .get(r as usize)
            .map(String::as_str)
            .ok_or_else(|| format!("symbol {r} out of range ({} symbols)", symbols.len()))
    };
    let mut counts = Counts::default();
    let mut out = v1::WriteRequest {
        timeseries: Vec::with_capacity(req.timeseries.len()),
        metadata: Vec::new(),
    };
    let mut families = std::collections::HashSet::new();
    for ts in req.timeseries {
        if ts.labels_refs.len() % 2 != 0 {
            return Err("odd number of label refs".into());
        }
        let mut labels = Vec::with_capacity(ts.labels_refs.len() / 2);
        let mut name = "";
        for pair in ts.labels_refs.chunks_exact(2) {
            let (k, v) = (sym(pair[0])?, sym(pair[1])?);
            if k == "__name__" {
                name = v;
            }
            labels.push(v1::Label {
                name: k.to_string(),
                value: v.to_string(),
            });
        }
        if let Some(m) = &ts.metadata {
            if !name.is_empty() && m.r#type != 0 && families.insert(name.to_string()) {
                out.metadata.push(v1::MetricMetadata {
                    r#type: m.r#type,
                    metric_family_name: name.to_string(),
                    help: sym(m.help_ref)?.to_string(),
                    unit: sym(m.unit_ref)?.to_string(),
                });
            }
        }
        counts.series += 1;
        counts.samples += ts.samples.len() as u64;
        counts.histograms += ts.histograms.len() as u64;
        counts.exemplars += ts.exemplars.len() as u64;
        if ts.samples.is_empty() {
            continue;
        }
        out.timeseries.push(v1::TimeSeries {
            labels,
            samples: ts
                .samples
                .into_iter()
                .map(|s| v1::Sample {
                    value: s.value,
                    timestamp: s.timestamp,
                })
                .collect(),
        });
    }
    Ok((out, counts))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> v2::Request {
        v2::Request {
            symbols: [
                "",
                "__name__",
                "node_load1",
                "cluster",
                "demo-shop-dev",
                "load average",
                "x",
            ]
            .map(String::from)
            .to_vec(),
            timeseries: vec![
                v2::TimeSeries {
                    labels_refs: vec![1, 2, 3, 4],
                    samples: vec![
                        v2::Sample {
                            value: 0.5,
                            timestamp: 1000,
                        },
                        v2::Sample {
                            value: 0.7,
                            timestamp: 31000,
                        },
                    ],
                    metadata: Some(v2::Metadata {
                        r#type: 2,
                        help_ref: 5,
                        unit_ref: 0,
                    }),
                    ..Default::default()
                },
                v2::TimeSeries {
                    labels_refs: vec![1, 6],
                    samples: vec![],
                    ..Default::default()
                },
            ],
        }
    }

    #[test]
    fn carries_every_label_and_sample() {
        let (out, counts) = convert(request()).unwrap();
        assert_eq!(
            counts,
            Counts {
                series: 2,
                samples: 2,
                histograms: 0,
                exemplars: 0
            }
        );
        assert_eq!(out.timeseries.len(), 1);
        let ts = &out.timeseries[0];
        let labels: Vec<(&str, &str)> = ts
            .labels
            .iter()
            .map(|l| (l.name.as_str(), l.value.as_str()))
            .collect();
        assert_eq!(
            labels,
            vec![("__name__", "node_load1"), ("cluster", "demo-shop-dev")]
        );
        assert_eq!(
            ts.samples,
            vec![
                v1::Sample {
                    value: 0.5,
                    timestamp: 1000
                },
                v1::Sample {
                    value: 0.7,
                    timestamp: 31000
                }
            ]
        );
        assert_eq!(
            out.metadata,
            vec![v1::MetricMetadata {
                r#type: 2,
                metric_family_name: "node_load1".into(),
                help: "load average".into(),
                unit: "".into()
            }]
        );
    }

    #[test]
    fn round_trips_through_snappy() {
        let body = snap::raw::Encoder::new()
            .compress_vec(&request().encode_to_vec())
            .unwrap();
        let (out, counts) = translate(&body).unwrap();
        assert_eq!(counts.samples, 2);
        let raw = snap::raw::Decoder::new().decompress_vec(&out).unwrap();
        let req = v1::WriteRequest::decode(raw.as_slice()).unwrap();
        assert_eq!(req.timeseries.len(), 1);
        assert_eq!(req.timeseries[0].labels[1].value, "demo-shop-dev");
    }

    #[test]
    fn refuses_a_bad_symbol_ref() {
        let mut req = request();
        req.timeseries[0].labels_refs = vec![1, 99];
        assert!(convert(req).unwrap_err().contains("out of range"));
    }

    /// The agent's own encoding (crates/agent/src/remote_write.rs) has only
    /// tags 1 and 2 of TimeSeries; this decodes it the same way.
    #[test]
    fn reads_the_agent_wire_format() {
        #[derive(Clone, PartialEq, Message)]
        struct AgentSeries {
            #[prost(uint32, repeated, tag = "1")]
            labels_refs: Vec<u32>,
            #[prost(message, repeated, tag = "2")]
            samples: Vec<v2::Sample>,
        }
        #[derive(Clone, PartialEq, Message)]
        struct AgentRequest {
            #[prost(string, repeated, tag = "4")]
            symbols: Vec<String>,
            #[prost(message, repeated, tag = "5")]
            timeseries: Vec<AgentSeries>,
        }
        let a = AgentRequest {
            symbols: ["", "__name__", "up"].map(String::from).to_vec(),
            timeseries: vec![AgentSeries {
                labels_refs: vec![1, 2],
                samples: vec![v2::Sample {
                    value: 1.0,
                    timestamp: 5,
                }],
            }],
        };
        let req = v2::Request::decode(a.encode_to_vec().as_slice()).unwrap();
        let (out, _) = convert(req).unwrap();
        assert_eq!(out.timeseries[0].labels[0].value, "up");
    }
}

#[cfg(test)]
mod lean_tests {
    use super::*;

    /// The lean encoder writes the same bytes prost writes for `convert`'s output.
    #[test]
    fn lean_matches_convert() {
        let mut symbols: Vec<String> = vec!["".into(), "__name__".into(), "help".into()];
        let mut timeseries = Vec::new();
        for i in 0..500u32 {
            let base = symbols.len() as u32;
            symbols.push(format!("metric_{}", i % 7));
            symbols.push("pod".into());
            symbols.push(format!("pod-{i}"));
            symbols.push(String::new());
            timeseries.push(v2::TimeSeries {
                labels_refs: vec![1, base, base + 1, base + 2],
                samples: vec![v2::Sample {
                    value: i as f64 * 0.5,
                    timestamp: 1_700_000_000_000 + i as i64,
                }],
                metadata: Some(v2::Metadata {
                    r#type: 1 + (i % 2) as i32,
                    help_ref: 2,
                    unit_ref: 0,
                }),
                ..Default::default()
            });
        }
        timeseries.push(v2::TimeSeries {
            labels_refs: vec![1, 3],
            samples: vec![],
            ..Default::default()
        });
        let req = v2::Request {
            symbols,
            timeseries,
        };
        let body = snap::raw::Encoder::new()
            .compress_vec(&req.encode_to_vec())
            .unwrap();
        let (a, ca) = translate(&body).unwrap();
        let (b, cb) = translate_lean(&body).unwrap();
        assert_eq!(ca, cb);
        let da = snap::raw::Decoder::new().decompress_vec(&a).unwrap();
        let db = snap::raw::Decoder::new().decompress_vec(&b).unwrap();
        assert_eq!(
            v1::WriteRequest::decode(da.as_slice()).unwrap(),
            v1::WriteRequest::decode(db.as_slice()).unwrap()
        );
        assert_eq!(da, db);
    }
}
