//! History fallback (`[history_fallback]`). A store that began mirroring a
//! legacy Tempo holds only the time since then; a read whose window starts
//! before `history_start`, or a trace this store lacks or holds only partly
//! from before then, is answered by the legacy Tempo instead, so reads can
//! move here before the history has filled.

use std::time::Duration;

use axum::{
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;

const MAX_RESPONSE_BYTES: usize = 64 << 20;

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct FallbackConfig {
    /// The legacy Tempo's HTTP base, e.g. `http://tempo:3200`; unset turns
    /// it off.
    pub url: Option<String>,
    /// Unix seconds from which this store holds every span.
    pub history_start: u64,
    pub timeout_ms: u64,
    /// `X-Scope-OrgID` sent to the legacy Tempo, if any.
    pub org_id: Option<String>,
}

impl FallbackConfig {
    pub fn validate(&self) -> Result<(), &'static str> {
        match &self.url {
            None => Ok(()),
            Some(url) if !(url.starts_with("http://") || url.starts_with("https://")) => {
                Err("history_fallback.url must be http(s)")
            }
            Some(_) if self.history_start == 0 => Err("history_fallback.history_start is required"),
            Some(_) if !(1_000..=300_000).contains(&self.timeout_ms) => {
                Err("history_fallback.timeout_ms must be 1000..=300000")
            }
            Some(_) => Ok(()),
        }
    }

    pub fn enabled(&self) -> bool {
        self.url.is_some()
    }

    pub fn start_nanos(&self) -> u64 {
        self.history_start.saturating_mul(1_000_000_000)
    }
}

/// Marks a response the legacy Tempo should give instead.
#[derive(Clone, Copy)]
pub struct Wanted;

pub fn wanted() -> Response {
    let mut response = StatusCode::NOT_FOUND.into_response();
    response.extensions_mut().insert(Wanted);
    response
}

/// Sends the read to the legacy Tempo and relays its answer.
pub async fn forward(
    client: &reqwest::Client,
    config: &FallbackConfig,
    path: &str,
    query: &str,
    accept: &str,
) -> Response {
    let base = config
        .url
        .as_deref()
        .unwrap_or_default()
        .trim_end_matches('/');
    let url = if query.is_empty() {
        format!("{base}{path}")
    } else {
        format!("{base}{path}?{query}")
    };
    let mut request = client
        .get(url)
        .header(header::ACCEPT, accept)
        .timeout(Duration::from_millis(config.timeout_ms));
    if let Some(org) = &config.org_id {
        request = request.header("X-Scope-OrgID", org);
    }
    let failed = |message: &'static str| {
        (
            StatusCode::BAD_GATEWAY,
            [(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"))],
            message,
        )
            .into_response()
    };
    let Ok(mut answer) = request.send().await else {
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
    (status, [(header::CONTENT_TYPE, content_type)], bytes).into_response()
}
