use crate::model::{Event, EventKind, SessionView};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const GROUPING_VERSION: &str = "name_type_v1";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ErrorGroup {
    pub id: String,
    pub name: String,
    pub error_type: Option<String>,
    pub event_count: u64,
    pub session_count: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ErrorRelease {
    pub release: String,
    pub event_count: u64,
    pub session_count: u64,
}
#[derive(Debug, Serialize)]
pub struct ErrorSession {
    pub session: SessionView,
    pub event_count: u64,
}
#[derive(Debug, Serialize)]
pub struct SessionErrorGroup {
    pub group: ErrorGroup,
    pub session_event_count: u64,
}
#[derive(Debug, Serialize)]
pub struct ErrorCoverage {
    pub grouping: &'static str,
    pub resolution: &'static str,
    pub semantic_stack_grouping: bool,
    pub counts: &'static str,
    pub sampling: &'static str,
    pub population_estimate: &'static str,
    pub first_last: &'static str,
}
impl Default for ErrorCoverage {
    fn default() -> Self {
        Self {
            grouping: GROUPING_VERSION,
            resolution: "unresolved",
            semantic_stack_grouping: false,
            counts: "exact_observed",
            sampling: "missing",
            population_estimate: "missing",
            first_last: "missing",
        }
    }
}
#[derive(Debug, Serialize)]
pub struct ErrorPage<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
    pub complete: bool,
    pub coverage: ErrorCoverage,
}
#[derive(Debug, Serialize)]
pub struct ErrorGroupDetail {
    pub group: ErrorGroup,
    pub coverage: ErrorCoverage,
}

pub fn valid_group_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn label(value: &str) -> String {
    let mut result = String::new();
    for character in value
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .filter(|c| !c.is_control())
    {
        if result.len() + character.len_utf8() > 128 {
            break;
        }
        result.push(character);
    }
    result
}
pub(crate) fn identity(event: &Event) -> Option<ErrorGroup> {
    if !matches!(event.kind, EventKind::Error) {
        return None;
    }
    let name = label(&event.name);
    let name = if name.is_empty() {
        "Error".into()
    } else {
        name
    };
    let error_type = event
        .attributes
        .get("error.type")
        .and_then(|value| value.as_str())
        .map(label)
        .filter(|v| !v.is_empty());
    let mut digest = Sha256::new();
    digest.update(b"artemis.rum.error.name_type.v1\0");
    digest.update((name.len() as u64).to_be_bytes());
    digest.update(name.as_bytes());
    if let Some(value) = &error_type {
        digest.update([1]);
        digest.update((value.len() as u64).to_be_bytes());
        digest.update(value.as_bytes());
    } else {
        digest.update([0]);
    }
    let id = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some(ErrorGroup {
        id,
        name,
        error_type,
        event_count: 0,
        session_count: 0,
    })
}
pub fn error_group_id(event: &Event) -> Option<String> {
    identity(event).map(|group| group.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    fn event(name: &str, kind: EventKind, error_type: Option<&str>) -> Event {
        Event {
            id: "a".repeat(32),
            kind,
            wall_time_ms: 0,
            monotonic_ms: 0,
            name: name.into(),
            attributes: error_type
                .map(|value| BTreeMap::from([("error.type".into(), serde_json::json!(value))]))
                .unwrap_or_default(),
            error_frames: None,
            trace_id: None,
            span_id: None,
        }
    }
    #[test]
    fn grouping_is_length_delimited_sanitized_and_explicitly_generic() {
        let a = event("Error?private", EventKind::Error, Some("Type#private"));
        let group = identity(&a).unwrap();
        assert!(valid_group_id(&group.id));
        assert_eq!(group.name, "Error");
        assert_eq!(group.error_type.as_deref(), Some("Type"));
        assert_eq!(
            group.id,
            error_group_id(&event("Error", EventKind::Error, Some("Type"))).unwrap()
        );
        assert_ne!(
            error_group_id(&event("ab", EventKind::Error, Some("c"))),
            error_group_id(&event("a", EventKind::Error, Some("bc")))
        );
        assert_ne!(
            error_group_id(&event("Error", EventKind::Error, None)),
            error_group_id(&event("Error", EventKind::Error, Some("Type")))
        );
        assert!(error_group_id(&event("Error", EventKind::View, None)).is_none());
        let unicode = identity(&event(
            "é".repeat(100).as_str(),
            EventKind::Error,
            Some("é".repeat(100).as_str()),
        ))
        .unwrap();
        assert_eq!(unicode.name.len(), 128);
        assert_eq!(unicode.error_type.unwrap().len(), 128);
    }
}
