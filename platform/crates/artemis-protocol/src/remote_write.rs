//! Prometheus remote-write 1.0 wire bindings, based on the Apache-2.0 Prometheus
//! prompb schema (Prometheus Team, 2016/2017). Unsupported message fields retain
//! their bytes so a receiver can reject them rather than silently acknowledge loss.

use prost::Message;
use thiserror::Error;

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
    #[prost(bytes = "vec", repeated, tag = "3")]
    pub exemplars: Vec<Vec<u8>>,
    #[prost(bytes = "vec", repeated, tag = "4")]
    pub histograms: Vec<Vec<u8>>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Message)]
pub struct Label {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub value: String,
}

#[derive(Clone, Copy, PartialEq, Message)]
pub struct Sample {
    // Presence is wire-compatible with proto3 double and preserves explicitly
    // encoded -0. Missing value means the standard proto3 default, +0.
    #[prost(double, optional, tag = "1")]
    pub value: Option<f64>,
    #[prost(int64, tag = "2")]
    pub timestamp: i64,
}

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

#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum RemoteWriteError {
    #[error("invalid raw Snappy block")]
    Snappy,
    #[error("decoded remote-write body exceeds byte limit")]
    TooLarge,
    #[error("malformed remote-write protobuf")]
    Protobuf,
}

pub fn is_v1_content_type(source: &str) -> bool {
    let mut pieces = source.split(';').map(str::trim);
    pieces.next() == Some("application/x-protobuf")
        && pieces.all(|piece| {
            matches!(
                piece,
                "proto=prometheus.WriteRequest" | "proto=\"prometheus.WriteRequest\""
            )
        })
}

pub fn decoded_length(bytes: &[u8], maximum: usize) -> Result<usize, RemoteWriteError> {
    let length = snap::raw::decompress_len(bytes).map_err(|_| RemoteWriteError::Snappy)?;
    if length > maximum {
        return Err(RemoteWriteError::TooLarge);
    }
    Ok(length)
}

pub fn decode(bytes: &[u8], maximum: usize) -> Result<WriteRequest, RemoteWriteError> {
    decoded_length(bytes, maximum)?;
    let decoded = snap::raw::Decoder::new()
        .decompress_vec(bytes)
        .map_err(|_| RemoteWriteError::Snappy)?;
    WriteRequest::decode(decoded.as_slice()).map_err(|_| RemoteWriteError::Protobuf)
}

pub fn encode(request: &WriteRequest) -> Result<Vec<u8>, RemoteWriteError> {
    compress(&request.encode_to_vec())
}

pub fn compress(protobuf: &[u8]) -> Result<Vec<u8>, RemoteWriteError> {
    snap::raw::Encoder::new()
        .compress_vec(protobuf)
        .map_err(|_| RemoteWriteError::Snappy)
}

/// Prometheus remote-write 2.0 (`io.prometheus.write.v2.Request`): label
/// strings sent once per request in a symbol table, metadata per series.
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
        pub samples: Vec<super::Sample>,
        #[prost(bytes = "vec", repeated, tag = "3")]
        pub histograms: Vec<Vec<u8>>,
        #[prost(bytes = "vec", repeated, tag = "4")]
        pub exemplars: Vec<Vec<u8>>,
        #[prost(message, optional, tag = "5")]
        pub metadata: Option<Metadata>,
        #[prost(int64, tag = "6")]
        pub created_timestamp: i64,
    }

    #[derive(Clone, Copy, PartialEq, Message)]
    pub struct Metadata {
        #[prost(int32, tag = "1")]
        pub r#type: i32,
        #[prost(uint32, tag = "3")]
        pub help_ref: u32,
        #[prost(uint32, tag = "4")]
        pub unit_ref: u32,
    }

    pub fn is_content_type(source: &str) -> bool {
        let mut pieces = source.split(';').map(str::trim);
        pieces.next() == Some("application/x-protobuf")
            && pieces.all(|piece| {
                matches!(
                    piece,
                    "proto=io.prometheus.write.v2.Request"
                        | "proto=\"io.prometheus.write.v2.Request\""
                )
            })
    }

    /// Resolves the symbol table into a 1.0 request the engine already
    /// validates. Histograms and exemplars keep their bytes so the engine
    /// rejects them as it does for 1.0; created timestamps are dropped, as
    /// the 2.0 specification lets a receiver do.
    pub fn decode(
        bytes: &[u8],
        maximum: usize,
    ) -> Result<super::WriteRequest, super::RemoteWriteError> {
        use super::{Label, MetricMetadata, RemoteWriteError, TimeSeries, WriteRequest};
        super::decoded_length(bytes, maximum)?;
        let decoded = snap::raw::Decoder::new()
            .decompress_vec(bytes)
            .map_err(|_| RemoteWriteError::Snappy)?;
        let request =
            Request::decode(decoded.as_slice()).map_err(|_| RemoteWriteError::Protobuf)?;
        if request
            .symbols
            .first()
            .is_some_and(|first| !first.is_empty())
        {
            return Err(RemoteWriteError::Protobuf);
        }
        let symbol = |reference: u32| {
            request
                .symbols
                .get(reference as usize)
                .ok_or(RemoteWriteError::Protobuf)
        };
        let mut out = WriteRequest::default();
        for series in request.timeseries {
            if series.labels_refs.len() % 2 != 0 {
                return Err(RemoteWriteError::Protobuf);
            }
            let mut labels = Vec::with_capacity(series.labels_refs.len() / 2);
            for [name, value] in series.labels_refs.as_chunks::<2>().0 {
                labels.push(Label {
                    name: symbol(*name)?.clone(),
                    value: symbol(*value)?.clone(),
                });
            }
            if let Some(metadata) = series.metadata {
                let family = labels
                    .iter()
                    .find(|label| label.name == "__name__")
                    .map(|label| label.value.clone());
                let help = symbol(metadata.help_ref)?.clone();
                let unit = symbol(metadata.unit_ref)?.clone();
                if let Some(family) = family
                    && (metadata.r#type != 0 || !help.is_empty() || !unit.is_empty())
                    && !out
                        .metadata
                        .iter()
                        .any(|known| known.metric_family_name == family)
                {
                    out.metadata.push(MetricMetadata {
                        // 1.0 and 2.0 number the metric types alike.
                        r#type: metadata.r#type,
                        metric_family_name: family,
                        help,
                        unit,
                    });
                }
            }
            out.timeseries.push(TimeSeries {
                labels,
                samples: series.samples,
                exemplars: series.exemplars,
                histograms: series.histograms,
            });
        }
        Ok(out)
    }
}
