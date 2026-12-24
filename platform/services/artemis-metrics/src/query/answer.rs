//! A query's answer and its JSON.

use std::fmt::Write as _;

use serde_json::{Value as JsonValue, json};

use super::{metric, nanos, sample_json, sweep::Row};
use crate::engine::Timestamp;

/// What a query answered: a range query's points stay numbers until they
/// are written, as a tree of JSON values for each took longer to build than
/// the points took to compute.
pub enum Answer {
    Json(JsonValue),
    Matrix(Matrix),
}

pub struct Matrix {
    pub(super) times: Vec<Timestamp>,
    pub(super) rows: Vec<Row>,
}

impl From<JsonValue> for Answer {
    fn from(value: JsonValue) -> Self {
        Self::Json(value)
    }
}

impl Answer {
    pub fn into_json(self) -> JsonValue {
        match self {
            Self::Json(value) => value,
            Self::Matrix(matrix) => matrix.to_json(),
        }
    }

    /// Appends the answer's JSON, the bytes `into_json` would be written as.
    pub fn write(&self, out: &mut String) {
        match self {
            Self::Json(value) => {
                let _ = write!(out, "{value}");
            }
            Self::Matrix(matrix) => matrix.write(out),
        }
    }
}

/// Appends `value` as [`super::value_string`] writes it. The shortest digits
/// are found far faster than `Display` finds them, but written another way
/// for very large and small numbers, which are left to it.
fn push_value(out: &mut String, buffer: &mut ryu::Buffer, value: f64) {
    if !value.is_finite() {
        out.push_str(&super::value_string(value));
        return;
    }
    let digits = buffer.format_finite(value);
    if digits.contains('e') {
        let _ = write!(out, "{value}");
    } else {
        out.push_str(digits.strip_suffix(".0").unwrap_or(digits));
    }
}

impl Matrix {
    fn to_json(&self) -> JsonValue {
        let rows: Vec<JsonValue> = self
            .rows
            .iter()
            .map(|(labels, values)| {
                let values: Vec<JsonValue> = values
                    .iter()
                    .map(|(index, value)| sample_json(self.times[*index as usize], *value))
                    .collect();
                json!({"metric": metric(labels), "values": values})
            })
            .collect();
        json!({"resultType": "matrix", "result": rows})
    }

    fn write(&self, out: &mut String) {
        // Every row repeats the steps' times.
        let times: Vec<String> = self
            .times
            .iter()
            .map(|time| format!("[{},\"", json!(nanos(*time) as f64 / 1e9)))
            .collect();
        let mut buffer = ryu::Buffer::new();
        out.push_str("{\"result\":[");
        for (index, (labels, values)) in self.rows.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            let _ = write!(out, "{{\"metric\":{},\"values\":[", json!(metric(labels)));
            for (index, (step, value)) in values.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&times[*step as usize]);
                push_value(out, &mut buffer, *value);
                out.push_str("\"]");
            }
            out.push_str("]}");
        }
        out.push_str("],\"resultType\":\"matrix\"}");
    }
}

#[cfg(test)]
mod tests {
    use artemis_protocol::remote_write::Label;

    use super::*;

    #[test]
    fn a_written_matrix_is_the_tree_written() {
        let label = |name: &str, value: &str| Label {
            name: name.into(),
            value: value.into(),
        };
        let mut values = vec![
            0.0,
            -0.0,
            1.0,
            -1.0,
            0.1 + 0.2,
            1e15,
            1e16,
            123_456_789_012_345_680.0,
            1e21,
            1e300,
            1e-5,
            1e-7,
            5e-324,
            f64::MAX,
            f64::MIN_POSITIVE,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ];
        // Bit patterns from all over the range.
        let mut bits = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..20_000 {
            bits = bits
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            values.push(f64::from_bits(bits));
            values.push((bits >> 40) as f64 / 60.0);
        }
        let matrix = Matrix {
            times: (0..values.len() as i64)
                .map(|index| Timestamp::milliseconds(1_700_000_000_000 + index * 250))
                .collect(),
            rows: vec![
                (vec![], vec![]),
                (
                    vec![label("a", "quo\"te\\ \n é"), label("b", "")],
                    (0u32..).zip(values).collect(),
                ),
            ],
        };
        let mut written = String::new();
        let answer = Answer::Matrix(matrix);
        answer.write(&mut written);
        // A number halfway between two shortest forms may end in either
        // digit, so values are compared as the numbers they read back as.
        let read = |mut tree: JsonValue| {
            for row in tree["result"].as_array_mut().expect("rows") {
                for pair in row["values"].as_array_mut().expect("values") {
                    let text = pair[1].as_str().expect("a string").to_owned();
                    assert!(!text.contains('e'), "{text}");
                    if let Ok(value) = text.parse::<f64>()
                        && value.is_finite()
                    {
                        pair[1] = json!(value.to_bits());
                    }
                }
            }
            tree.to_string()
        };
        let written = read(serde_json::from_str(&written).expect("valid JSON"));
        let tree = answer.into_json().to_string();
        assert!(written == read(serde_json::from_str(&tree).expect("valid JSON")));
    }
}
