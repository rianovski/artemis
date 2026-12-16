use std::collections::BTreeMap;

use artemis_config::{TailSampling, TraceConfig};
use artemis_protocol::otlp_traces::{self, Error, TraceId};
use bytes::Bytes;
use opentelemetry_proto::tonic::{
    collector::trace::v1::ExportTraceServiceRequest,
    common::v1::{AnyValue, KeyValue, any_value::Value},
    trace::v1::status::StatusCode,
};
use prost::Message;

#[derive(Clone)]
pub(super) struct Frame {
    pub(super) body: Bytes,
    pub(super) spans: usize,
}

pub(super) struct Candidate {
    pub(super) trace: Option<(TraceId, Facts)>,
    pub(super) frame: Frame,
}

pub(super) struct Prepared {
    pub(super) candidates: Vec<Candidate>,
    pub(super) filtered: usize,
    pub(super) sampled_out: usize,
}

#[derive(Clone, prost::Message)]
pub(super) struct Facts {
    #[prost(uint64, optional, tag = "1")]
    earliest: Option<u64>,
    #[prost(uint64, tag = "2")]
    latest: u64,
    #[prost(bool, tag = "3")]
    error: bool,
}

impl Facts {
    pub(super) fn valid(&self) -> bool {
        self.earliest
            .is_some_and(|start| start > 0 && self.latest >= start)
    }

    pub(super) fn add(&mut self, start: u64, end: u64, error: bool) {
        self.earliest = Some(self.earliest.map_or(start, |current| current.min(start)));
        self.latest = self.latest.max(end);
        self.error |= error;
    }

    pub(super) fn merge(&mut self, other: Self) {
        if let Some(start) = other.earliest {
            self.add(start, other.latest, other.error);
        }
    }

    pub(super) fn keep(&self, id: TraceId, policy: &TailSampling) -> bool {
        (policy.sample_errors && self.error)
            || policy.min_duration_ms.is_some_and(|ms| {
                self.latest
                    .saturating_sub(self.earliest.unwrap_or(self.latest))
                    >= ms * 1_000_000
            })
            || sample(id, policy.fallback_sample_ppm)
    }
}

fn sample(id: TraceId, ppm: u32) -> bool {
    let (_, low) = id.split_at(8);
    let mut bytes = [0; 8];
    bytes.copy_from_slice(low);
    u128::from(u64::from_be_bytes(bytes)) * 1_000_000 < (u128::from(ppm) << 64)
}

fn process_resources(
    request: &mut ExportTraceServiceRequest,
    config: &TraceConfig,
) -> Result<(), Error> {
    if request.resource_spans.len() > 256 {
        return Err(Error::Limit("resource count"));
    }
    let processor = &config.resource;
    if processor.set.is_empty() && processor.remove.is_empty() {
        return Ok(());
    }
    let mut bytes = 0;
    for group in &mut request.resource_spans {
        if group.resource.is_none() && processor.set.is_empty() {
            continue;
        }
        let resource = group.resource.get_or_insert_with(Default::default);
        resource
            .attributes
            .retain(|attr| !processor.remove.contains(&attr.key));
        for (key, value) in &processor.set {
            let value = Some(AnyValue {
                value: Some(Value::StringValue(value.clone())),
            });
            if let Some(attr) = resource.attributes.iter_mut().find(|attr| &attr.key == key) {
                attr.value = value;
                attr.key_strindex = 0;
            } else {
                resource.attributes.push(KeyValue {
                    key: key.clone(),
                    value,
                    ..Default::default()
                });
            }
        }
        bytes += resource.encoded_len();
        if bytes > config.limits.max_request_bytes {
            return Err(Error::Limit("resource processing bytes"));
        }
    }
    Ok(())
}

fn frame(entries: &[&otlp_traces::Entry], limit: usize) -> Result<Frame, Error> {
    let request = otlp_traces::pack(entries.iter().copied());
    if request.encoded_len() > limit {
        return Err(Error::Limit("processed trace request bytes"));
    }
    Ok(Frame {
        body: request.encode_to_vec().into(),
        spans: entries.len(),
    })
}

pub(super) fn prepare(
    mut request: ExportTraceServiceRequest,
    config: &TraceConfig,
) -> Result<Prepared, Error> {
    process_resources(&mut request, config)?;
    let normalized = otlp_traces::normalize(request)?;
    if normalized.ignored_profile_references != 0 {
        return Err(Error::Invalid(
            "trace attributes contain profile-only references",
        ));
    }
    let filter = &config.filter;
    let mut prepared = Prepared {
        candidates: Vec::new(),
        filtered: 0,
        sampled_out: 0,
    };
    let mut entries = Vec::new();
    let mut traces: BTreeMap<TraceId, (Facts, Vec<&otlp_traces::Entry>)> = BTreeMap::new();
    for entry in &normalized.entries {
        let service = entry
            .context
            .value
            .resource
            .as_ref()
            .and_then(|resource| {
                resource
                    .attributes
                    .iter()
                    .find(|attr| attr.key == "service.name")
            })
            .and_then(|attr| attr.value.as_ref())
            .and_then(|value| match &value.value {
                Some(Value::StringValue(value)) => Some(value),
                _ => None,
            });
        if filter.drop_span_names.contains(&entry.span.name)
            || (!filter.include_services.is_empty()
                && !service.is_some_and(|service| filter.include_services.contains(service)))
        {
            prepared.filtered += 1;
        } else if !sample(entry.trace_id, config.head_sample_ppm) {
            prepared.sampled_out += 1;
        } else if config.tail.is_some() {
            let (facts, spans) = traces.entry(entry.trace_id).or_default();
            let span = &entry.span;
            facts.add(
                span.start_time_unix_nano,
                span.end_time_unix_nano,
                span.status
                    .as_ref()
                    .is_some_and(|status| status.code == StatusCode::Error as i32),
            );
            spans.push(entry);
        } else {
            entries.push(entry);
        }
    }
    if !entries.is_empty() {
        prepared.candidates.push(Candidate {
            trace: None,
            frame: frame(&entries, config.limits.max_request_bytes)?,
        });
    }
    let mut bytes = 0;
    for (id, (facts, entries)) in traces {
        let frame = frame(&entries, config.limits.max_request_bytes)?;
        bytes += frame.body.len();
        if bytes > config.limits.queue_bytes {
            return Err(Error::Limit("split trace construction bytes"));
        }
        prepared.candidates.push(Candidate {
            trace: Some((id, facts)),
            frame,
        });
    }
    Ok(prepared)
}
