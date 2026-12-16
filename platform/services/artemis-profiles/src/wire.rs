use axum::{
    http::header,
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose};
use bytes::Bytes;
use prost::Message;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de, ser::SerializeSeq};

use crate::{
    engine::{Label, ProfileType},
    server::{Error, Result, json_response},
};

#[derive(Clone, Copy)]
pub enum Encoding {
    Proto,
    Json,
}

impl Encoding {
    pub fn parse(content_type: &str) -> Result<Self> {
        match content_type {
            "application/proto" => Ok(Self::Proto),
            "application/json" => Ok(Self::Json),
            _ => Err(Error::invalid(
                "expected unary Connect application/proto or application/json",
            )),
        }
    }

    pub fn decode<T: Message + Default + for<'de> Deserialize<'de>>(
        self,
        bytes: &[u8],
    ) -> Result<T> {
        match self {
            Self::Proto => T::decode(bytes).map_err(|_| Error::invalid("invalid Connect protobuf")),
            Self::Json => json(bytes),
        }
    }

    pub fn encode(self, message: impl Message + Serialize) -> Result<Response> {
        match self {
            Self::Proto => {
                if message.encoded_len() > 16 << 20 {
                    return Err(Error::limit("Connect response bytes"));
                }
                Ok((
                    [(header::CONTENT_TYPE, "application/proto")],
                    message.encode_to_vec(),
                )
                    .into_response())
            }
            Self::Json => json_response(&message),
        }
    }
}

pub fn json<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| Error::invalid("invalid profile JSON request"))
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Integer {
    String(String),
    Number(i64),
}

impl Integer {
    fn decode<E: de::Error>(self) -> std::result::Result<i64, E> {
        match self {
            Self::String(text) => text.parse().map_err(E::custom),
            Self::Number(value) => Ok(value),
        }
    }
}

pub fn read_i64<'de, D: Deserializer<'de>>(input: D) -> std::result::Result<i64, D::Error> {
    Integer::deserialize(input)?.decode()
}

fn optional_i64<'de, D: Deserializer<'de>>(input: D) -> std::result::Result<Option<i64>, D::Error> {
    Option::<Integer>::deserialize(input)?
        .map(Integer::decode)
        .transpose()
}

pub fn write_i64<S: Serializer>(value: &i64, output: S) -> std::result::Result<S::Ok, S::Error> {
    output.collect_str(value)
}

fn write_i64_vec<S: Serializer>(values: &[i64], output: S) -> std::result::Result<S::Ok, S::Error> {
    let mut seq = output.serialize_seq(Some(values.len()))?;
    for value in values {
        seq.serialize_element(&value.to_string())?;
    }
    seq.end()
}

fn decode_bytes<'de, D: Deserializer<'de>>(input: D) -> std::result::Result<Bytes, D::Error> {
    let text = String::deserialize(input)?;
    for codec in [
        general_purpose::STANDARD,
        general_purpose::STANDARD_NO_PAD,
        general_purpose::URL_SAFE,
        general_purpose::URL_SAFE_NO_PAD,
    ] {
        if let Ok(bytes) = codec.decode(&text) {
            return Ok(bytes.into());
        }
    }
    Err(de::Error::custom("invalid profile base64"))
}

#[derive(Clone, PartialEq, Message, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Empty {}

#[derive(Clone, PartialEq, Message, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Push {
    #[prost(message, repeated, tag = "1")]
    pub series: Vec<RawSeries>,
}

#[derive(Clone, PartialEq, Message, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RawSeries {
    #[prost(message, repeated, tag = "1")]
    pub labels: Vec<Label>,
    #[prost(message, repeated, tag = "2")]
    pub samples: Vec<RawSample>,
}

#[derive(Clone, PartialEq, Message, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct RawSample {
    #[prost(bytes = "bytes", tag = "1")]
    #[serde(deserialize_with = "decode_bytes", alias = "raw_profile")]
    pub raw_profile: Bytes,
    #[prost(string, tag = "2")]
    #[serde(rename = "ID", alias = "id")]
    pub id: String,
}

#[derive(Clone, PartialEq, Message, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Time {
    #[prost(int64, tag = "1")]
    #[serde(deserialize_with = "read_i64")]
    pub start: i64,
    #[prost(int64, tag = "2")]
    #[serde(deserialize_with = "read_i64")]
    pub end: i64,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Types {
    #[prost(message, repeated, tag = "1")]
    pub profile_types: Vec<ProfileType>,
}

#[derive(Clone, PartialEq, Message, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LabelValues {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, repeated, tag = "2")]
    pub matchers: Vec<String>,
    #[prost(int64, tag = "3")]
    #[serde(deserialize_with = "read_i64")]
    pub start: i64,
    #[prost(int64, tag = "4")]
    #[serde(deserialize_with = "read_i64")]
    pub end: i64,
}

#[derive(Clone, PartialEq, Message, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LabelNames {
    #[prost(string, repeated, tag = "1")]
    pub matchers: Vec<String>,
    #[prost(int64, tag = "2")]
    #[serde(deserialize_with = "read_i64")]
    pub start: i64,
    #[prost(int64, tag = "3")]
    #[serde(deserialize_with = "read_i64")]
    pub end: i64,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct Names {
    #[prost(string, repeated, tag = "1")]
    pub names: Vec<String>,
}

