//! Kubernetes Event objects as metrics, the same series
//! `deploy/artemis/k8s-events-exporter` (in the console repository)
//! sends today: one per event, valued with the last time it happened, and
//! its count. Messages lose addresses, host names and node names; Node
//! events are dropped. This replaces that exporter.

use crate::model::Out;
use regex::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

const MAX_MESSAGE: usize = 200;
pub const MAX_AGE_SECS: f64 = 2.0 * 3600.0;
pub const MAX_ROWS: usize = 1000;

struct Patterns {
    ipv4: Regex,
    ipv6: Regex,
    host: Regex,
    spaces: Regex,
}

fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    P.get_or_init(|| Patterns {
        ipv4: Regex::new(r"\b\d{1,3}(\.\d{1,3}){3}(:\d+)?\b").expect("pattern"),
        ipv6: Regex::new(r"\b[0-9a-fA-F]{0,4}(:[0-9a-fA-F]{0,4}){2,7}\b").expect("pattern"),
        host: Regex::new(r"\b[a-zA-Z0-9-]+(\.[a-zA-Z0-9-]+)*\.(com|net|org|io|id|local|internal|svc|cluster)\b(:\d+)?").expect("pattern"),
        spaces: Regex::new(r"\s+").expect("pattern"),
    })
}

