//! History fallback (`[history_fallback]`). A store that began mirroring a
//! legacy one holds only the time since then; a read that needs data from
//! before `history_start` is answered by the legacy store instead, so reads
//! can move here before the history has filled. Once every read starts
//! after `history_start` the fallback is never used.

use std::{sync::LazyLock, time::Duration};

use axum::{
    body::Bytes,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use regex::Regex;
use serde::Deserialize;

/// Prometheus' default lookback for an instant vector selector.
const LOOKBACK_MS: i64 = 300_000;
const MAX_RESPONSE_BYTES: usize = 64 << 20;

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct FallbackConfig {
    /// The legacy store's Prometheus API base, e.g.
    /// `http://vmselect:8481/select/0/prometheus`; unset turns it off.
    pub url: Option<String>,
    /// Unix seconds from which this store holds every series.
    pub history_start: i64,
    pub timeout_ms: u64,
}

impl FallbackConfig {
    pub fn validate(&self) -> Result<(), &'static str> {
        match &self.url {
            None => Ok(()),
            Some(url) if !(url.starts_with("http://") || url.starts_with("https://")) => {
                Err("history_fallback.url must be http(s)")
            }
            Some(_) if self.history_start <= 0 => Err("history_fallback.history_start is required"),
            Some(_) if !(1_000..=300_000).contains(&self.timeout_ms) => {
                Err("history_fallback.timeout_ms must be 1000..=300000")
            }
            Some(_) => Ok(()),
        }
    }
}

static DURATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+(?:\.\d+)?)(ms|[smhdwy])").expect("static duration pattern"));
static RANGES: LazyLock<Regex> = LazyLock::new(|| {
    // `[5m]`, `[1h30m]`, subqueries `[1d:5m]`, and `offset 1h`.
    Regex::new(r"\[\s*([0-9.smhdwy]+)\s*(?::[^\]]*)?\]|(?i:offset)\s+(-?[0-9.smhdwy]+)")
        .expect("static range pattern")
});

fn duration_ms(source: &str) -> i64 {
    DURATION
        .captures_iter(source)
        .map(|caps| {
            let n: f64 = caps[1].parse().unwrap_or(0.0);
            let unit = match &caps[2] {
                "ms" => 1.0,
                "s" => 1_000.0,
                "m" => 60_000.0,
                "h" => 3_600_000.0,
                "d" => 86_400_000.0,
                "w" => 604_800_000.0,
                _ => 31_536_000_000.0,
            };
            (n * unit) as i64
        })
        .sum()
}

/// How far before its evaluation time `query` reads: its longest range or
/// subquery window plus its longest positive offset, plus the lookback.
pub fn lookback_ms(query: &str) -> i64 {
    let (mut range, mut offset) = (0i64, 0i64);
    for caps in RANGES.captures_iter(query) {
        if let Some(window) = caps.get(1) {
            range = range.max(duration_ms(window.as_str()));
        } else if let Some(shift) = caps.get(2)
            && !shift.as_str().starts_with('-')
        {
            offset = offset.max(duration_ms(shift.as_str()));
        }
    }
    range + offset + LOOKBACK_MS
}

fn param<'a>(params: &'a [(String, String)], name: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn millis(source: Option<&str>) -> Option<i64> {
    source.and_then(|value| crate::query::parse_time(value).ok().map(|time| time.millis))
}

/// The earliest millisecond a read at `path` needs, or `None` for a read
/// this store always answers itself (metadata, status, unparseable input,
/// which it then rejects as usual).
pub fn earliest_ms(path: &str, params: &[(String, String)], now_ms: i64) -> Option<i64> {
    match path {
        "/api/v1/query" => {
            let time = match param(params, "time") {
                Some(value) => millis(Some(value))?,
                None => now_ms,
            };
            Some(time - lookback_ms(param(params, "query")?))
        }
        "/api/v1/query_range" => {
            Some(millis(param(params, "start"))? - lookback_ms(param(params, "query")?))
        }
        // Without `start` these read the whole retention.
        "/api/v1/series" | "/api/v1/labels" => {
            Some(millis(param(params, "start")).unwrap_or(i64::MIN))
        }
        path if path.starts_with("/api/v1/label/") && path.ends_with("/values") => {
            Some(millis(param(params, "start")).unwrap_or(i64::MIN))
        }
        _ => None,
    }
}

