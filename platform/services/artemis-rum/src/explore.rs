use crate::model::{Event, EventKind, MAX_TIMESTAMP_MS, Platform, SessionView};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SCAN_BUDGET: usize = 500;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NumericAggregate {
    pub count: u64,
    pub missing: u64,
    pub sum: f64,
    pub min: Option<f64>,
    pub max: Option<f64>,
}
impl NumericAggregate {
    fn observe(&mut self, value: Option<f64>) {
        if let Some(value) = value.filter(|v| v.is_finite() && *v >= 0.0 && *v <= 1e15) {
            self.count += 1;
            self.sum += value;
            self.min = Some(self.min.map_or(value, |old| old.min(value)));
            self.max = Some(self.max.map_or(value, |old| old.max(value)));
        } else {
            self.missing += 1;
        }
    }
    fn merge(&mut self, other: &Self) {
        self.count += other.count;
        self.missing += other.missing;
        self.sum += other.sum;
        if let Some(value) = other.min {
            self.min = Some(self.min.map_or(value, |old| old.min(value)));
        }
        if let Some(value) = other.max {
            self.max = Some(self.max.map_or(value, |old| old.max(value)));
        }
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SessionSummary {
    pub event_count: u64,
    pub error_count: u64,
    pub network_count: u64,
    pub vital_count: u64,
    pub first_event_ms: Option<u64>,
    pub last_event_ms: Option<u64>,
    pub network_failed: u64,
    pub network_failure_missing: u64,
    pub network_duration_ms: NumericAggregate,
    pub vitals: BTreeMap<String, NumericAggregate>,
    pub unsupported_vital_count: u64,
}
impl SessionSummary {
    pub(crate) fn observe(&mut self, event: &Event) {
        self.event_count += 1;
        self.first_event_ms = Some(
            self.first_event_ms
                .map_or(event.wall_time_ms, |old| old.min(event.wall_time_ms)),
        );
        self.last_event_ms = Some(
            self.last_event_ms
                .map_or(event.wall_time_ms, |old| old.max(event.wall_time_ms)),
        );
        match event.kind {
            EventKind::Error => self.error_count += 1,
            EventKind::Network => {
                self.network_count += 1;
                self.network_duration_ms.observe(
                    event
                        .attributes
                        .get("duration_ms")
                        .or_else(|| event.attributes.get("network.duration_ms"))
                        .and_then(|v| v.as_f64()),
                );
                match event.attributes.get("failed").and_then(|v| v.as_bool()) {
                    Some(true) => self.network_failed += 1,
                    None => self.network_failure_missing += 1,
                    Some(false) => (),
                }
            }
            EventKind::Vital => {
                self.vital_count += 1;
                self.unsupported_vital_count += 1;
            }
            _ => (),
        }
    }
    pub fn merge(&mut self, other: &Self) {
        self.event_count += other.event_count;
        self.error_count += other.error_count;
        self.network_count += other.network_count;
        self.vital_count += other.vital_count;
        self.network_failed += other.network_failed;
        self.network_failure_missing += other.network_failure_missing;
        self.unsupported_vital_count += other.unsupported_vital_count;
        self.network_duration_ms.merge(&other.network_duration_ms);
        for (name, aggregate) in &other.vitals {
            self.vitals
                .entry(name.clone())
                .or_default()
                .merge(aggregate);
        }
        if let Some(time) = other.first_event_ms {
            self.first_event_ms = Some(self.first_event_ms.map_or(time, |old| old.min(time)));
        }
        if let Some(time) = other.last_event_ms {
            self.last_event_ms = Some(self.last_event_ms.map_or(time, |old| old.max(time)));
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimelineEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_group_id: Option<String>,
    pub stream_id: String,
    pub epoch: u64,
    pub sequence: u64,
    pub event: Event,
}
#[derive(Debug, Serialize)]
pub struct ExploredSession {
    pub session: SessionView,
    pub summary: SessionSummary,
}
#[derive(Debug, Serialize)]
pub struct SessionPage {
    pub sessions: Vec<ExploredSession>,
    pub next_cursor: Option<String>,
    pub scanned: usize,
    pub complete: bool,
}
#[derive(Debug, Serialize)]
pub struct TimelinePage {
    pub events: Vec<TimelineEvent>,
    pub next_cursor: Option<String>,
    pub complete: bool,
}
#[derive(Clone, Debug)]
pub struct SessionFilter {
    pub from_ms: u64,
    pub to_ms: u64,
    pub platform: Option<Platform>,
    pub application: Option<String>,
    pub release: Option<String>,
    pub has_error: Option<bool>,
}
impl Default for SessionFilter {
    fn default() -> Self {
        Self {
            from_ms: 0,
            to_ms: MAX_TIMESTAMP_MS,
            platform: None,
            application: None,
            release: None,
            has_error: None,
        }
    }
}
impl SessionFilter {
    pub fn validate(&self) -> bool {
        self.from_ms <= self.to_ms
            && self.to_ms <= MAX_TIMESTAMP_MS
            && [&self.application, &self.release].iter().all(|v| {
                v.as_ref().is_none_or(|s| {
                    !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control)
                })
            })
    }
    pub(crate) fn matches(
        &self,
        session: &crate::model::Session,
        summary: &SessionSummary,
    ) -> bool {
        self.platform.is_none_or(|v| v == session.start.platform)
            && self
                .application
                .as_ref()
                .is_none_or(|v| *v == session.start.application)
            && self
                .release
                .as_ref()
                .is_none_or(|v| *v == session.start.release)
            && self
                .has_error
                .is_none_or(|v| v == (summary.error_count > 0))
    }
}