pub fn clean(message: &str, nodes: &HashSet<String>) -> String {
    let p = patterns();
    let out = p.ipv4.replace_all(message, "<address>");
    let out = p.ipv6.replace_all(&out, |c: &regex::Captures| {
        let m = &c[0];
        if m.matches(':').count() >= 2 && m.chars().any(|ch| ch.is_ascii_hexdigit()) {
            "<address>".to_string()
        } else {
            m.to_string()
        }
    });
    let mut out = p.host.replace_all(&out, "<host>").into_owned();
    let mut names: Vec<&String> = nodes.iter().filter(|n| !n.is_empty()).collect();
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    for n in names {
        out = out.replace(n.as_str(), "<node>");
    }
    let out = p.spaces.replace_all(&out, " ").trim().to_string();
    let chars: Vec<char> = out.chars().collect();
    if chars.len() > MAX_MESSAGE {
        let mut s: String = chars[..MAX_MESSAGE - 1].iter().collect();
        s.push('…');
        return s;
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub namespace: String,
    pub kind: String,
    pub name: String,
    pub reason: String,
    pub kind_type: String,
    pub message: String,
    pub last: f64,
    pub count: f64,
}

fn ts(v: &Value) -> Option<f64> {
    v.as_str()
        .and_then(crate::logs::parse_time)
        .map(|ns| ns as f64 / 1e9)
}

pub fn fold(events: &[Value], now: f64) -> Vec<Row> {
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let mut nodes = HashSet::new();
    for e in events {
        nodes.insert(s(&e["source"]["host"]));
        if e["involvedObject"]["kind"] == "Node" {
            nodes.insert(s(&e["involvedObject"]["name"]));
        }
    }
    let mut rows: HashMap<(String, String, String, String, String, String), Row> = HashMap::new();
    for e in events {
        let ns = s(&e["metadata"]["namespace"]);
        if e["involvedObject"]["kind"] == "Node" || ns.is_empty() {
            continue;
        }
        let mut last = ts(&e["lastTimestamp"]);
        let mut count = e["count"].as_f64().unwrap_or(0.0);
        if let Some(t) = ts(&e["series"]["lastObservedTime"]) {
            if last.is_none_or(|l| t > l) {
                last = Some(t);
            }
        }
        count = count.max(e["series"]["count"].as_f64().unwrap_or(0.0));
        let last = last
            .or_else(|| ts(&e["eventTime"]))
            .or_else(|| ts(&e["firstTimestamp"]));
        let Some(last) = last.filter(|l| now - l <= MAX_AGE_SECS) else {
            continue;
        };
        let reason = s(&e["reason"]);
        let message = if reason == "Scheduled" {
            "Assigned to a node".to_string()
        } else {
            clean(&s(&e["message"]), &nodes)
        };
        let row = Row {
            namespace: ns,
            kind: s(&e["involvedObject"]["kind"]),
            name: s(&e["involvedObject"]["name"]),
            reason,
            kind_type: if e["type"] == "Warning" {
                "Warning".into()
            } else {
                "Normal".into()
            },
            message,
            last: last.floor(),
            count: count.max(1.0),
        };
        let key = (
            row.namespace.clone(),
            row.kind.clone(),
            row.name.clone(),
            row.reason.clone(),
            row.kind_type.clone(),
            row.message.clone(),
        );
        match rows.get_mut(&key) {
            Some(old) => {
                old.count += row.count;
                old.last = old.last.max(row.last);
            }
            None => {
                rows.insert(key, row);
            }
        }
    }
    let mut out: Vec<Row> = rows.into_values().collect();
    out.sort_by(|a, b| {
        b.last.total_cmp(&a.last).then_with(|| {
            (&a.namespace, &a.kind, &a.name, &a.reason, &a.message).cmp(&(
                &b.namespace,
                &b.kind,
                &b.name,
                &b.reason,
                &b.message,
            ))
        })
    });
    out.truncate(MAX_ROWS);
    out
}

pub fn emit(rows: &[Row], ok: bool, out: &mut Out) {
    for r in rows {
        let l = || {
            vec![
                ("src_namespace", r.namespace.clone()),
                ("object_kind", r.kind.clone()),
                ("object_name", r.name.clone()),
                ("reason", r.reason.clone()),
                ("type", r.kind_type.clone()),
                ("message", r.message.clone()),
            ]
        };
        out.gauge("unified_k8s_event_last_seen_seconds", l(), r.last);
        out.gauge("unified_k8s_event_count", l(), r.count);
    }
    out.gauge(
        "unified_k8s_events_list_success",
        Vec::new(),
        if ok { 1.0 } else { 0.0 },
    );
    out.gauge("unified_k8s_events_exported", Vec::new(), rows.len() as f64);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clean_removes_addresses_hosts_and_nodes() {
        let nodes: HashSet<String> = ["node-drsmoke01".to_string()].into();
        let got = clean("Failed to pull \"registry.example.com/x/y:1\": dial tcp 10.0.2.11:443: i/o timeout on node-drsmoke01, fe80::1", &nodes);
        for leak in [
            "registry.example.com",
            "10.0.2.11",
            "node-drsmoke01",
            "fe80::1",
        ] {
            assert!(!got.contains(leak), "{got} leaks {leak}");
        }
        assert!(got.contains("i/o timeout"));
    }

    #[test]
    fn fold_drops_node_and_old_events_and_merges_duplicates() {
        let now = 1_792_990_560.0;
        let ev = |ns: &str,
                  kind: &str,
                  name: &str,
                  reason: &str,
                  msg: &str,
                  ago: f64,
                  count: f64| {
            let t = now - ago;
            let stamp = format!(
                "2026-10-26T{:02}:{:02}:{:02}Z",
                ((t as i64 % 86400) / 3600),
                ((t as i64 % 3600) / 60),
                t as i64 % 60
            );
            json!({"metadata": {"namespace": ns}, "involvedObject": {"kind": kind, "name": name}, "reason": reason, "message": msg,
                   "type": "Warning", "lastTimestamp": stamp, "count": count, "source": {"host": "worker-1"}})
        };
        let rows = fold(
            &[
                ev(
                    "app",
                    "Pod",
                    "api-1",
                    "BackOff",
                    "Back-off restarting",
                    60.0,
                    3.0,
                ),
                ev(
                    "app",
                    "Pod",
                    "api-1",
                    "BackOff",
                    "Back-off restarting",
                    120.0,
                    2.0,
                ),
                ev(
                    "default",
                    "Node",
                    "worker-1",
                    "NodeNotReady",
                    "down",
                    0.0,
                    1.0,
                ),
                ev("app", "Pod", "old", "BackOff", "x", 3.0 * 3600.0, 1.0),
                ev(
                    "app",
                    "Pod",
                    "api-2",
                    "Scheduled",
                    "Successfully assigned app/api-2 to worker-1",
                    0.0,
                    1.0,
                ),
            ],
            now,
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].message, "Assigned to a node");
        assert_eq!(rows[1].count, 5.0);
        assert_eq!(rows[1].last, now - 60.0);
    }
}