#[derive(Clone, PartialEq, Message, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct SeriesRequest {
    #[prost(string, repeated, tag = "1")]
    pub matchers: Vec<String>,
    #[prost(string, repeated, tag = "2")]
    #[serde(alias = "label_names")]
    pub label_names: Vec<String>,
    #[prost(int64, tag = "3")]
    #[serde(deserialize_with = "read_i64")]
    pub start: i64,
    #[prost(int64, tag = "4")]
    #[serde(deserialize_with = "read_i64")]
    pub end: i64,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesResponse {
    #[prost(message, repeated, tag = "2")]
    pub labels_set: Vec<Labels>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct Labels {
    #[prost(message, repeated, tag = "1")]
    pub labels: Vec<Label>,
}

#[derive(Clone, PartialEq, Message, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Merge {
    #[prost(string, tag = "1")]
    #[serde(rename = "profileTypeID", alias = "profile_typeID")]
    pub profile_type_id: String,
    #[prost(string, tag = "2")]
    #[serde(alias = "label_selector")]
    pub label_selector: String,
    #[prost(int64, tag = "3")]
    #[serde(deserialize_with = "read_i64")]
    pub start: i64,
    #[prost(int64, tag = "4")]
    #[serde(deserialize_with = "read_i64")]
    pub end: i64,
    #[prost(int64, optional, tag = "5")]
    #[serde(deserialize_with = "optional_i64", alias = "max_nodes")]
    pub max_nodes: Option<i64>,
    #[prost(int32, tag = "6")]
    pub format: i32,
    #[prost(message, optional, tag = "7")]
    pub stack_trace_selector: Option<Empty>,
    #[prost(string, repeated, tag = "8")]
    pub profile_id_selector: Vec<String>,
    #[prost(message, optional, tag = "9")]
    pub r#async: Option<Empty>,
    #[prost(string, repeated, tag = "10")]
    pub trace_id_selector: Vec<String>,
    #[prost(string, repeated, tag = "11")]
    pub span_selector: Vec<String>,
}

#[derive(Clone, PartialEq, Message, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Diff {
    #[prost(message, optional, tag = "1")]
    pub left: Option<Merge>,
    #[prost(message, optional, tag = "2")]
    pub right: Option<Merge>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct GraphResponse {
    #[prost(message, optional, tag = "1")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flamegraph: Option<Graph>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Graph {
    #[prost(string, repeated, tag = "1")]
    pub names: Vec<String>,
    #[prost(message, repeated, tag = "2")]
    pub levels: Vec<Level>,
    #[prost(int64, tag = "3")]
    #[serde(serialize_with = "write_i64")]
    pub total: i64,
    #[prost(int64, tag = "4")]
    #[serde(serialize_with = "write_i64")]
    pub max_self: i64,
    #[prost(int64, tag = "5")]
    #[serde(serialize_with = "write_i64", skip_serializing_if = "is_zero")]
    pub left_ticks: i64,
    #[prost(int64, tag = "6")]
    #[serde(serialize_with = "write_i64", skip_serializing_if = "is_zero")]
    pub right_ticks: i64,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct Level {
    #[prost(int64, repeated, tag = "1")]
    #[serde(serialize_with = "write_i64_vec")]
    pub values: Vec<i64>,
}

#[derive(Clone, PartialEq, Message, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct SelectSeries {
    #[prost(string, tag = "1")]
    #[serde(rename = "profileTypeID", alias = "profile_typeID")]
    pub profile_type_id: String,
    #[prost(string, tag = "2")]
    #[serde(alias = "label_selector")]
    pub label_selector: String,
    #[prost(int64, tag = "3")]
    #[serde(deserialize_with = "read_i64")]
    pub start: i64,
    #[prost(int64, tag = "4")]
    #[serde(deserialize_with = "read_i64")]
    pub end: i64,
    #[prost(string, repeated, tag = "5")]
    #[serde(alias = "group_by")]
    pub group_by: Vec<String>,
    #[prost(double, tag = "6")]
    pub step: f64,
    #[prost(int32, optional, tag = "7")]
    pub aggregation: Option<i32>,
    #[prost(message, optional, tag = "8")]
    pub stack_trace_selector: Option<Empty>,
    #[prost(int64, optional, tag = "9")]
    #[serde(deserialize_with = "optional_i64")]
    pub limit: Option<i64>,
    #[prost(int32, tag = "10")]
    pub exemplar_type: i32,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct TimeSeriesResponse {
    #[prost(message, repeated, tag = "1")]
    pub series: Vec<TimeSeries>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct TimeSeries {
    #[prost(message, repeated, tag = "1")]
    pub labels: Vec<Label>,
    #[prost(message, repeated, tag = "2")]
    pub points: Vec<Point>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct Point {
    #[prost(double, tag = "1")]
    pub value: f64,
    #[prost(int64, tag = "2")]
    #[serde(serialize_with = "write_i64")]
    pub timestamp: i64,
}
