#[cfg(unix)]
use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use artemis_config::EbpfLogKind;
use artemis_config::EbpfLogSource;
#[cfg(unix)]
use artemis_protocol::MAX_EBPF_CAPTURE_ROWS;
#[cfg(unix)]
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
#[cfg(unix)]
use serde::Deserialize;
#[cfg(unix)]
use serde_json::{Map, Value as Json, json};

#[cfg(unix)]
use crate::log_pipeline::{attribute, record};

#[cfg(unix)]
#[derive(Deserialize)]
struct Frame {
    schema_version: u32,
    kind: String,
    pid: u32,
    process_start_ticks: u64,
    scope_cgroup_id: Option<u64>,
    target_exited: bool,
    collector_uid: u32,
    collector_cap_eff: u64,
    elapsed_ns: u64,
    clock_monotonic_ns: u64,
    clock_unix_ns: u64,
    #[serde(default)]
    counters: BTreeMap<String, u64>,
    #[serde(default)]
    incomplete: bool,
    #[serde(default)]
    userspace_drops: u64,
    pending_at_stop: Option<u64>,
    events: Option<Vec<Map<String, Json>>>,
    rows: Option<Vec<Map<String, Json>>>,
}

pub(crate) struct Capture {
    pub(crate) records: Vec<LogRecord>,
    pub(crate) incomplete: bool,
}

#[cfg(unix)]
pub(crate) async fn collect(source: EbpfLogSource) -> Result<Capture, &'static str> {
    use artemis_protocol::MAX_EBPF_CAPTURE_BYTES;
    use tokio::{io::AsyncReadExt, net::UnixStream, time::timeout};

    let bytes = timeout(Duration::from_secs(source.capture_timeout_secs), async {
        let socket = UnixStream::connect(source.socket)
            .await
            .map_err(|_| "collector socket unavailable")?;
        let mut bytes = Vec::new();
        socket
            .take((MAX_EBPF_CAPTURE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| "collector socket read failed")?;
        if bytes.len() > MAX_EBPF_CAPTURE_BYTES {
            return Err("collector frame exceeds byte budget");
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| "collector deadline exceeded")??;
    let frame: Frame = serde_json::from_slice(&bytes).map_err(|_| "invalid collector frame")?;
    frame.records(source.kind, source.capture_timeout_secs)
}

#[cfg(not(unix))]
pub(crate) async fn collect(_: EbpfLogSource) -> Result<Capture, &'static str> {
    Err("collector requires a Unix socket")
}

#[cfg(unix)]
impl Frame {
    fn records(mut self, kind: EbpfLogKind, timeout: u64) -> Result<Capture, &'static str> {
        let invalid = "invalid collector capture";
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| invalid)?;
        let now = u64::try_from(now.as_nanos()).map_err(|_| invalid)?;
        let tolerance = Duration::from_secs(timeout + 5).as_nanos() as u64;
        if self.schema_version != 1
            || self.kind != kind.wire_name()
            || self.pid == 0
            || self.process_start_ticks == 0
            || self.collector_uid == 0
            || self.collector_cap_eff != 0
            || self.elapsed_ns == 0
            || self.elapsed_ns > tolerance
            || self.clock_monotonic_ns < self.elapsed_ns
            || self.clock_unix_ns.abs_diff(now) > tolerance
            || self.counters.len() > 16
        {
            return Err(invalid);
        }
        let rows = match (kind, self.rows.take(), self.events.take()) {
            (EbpfLogKind::NetworkIo, Some(rows), None) if rows.len() == 8 => rows,
            (EbpfLogKind::NetworkIo, _, _) => return Err(invalid),
            (_, None, Some(events)) if events.len() <= MAX_EBPF_CAPTURE_ROWS => events,
            _ => return Err(invalid),
        };
        let mut records = Vec::with_capacity(rows.len() + 1);
        for row in rows {
            let (name, timestamp) = match kind {
                EbpfLogKind::Process => {
                    let event = row.get("event").and_then(Json::as_str).ok_or(invalid)?;
                    let name = match event {
                        "fork" => "process.fork",
                        "exec" => "process.exec",
                        "exit" => "process.exit",
                        _ => return Err(invalid),
                    };
                    (name, self.event_time(&row, "monotonic_ns", 0, tolerance)?)
                }
                EbpfLogKind::TcpConnect | EbpfLogKind::Dns => {
                    let duration = row
                        .get("duration_ns")
                        .and_then(Json::as_u64)
                        .ok_or(invalid)?;
                    let time = self.event_time(&row, "start_monotonic_ns", duration, tolerance)?;
                    let name = if kind == EbpfLogKind::TcpConnect {
                        "network.tcp.connect"
                    } else {
                        "dns.response"
                    };
                    (name, time)
                }
                EbpfLogKind::NetworkIo => ("network.socket_io", self.clock_unix_ns),
            };
            records.push(self.record(name, Json::Object(row), timestamp)?);
        }
        let summary = json!({
            "elapsed_ns": self.elapsed_ns,
            "target_exited": self.target_exited,
            "rows": records.len(),
            "incomplete": self.incomplete,
            "counters": self.counters,
            "userspace_drops": self.userspace_drops,
            "pending_at_stop": self.pending_at_stop,
        });
        records.push(self.record("ebpf.capture", summary, self.clock_unix_ns)?);
        Ok(Capture {
            records,
            incomplete: self.incomplete,
        })
    }

    fn event_time(
        &self,
        row: &Map<String, Json>,
        key: &str,
        duration: u64,
        tolerance: u64,
    ) -> Result<u64, &'static str> {
        row.get(key)
            .and_then(Json::as_u64)
            .and_then(|start| start.checked_add(duration))
            .and_then(|end| self.clock_monotonic_ns.checked_sub(end))
            .filter(|delta| *delta <= tolerance)
            .and_then(|delta| self.clock_unix_ns.checked_sub(delta))
            .filter(|time| *time > 0)
            .ok_or("invalid collector event time")
    }

    fn record(&self, event: &str, body: Json, timestamp: u64) -> Result<LogRecord, &'static str> {
        let body = body.to_string();
        if body.len() > 1024 {
            return Err("collector record exceeds byte budget");
        }
        let mut attributes = vec![
            attribute("ebpf.kind".into(), Value::StringValue(self.kind.clone())),
            attribute("process.pid".into(), Value::IntValue(i64::from(self.pid))),
            attribute(
                "process.start_ticks".into(),
                Value::StringValue(self.process_start_ticks.to_string()),
            ),
        ];
        if let Some(id) = self.scope_cgroup_id {
            attributes.push(attribute(
                "ebpf.scope_cgroup_id".into(),
                Value::StringValue(id.to_string()),
            ));
        }
        let mut record = record(body, timestamp, attributes).map_err(|_| "invalid log clock")?;
        record.event_name = event.into();
        Ok(record)
    }
}