/// Whether the fallback answers this read.
pub fn wanted(
    config: &FallbackConfig,
    path: &str,
    params: &[(String, String)],
    now_ms: i64,
) -> bool {
    config.url.is_some()
        && earliest_ms(path, params, now_ms)
            .is_some_and(|earliest| earliest < config.history_start.saturating_mul(1_000))
}

/// Sends the read to the legacy store as a form POST and relays its answer.
pub async fn forward(
    client: &reqwest::Client,
    config: &FallbackConfig,
    path: &str,
    params: &[(String, String)],
) -> Response {
    let base = config
        .url
        .as_deref()
        .unwrap_or_default()
        .trim_end_matches('/');
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params)
        .finish();
    let sent = client
        .post(format!("{base}{path}"))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .timeout(Duration::from_millis(config.timeout_ms))
        .body(body)
        .send()
        .await;
    let failed = |message: &'static str| {
        (
            StatusCode::BAD_GATEWAY,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            )],
            format!(r#"{{"status":"error","errorType":"unavailable","error":"{message}"}}"#),
        )
            .into_response()
    };
    let Ok(mut answer) = sent else {
        return failed("history fallback unreachable");
    };
    let status = StatusCode::from_u16(answer.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = answer
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| HeaderValue::from_bytes(value.as_bytes()).ok())
        .unwrap_or(HeaderValue::from_static("application/json"));
    let mut bytes = Vec::new();
    loop {
        match answer.chunk().await {
            Ok(Some(chunk)) if bytes.len() + chunk.len() <= MAX_RESPONSE_BYTES => {
                bytes.extend_from_slice(&chunk)
            }
            Ok(Some(_)) => return failed("history fallback response exceeds 64 MiB"),
            Ok(None) => break,
            Err(_) => return failed("history fallback response interrupted"),
        }
    }
    (
        status,
        [(header::CONTENT_TYPE, content_type)],
        Bytes::from(bytes),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn lookback_takes_the_longest_window_and_offset() {
        assert_eq!(lookback_ms("up"), 300_000);
        assert_eq!(
            lookback_ms("rate(x[5m]) / rate(y[1h30m])"),
            5_400_000 + 300_000
        );
        assert_eq!(
            lookback_ms("max_over_time(rate(x[5m])[1d:5m])"),
            86_400_000 + 300_000
        );
        assert_eq!(lookback_ms("x offset 1w"), 604_800_000 + 300_000);
        assert_eq!(lookback_ms("x offset -1h"), 300_000);
    }

    #[test]
    fn only_reads_reaching_before_the_history_start_fall_back() {
        let config = FallbackConfig {
            url: Some("http://vm/select/0/prometheus".into()),
            history_start: 1_000_000,
            timeout_ms: 30_000,
        };
        let now = 2_000_000_000;
        let instant = |q: &str| params(&[("query", q)]);
        assert!(!wanted(
            &config,
            "/api/v1/query",
            &instant("rate(x[5m])"),
            now
        ));
        assert!(wanted(
            &config,
            "/api/v1/query",
            &instant("rate(x[30d])"),
            now
        ));
        let range = params(&[
            ("query", "up"),
            ("start", "999000"),
            ("end", "1999000"),
            ("step", "60"),
        ]);
        assert!(wanted(&config, "/api/v1/query_range", &range, now));
        let range = params(&[
            ("query", "up"),
            ("start", "1001000"),
            ("end", "1999000"),
            ("step", "60"),
        ]);
        assert!(!wanted(&config, "/api/v1/query_range", &range, now));
        assert!(wanted(&config, "/api/v1/labels", &[], now));
        assert!(!wanted(
            &config,
            "/api/v1/labels",
            &params(&[("start", "1500000")]),
            now
        ));
        assert!(wanted(&config, "/api/v1/label/job/values", &[], now));
        assert!(!wanted(&config, "/api/v1/metadata", &[], now));
        let off = FallbackConfig {
            url: None,
            ..config
        };
        assert!(!wanted(&off, "/api/v1/labels", &[], now));
    }
}
