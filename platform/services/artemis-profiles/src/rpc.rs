use std::collections::{BTreeMap, BTreeSet};

use axum::response::Response;

use crate::{
    engine::{Label, MAX_BATCH_PROFILES, Snapshot, label_name, label_value},
    graph::flamegraph,
    query::{MAX_SERIES_PROFILES, NANOS_PER_MILLI, Range, Selection, Selector},
    server::{Error, Profiles, Result},
    wire::{self, Encoding},
};

/// Pyroscope's `pprofsplit.VisitSampleSeries`: a pprof sample's string
/// labels (Alloy's `trace_id`, for one) become series labels, one profile per
/// distinct set, overriding a series label of the same name. `profile_id` and
/// `span_id` stay on the samples for span selectors. A profile without such
/// labels, or one that does not parse (the engine refuses it), is kept as is.
fn split_sample_labels(labels: &[Label], pprof: bytes::Bytes) -> Vec<crate::engine::ProfileData> {
    use prost::Message;
    let whole = || {
        vec![crate::engine::ProfileData {
            labels: labels.to_vec(),
            pprof: pprof.clone(),
        }]
    };
    let Ok((_, profile)) = crate::pprof::Profile::parse(&pprof) else {
        return whole();
    };
    let string = |id: i64| {
        profile
            .string_table
            .get(id as usize)
            .map_or("", String::as_str)
    };
    let moved = |label: &crate::pprof::Label| {
        label.str != 0 && !matches!(string(label.key), "profile_id" | "span_id")
    };
    if !profile
        .sample
        .iter()
        .any(|sample| sample.label.iter().any(moved))
    {
        return whole();
    }
    let mut groups: BTreeMap<Vec<(String, String)>, Vec<crate::pprof::Sample>> = BTreeMap::new();
    for sample in &profile.sample {
        let mut key: Vec<(String, String)> = sample
            .label
            .iter()
            .filter(|label| moved(label))
            .map(|label| (string(label.key).to_owned(), string(label.str).to_owned()))
            .collect();
        key.sort();
        key.dedup_by(|a, b| a.0 == b.0);
        let mut kept = sample.clone();
        kept.label.retain(|label| !moved(label));
        groups.entry(key).or_default().push(kept);
    }
    groups
        .into_iter()
        .map(|(key, samples)| {
            let mut part = (*profile).clone();
            part.sample = samples;
            let mut labels = labels.to_vec();
            for (name, value) in key {
                match labels.iter_mut().find(|label| label.name == name) {
                    Some(label) => label.value = value,
                    None => labels.push(Label { name, value }),
                }
            }
            crate::engine::ProfileData {
                labels,
                pprof: part.encode_to_vec().into(),
            }
        })
        .collect()
}

/// The earliest start (Unix ms) a querier request reads, or `None` for a
/// push or a body that does not decode (the RPC then rejects it as usual).
pub fn request_start(method: Method, content_type: &str, body: &[u8]) -> Option<i64> {
    let encoding = Encoding::parse(content_type).ok()?;
    Some(match method {
        Method::Push => return None,
        Method::ProfileTypes => encoding.decode::<wire::Time>(body).ok()?.start,
        Method::LabelNames => encoding.decode::<wire::LabelNames>(body).ok()?.start,
        Method::LabelValues => encoding.decode::<wire::LabelValues>(body).ok()?.start,
        Method::Series => encoding.decode::<wire::SeriesRequest>(body).ok()?.start,
        Method::Merge => encoding.decode::<wire::Merge>(body).ok()?.start,
        Method::SelectSeries => encoding.decode::<wire::SelectSeries>(body).ok()?.start,
        Method::Diff => {
            let diff = encoding.decode::<wire::Diff>(body).ok()?;
            diff.left
                .iter()
                .chain(&diff.right)
                .map(|side| side.start)
                .min()?
        }
    })
}

#[derive(Clone, Copy)]
pub enum Method {
    Push,
    ProfileTypes,
    LabelNames,
    LabelValues,
    Series,
    Merge,
    SelectSeries,
    Diff,
}

impl Method {
    pub fn from_path(path: &str) -> Option<Self> {
        if path == "/push.v1.PusherService/Push" {
            return Some(Self::Push);
        }
        Some(match path.strip_prefix("/querier.v1.QuerierService/")? {
            "ProfileTypes" => Self::ProfileTypes,
            "LabelNames" => Self::LabelNames,
            "LabelValues" => Self::LabelValues,
            "Series" => Self::Series,
            "SelectMergeStacktraces" => Self::Merge,
            "SelectSeries" => Self::SelectSeries,
            "Diff" => Self::Diff,
            _ => return None,
        })
    }
}

#[cfg(test)]
pub(crate) fn handle(
    service: &Profiles,
    tenant: &str,
    method: Method,
    content_type: &str,
    bytes: &[u8],
    partial: bool,
) -> Result<Response> {
    handle_share(service, tenant, method, content_type, bytes, partial, None)
}

/// `handle`, answering a partial read for `owned`'s share only.
pub fn handle_share(
    service: &Profiles,
    tenant: &str,
    method: Method,
    content_type: &str,
    bytes: &[u8],
    partial: bool,
    owned: Option<crate::engine::Owned>,
) -> Result<Response> {
    let encoding = Encoding::parse(content_type)?;
    if partial {
        use axum::response::IntoResponse as _;
        use prost::Message as _;
        // A querier's request: the halves it merges (always protobuf).
        let message: Vec<u8> = match method {
            Method::Merge => {
                let (stacks, count, _) =
                    merge_stacks(service, tenant, encoding.decode(bytes)?, owned.clone())?;
                crate::cluster::StacksPartial::from_stacks(&stacks, count).encode_to_vec()
            }
            Method::Diff => {
                let req: wire::Diff = encoding.decode(bytes)?;
                let left = merge_stacks(
                    service,
                    tenant,
                    req.left
                        .ok_or(Error::invalid("left profile selection required"))?,
                    owned.clone(),
                )?;
                let right = merge_stacks(
                    service,
                    tenant,
                    req.right
                        .ok_or(Error::invalid("right profile selection required"))?,
                    owned.clone(),
                )?;
                crate::cluster::DiffPartial {
                    left: Some(crate::cluster::StacksPartial::from_stacks(&left.0, left.1)),
                    right: Some(crate::cluster::StacksPartial::from_stacks(
                        &right.0, right.1,
                    )),
                }
                .encode_to_vec()
            }
            Method::SelectSeries => {
                let req: wire::SelectSeries = encoding.decode(bytes)?;
                crate::cluster::SeriesPartial::from_groups(series_groups(
                    service,
                    tenant,
                    &req,
                    owned.clone(),
                )?)
                .encode_to_vec()
            }
            _ => return Err(Error::invalid("partial reads are merges and time series")),
        };
        return Ok((
            [(axum::http::header::CONTENT_TYPE, "application/proto")],
            message,
        )
            .into_response());
    }
    match method {
        Method::Push => {
            let request: wire::Push = encoding.decode(bytes)?;
            if request.series.is_empty() || request.series.len() > MAX_BATCH_PROFILES {
                return Err(Error::invalid("invalid profile series count"));
            }
            let mut rows = Vec::new();
            for series in request.series {
                // Labels are checked (Pyroscope's rules) and `__delta__`
                // dropped by the engine.
                if series.samples.is_empty()
                    || rows.len() + series.samples.len() > MAX_BATCH_PROFILES
                {
                    return Err(Error::limit("profile push rows"));
                }
                for sample in series.samples {
                    rows.extend(split_sample_labels(&series.labels, sample.raw_profile));
                }
            }
            if let Some(distributor) = service.distributor() {
                distributor.accept(tenant, rows)?;
                return encoding.encode(wire::Empty {});
            }
            // Split profiles may pass one batch; a retry of the whole push is
            // harmless, the parts already written are duplicates.
            for chunk in rows.chunks(MAX_BATCH_PROFILES) {
                service.ingest(tenant, chunk.to_vec())?;
            }
            encoding.encode(wire::Empty {})
        }
        Method::ProfileTypes => encoding.encode(types(service, tenant, encoding.decode(bytes)?)?),
        Method::LabelNames => {
            let req: wire::LabelNames = encoding.decode(bytes)?;
            encoding.encode(names(
                service,
                tenant,
                req.start,
                req.end,
                req.matchers,
                None,
            )?)
        }
        Method::LabelValues => {
            let req: wire::LabelValues = encoding.decode(bytes)?;
            if !label_name(&req.name) {
                return Err(Error::invalid("invalid requested label name"));
            }
            encoding.encode(names(
                service,
                tenant,
                req.start,
                req.end,
                req.matchers,
                Some(&req.name),
            )?)
        }
        Method::Series => encoding.encode(series(service, tenant, encoding.decode(bytes)?)?),
        Method::Merge => encoding.encode(merge(service, tenant, encoding.decode(bytes)?)?),
        Method::SelectSeries => {
            encoding.encode(select_series(service, tenant, encoding.decode(bytes)?)?)
        }
        Method::Diff => encoding.encode(diff(service, tenant, encoding.decode(bytes)?)?),
    }
}

fn snapshot(service: &Profiles, tenant: &str, range: Range) -> Result<Snapshot> {
    Ok(service.engine()?.snapshot(tenant, range.start, range.end)?)
}

fn types(service: &Profiles, tenant: &str, req: wire::Time) -> Result<wire::Types> {
    let range = Range::millis(req.start, req.end, true)?;
    let mut types = BTreeSet::new();
    for key in snapshot(service, tenant, range)?.series() {
        types.extend(key.types.iter().cloned());
        if types.len() > 1024 {
            return Err(Error::limit("discovered profile types"));
        }
    }
    Ok(wire::Types {
        profile_types: types.into_iter().collect(),
    })
}

fn selectors(matchers: &[String]) -> Result<Vec<Selector>> {
    if matchers.len() > 16 {
        return Err(Error::limit("too many label selectors"));
    }
    Ok(matchers
        .iter()
        .map(|matcher| Selector::parse(matcher))
        .collect::<std::result::Result<_, _>>()?)
}

fn names(
    service: &Profiles,
    tenant: &str,
    start: i64,
    end: i64,
    matchers: Vec<String>,
    label: Option<&str>,
) -> Result<wire::Names> {
    let range = Range::millis(start, end, true)?;
    let selectors = selectors(&matchers)?;
    let mut names = BTreeSet::new();
    for labels in typed_series(&snapshot(service, tenant, range)?, &selectors)? {
        if let Some(label) = label {
            names.extend(label_value(&labels, label).map(str::to_owned));
        } else {
            names.extend(labels.into_iter().map(|label| label.name));
        }
        if names.len() > 4096 {
            return Err(Error::limit("discovered profile label values"));
        }
    }
    Ok(wire::Names {
        names: names.into_iter().collect(),
    })
}

fn series(
    service: &Profiles,
    tenant: &str,
    req: wire::SeriesRequest,
) -> Result<wire::SeriesResponse> {
    let range = Range::millis(req.start, req.end, true)?;
    let selectors = selectors(&req.matchers)?;
    validate_label_names(&req.label_names)?;
    let mut series = BTreeSet::new();
    for labels in typed_series(&snapshot(service, tenant, range)?, &selectors)? {
        let labels: Vec<_> = labels
            .into_iter()
            .filter(|label| req.label_names.is_empty() || req.label_names.contains(&label.name))
            .collect();
        series.insert(labels);
        if series.len() > 1024 {
            return Err(Error::limit("discovered profile series"));
        }
    }
    Ok(wire::SeriesResponse {
        labels_set: series
            .into_iter()
            .map(|labels| wire::Labels { labels })
            .collect(),
    })
}

/// Pyroscope's view of stored profiles: one label set per sample type, with
/// `__profile_type__`, `__type__`, `__unit__`, `__period_type__`,
/// `__period_unit__` and `__service_name__` added. Discovery lists them and
/// matchers may name them, as Grafana's `{__profile_type__="…"}` does.
fn typed_series(snapshot: &Snapshot, selectors: &[Selector]) -> Result<Vec<Vec<Label>>> {
    let mut out = Vec::new();
    for key in snapshot.series() {
        let service = label_value(&key.labels, "service_name").unwrap_or_default();
        for kind in &key.types {
            let mut labels = key.labels.clone();
            for (name, value) in [
                ("__period_type__", kind.period_type.as_str()),
                ("__period_unit__", kind.period_unit.as_str()),
                ("__profile_type__", kind.id.as_str()),
                ("__service_name__", service),
                ("__type__", kind.sample_type.as_str()),
                ("__unit__", kind.sample_unit.as_str()),
            ] {
                if !value.is_empty() {
                    labels.push(Label {
                        name: name.into(),
                        value: value.into(),
                    });
                }
            }
            labels.sort_by(|left, right| left.name.cmp(&right.name));
            if selectors.is_empty() || selectors.iter().any(|selector| selector.matches(&labels)) {
                out.push(labels);
            }
        }
        if out.len() > 65_536 {
            return Err(Error::limit("discovered profile series"));
        }
    }
    Ok(out)
}

fn validate_label_names(names: &[String]) -> Result<()> {
    if names.len() > 16 || names.iter().any(|name| !label_name(name)) {
        return Err(Error::invalid("invalid grouping or discovery label names"));
    }
    Ok(())
}

pub(crate) fn merge_selection(req: wire::Merge) -> Result<(Selection, usize)> {
    if !(0..=1).contains(&req.format)
        || req.stack_trace_selector.is_some()
        || req.r#async.is_some()
        || !req.trace_id_selector.is_empty()
        || !req.span_selector.is_empty()
    {
        return Err(Error::invalid("unsupported flame graph option"));
    }
    let max_nodes = match req.max_nodes.unwrap_or_default() {
        0 => 2048,
        limit @ 1..=16_384 => limit as usize,
        _ => return Err(Error::invalid("invalid flame graph maxNodes")),
    };
    let selection = Selection::new(
        Range::millis(req.start, req.end, false)?,
        &req.label_selector,
        req.profile_type_id,
        req.profile_id_selector,
    )?;
    Ok((selection, max_nodes))
}

/// A merge's stacks, the profiles merged and its `maxNodes`.
pub(crate) fn merge_stacks(
    service: &Profiles,
    tenant: &str,
    req: wire::Merge,
    owned: Option<crate::engine::Owned>,
) -> Result<(crate::stacks::Stacks, usize, usize)> {
    let (selection, max_nodes) = merge_selection(req)?;
    let snapshot = selection.snapshot(&*service.engine()?, tenant)?.only(owned);
    let (stacks, count) = selection.merge(&snapshot)?;
    Ok((stacks, count, max_nodes))
}

pub(crate) fn graph_response(
    stacks: crate::stacks::Stacks,
    count: usize,
    max_nodes: usize,
) -> Result<wire::GraphResponse> {
    let flamegraph = if count == 0 {
        None
    } else {
        Some(flamegraph(stacks, None, max_nodes)?)
    };
    Ok(wire::GraphResponse { flamegraph })
}

fn merge(service: &Profiles, tenant: &str, req: wire::Merge) -> Result<wire::GraphResponse> {
    let (stacks, count, max_nodes) = merge_stacks(service, tenant, req, None)?;
    graph_response(stacks, count, max_nodes)
}

fn diff(service: &Profiles, tenant: &str, req: wire::Diff) -> Result<wire::GraphResponse> {
    let (left, left_nodes) = merge_selection(
        req.left
            .ok_or(Error::invalid("left profile selection required"))?,
    )?;
    let (right, right_nodes) = merge_selection(
        req.right
            .ok_or(Error::invalid("right profile selection required"))?,
    )?;
    if left.type_id != right.type_id {
        return Err(Error::invalid("diff requires identical profile types"));
    }
    let (left_rows, right_rows) = {
        let engine = service.engine()?;
        (
            left.snapshot(&engine, tenant)?,
            right.snapshot(&engine, tenant)?,
        )
    };
    Ok(wire::GraphResponse {
        flamegraph: Some(flamegraph(
            left.merge(&left_rows)?.0,
            Some(right.merge(&right_rows)?.0),
            left_nodes.min(right_nodes),
        )?),
    })
}

/// Per group (its `groupBy` labels) and step: the profiles' summed values
/// and how many there were.
pub(crate) type SeriesGroups = BTreeMap<Vec<Label>, BTreeMap<i64, (i128, u32)>>;

fn select_series(
    service: &Profiles,
    tenant: &str,
    req: wire::SelectSeries,
) -> Result<wire::TimeSeriesResponse> {
    let limit = series_limit(&req)?;
    let groups = series_groups(service, tenant, &req, None)?;
    Ok(finish_series(groups, req.aggregation, limit))
}

/// The request's checks; its series limit.
pub(crate) fn series_limit(req: &wire::SelectSeries) -> Result<usize> {
    validate_label_names(&req.group_by)?;
    let step_ms = req.step * 1000.0;
    if !step_ms.is_finite()
        || !(1.0..=86_400_000.0).contains(&step_ms)
        || req.stack_trace_selector.is_some()
        || !(0..=1).contains(&req.exemplar_type)
        || !matches!(req.aggregation, None | Some(0 | 1))
    {
        return Err(Error::invalid("unsupported time series option"));
    }
    match req.limit.unwrap_or_default() {
        0 => Ok(1024),
        limit @ 1..=1024 => Ok(limit as usize),
        _ => Err(Error::invalid("invalid time series limit")),
    }
}

pub(crate) fn series_groups(
    service: &Profiles,
    tenant: &str,
    req: &wire::SelectSeries,
    owned: Option<crate::engine::Owned>,
) -> Result<SeriesGroups> {
    series_limit(req)?;
    let step_ms = req.step * 1000.0;
    let range = Range::millis(req.start, req.end, false)?;
    let selection = Selection::new(
        range,
        &req.label_selector,
        req.profile_type_id.clone(),
        Vec::new(),
    )?;
    let snapshot = selection.snapshot(&*service.engine()?, tenant)?.only(owned);
    let step = step_ms as i64;
    let mut groups = SeriesGroups::new();
    // The per-type totals were summed at ingest: no pprof is decoded.
    selection.visit(&snapshot, MAX_SERIES_PROFILES, |key, index, entry| {
        let time = entry.time_nanos / NANOS_PER_MILLI;
        let bucket = req.start + ((time - req.start + step - 1) / step) * step;
        if bucket > req.end {
            return Ok(());
        }
        let labels: Vec<_> = key
            .labels
            .iter()
            .filter(|label| req.group_by.contains(&label.name))
            .cloned()
            .collect();
        let point = groups.entry(labels).or_default().entry(bucket).or_default();
        point.0 += i128::from(entry.totals[index]);
        point.1 += 1;
        Ok(())
    })?;
    Ok(groups)
}

pub(crate) fn finish_series(
    groups: SeriesGroups,
    aggregation: Option<i32>,
    limit: usize,
) -> wire::TimeSeriesResponse {
    let mut series: Vec<_> = groups
        .into_iter()
        .map(|(labels, points)| wire::TimeSeries {
            labels,
            points: points
                .into_iter()
                .map(|(timestamp, (sum, count))| wire::Point {
                    timestamp,
                    value: if aggregation == Some(1) {
                        sum as f64 / f64::from(count)
                    } else {
                        sum as f64
                    },
                })
                .collect(),
        })
        .collect();
    if series.len() > limit {
        series.sort_by(|a, b| {
            let sum = |series: &wire::TimeSeries| {
                series.points.iter().map(|point| point.value).sum::<f64>()
            };
            sum(b)
                .total_cmp(&sum(a))
                .then_with(|| a.labels.cmp(&b.labels))
        });
        series.truncate(limit);
        series.sort_by(|a, b| a.labels.cmp(&b.labels));
    }
    wire::TimeSeriesResponse { series }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pprof::{Profile, Sample, ValueType};
    use axum::{http::StatusCode, response::IntoResponse};
    use prost::Message;

    #[test]
    fn request_start_reads_the_window_and_diff_takes_the_earlier_side() {
        let json = "application/json";
        let merge = br#"{"profileTypeID":"x","labelSelector":"{}","start":"5000","end":"9000"}"#;
        assert_eq!(request_start(Method::Merge, json, merge), Some(5000));
        let types = br#"{"start":7000,"end":9000}"#;
        assert_eq!(request_start(Method::ProfileTypes, json, types), Some(7000));
        let diff = br#"{"left":{"profileTypeID":"x","labelSelector":"{}","start":"4000","end":"5000"},
                        "right":{"profileTypeID":"x","labelSelector":"{}","start":"8000","end":"9000"}}"#;
        assert_eq!(request_start(Method::Diff, json, diff), Some(4000));
        assert_eq!(request_start(Method::Push, json, b"{}"), None);
        assert_eq!(request_start(Method::Merge, json, b"not json"), None);
    }

    fn block_profile(time_nanos: i64) -> Vec<u8> {
        let contentions = ValueType { r#type: 1, unit: 2 };
        Profile {
            string_table: ["", "contentions", "count", "delay", "nanoseconds"]
                .map(String::from)
                .into(),
            sample_type: vec![contentions.clone(), ValueType { r#type: 3, unit: 4 }],
            sample: vec![Sample {
                value: vec![3, 900],
                ..Default::default()
            }],
            time_nanos,
            period_type: Some(contentions),
            period: 1,
            ..Default::default()
        }
        .encode_to_vec()
    }

    fn label(name: &str, value: &str) -> Label {
        Label {
            name: name.into(),
            value: value.into(),
        }
    }

    async fn call(service: &Profiles, method: &str, body: serde_json::Value) -> serde_json::Value {
        let method = Method::from_path(&format!("/querier.v1.QuerierService/{method}")).unwrap();
        let response = handle(
            service,
            "t",
            method,
            "application/json",
            body.to_string().as_bytes(),
            false,
        )
        .unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn labelled_profile(time_nanos: i64) -> Vec<u8> {
        use crate::pprof::Label as Tag;
        let contentions = ValueType { r#type: 1, unit: 2 };
        let tag = |key, str| Tag {
            key,
            str,
            ..Default::default()
        };
        // strings: 5 trace_id, 6 a, 7 b, 8 profile_id, 9 p1, 10 thread
        let sample = |value, label| Sample {
            value: vec![value, value * 100],
            label,
            ..Default::default()
        };
        Profile {
            string_table: [
                "",
                "contentions",
                "count",
                "delay",
                "nanoseconds",
                "trace_id",
                "a",
                "b",
                "profile_id",
                "p1",
                "thread",
            ]
            .map(String::from)
            .into(),
            sample_type: vec![contentions.clone(), ValueType { r#type: 3, unit: 4 }],
            sample: vec![
                sample(1, vec![tag(5, 6)]),
                sample(2, vec![tag(5, 6), tag(8, 9)]),
                sample(
                    4,
                    vec![
                        tag(5, 7),
                        Tag {
                            key: 10,
                            num: 3,
                            ..Default::default()
                        },
                    ],
                ),
                sample(8, vec![]),
            ],
            time_nanos,
            period_type: Some(contentions),
            period: 1,
            ..Default::default()
        }
        .encode_to_vec()
    }

    #[test]
    fn string_sample_labels_become_series_as_pyroscope_splits_them() {
        let series = vec![label("__name__", "block"), label("service_name", "s")];
        let parts = split_sample_labels(&series, labelled_profile(1_000).into());
        let mut seen = Vec::new();
        for part in &parts {
            let (_, profile) = crate::pprof::Profile::parse(&part.pprof).unwrap();
            let trace = label_value(&part.labels, "trace_id").map(str::to_owned);
            let values: Vec<i64> = profile
                .sample
                .iter()
                .map(|sample| sample.value[0])
                .collect();
            let kept: Vec<String> = profile
                .sample
                .iter()
                .flat_map(|sample| &sample.label)
                .map(|label| profile.string_table[label.key as usize].clone())
                .collect();
            seen.push((trace, values, kept));
        }
        seen.sort();
        assert_eq!(
            seen,
            [
                (None, vec![8], vec![]),
                (Some("a".into()), vec![1, 2], vec!["profile_id".to_owned()]),
                (Some("b".into()), vec![4], vec!["thread".to_owned()]),
            ]
        );
        // Without string sample labels the pushed bytes stay as they are.
        let plain = block_profile(1_000);
        let parts = split_sample_labels(&series, plain.clone().into());
        assert_eq!(
            (parts.len(), parts[0].pprof.as_ref()),
            (1, plain.as_slice())
        );
    }

    #[tokio::test]
    async fn a_trace_id_sample_label_is_a_queryable_series_label() {
        let dir = tempfile::tempdir().unwrap();
        let config = crate::config::Config {
            data_dir: dir.path().join("profiles"),
            credentials: vec![artemis_auth::Credential {
                tenant: "t".into(),
                token_sha256: "a".repeat(64),
                access: artemis_auth::Access::ReadWrite,
            }],
            ..Default::default()
        };
        let service = Profiles::open(config).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as i64
            - 60_000_000_000;
        let push = wire::Push {
            series: vec![wire::RawSeries {
                labels: vec![label("__name__", "block"), label("service_name", "s")],
                samples: vec![wire::RawSample {
                    raw_profile: labelled_profile(now).into(),
                    id: String::new(),
                }],
            }],
        };
        handle(
            &service,
            "t",
            Method::Push,
            "application/proto",
            &push.encode_to_vec(),
            false,
        )
        .unwrap();
        let window = serde_json::json!({
            "start": now / 1_000_000 - 60_000, "end": now / 1_000_000 + 60_000,
        });
        let mut values = call(
            &service,
            "LabelValues",
            serde_json::json!({"start": window["start"], "end": window["end"], "name": "trace_id"}),
        )
        .await["names"]
            .clone();
        values
            .as_array_mut()
            .unwrap()
            .sort_by_key(|v| v.to_string());
        assert_eq!(values, serde_json::json!(["a", "b"]));
    }

    #[tokio::test]
    async fn settings_change_retention_while_running_and_only_with_the_admin_token() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;
        let dir = tempfile::tempdir().unwrap();
        let admin = "z".repeat(43);
        let config = crate::config::Config {
            data_dir: dir.path().join("profiles"),
            credentials: vec![artemis_auth::Credential {
                tenant: "t".into(),
                token_sha256: "a".repeat(64),
                access: artemis_auth::Access::ReadWrite,
            }],
            admin_token_sha256: Some(artemis_auth::encode_verifier(
                &artemis_auth::hash_token(admin.as_bytes()).unwrap(),
            )),
            ..Default::default()
        };
        let service = Profiles::open(config.clone()).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let recent = now.as_nanos() as i64 - 60_000_000_000;
        let old = recent - 3 * 3_600_000_000_000;
        let push = wire::Push {
            series: [("old", old), ("new", recent)]
                .into_iter()
                .map(|(name, time)| wire::RawSeries {
                    labels: vec![label("__name__", "block"), label("service_name", name)],
                    samples: vec![wire::RawSample {
                        raw_profile: block_profile(time).into(),
                        id: String::new(),
                    }],
                })
                .collect(),
        };
        handle(
            &service,
            "t",
            Method::Push,
            "application/proto",
            &push.encode_to_vec(),
            false,
        )
        .unwrap();
        let services = |service: Profiles| async move {
            let names = call(
                &service,
                "LabelValues",
                serde_json::json!({
                    "start": now.as_millis() as i64 - 5 * 3_600_000,
                    "end": now.as_millis() as i64 + 60_000,
                    "name": "service_name",
                }),
            )
            .await;
            names["names"].clone()
        };
        assert_eq!(
            services(service.clone()).await,
            serde_json::json!(["new", "old"])
        );
        let put = |token: Option<&str>, body: &'static str| {
            let mut request = Request::put("/settings");
            if let Some(token) = token {
                request = request.header("authorization", format!("Bearer {token}"));
            }
            request.body(Body::from(body)).unwrap()
        };
        let body = r#"{"retention_secs":3600,"disk_guard":{"high_pct":99,"low_pct":98}}"#;
        let status = |request: Request<Body>| {
            let router = service.admin_router();
            async move { router.oneshot(request).await.unwrap().status().as_u16() }
        };
        assert_eq!(status(put(None, body)).await, 403);
        assert_eq!(status(put(Some(&"a".repeat(43)), body)).await, 403);
        assert_eq!(
            status(put(Some(&admin), r#"{"retention_secs":10}"#)).await,
            400
        );
        assert_eq!(status(put(Some(&admin), body)).await, 200);
        service.maintenance().await.unwrap();
        assert_eq!(services(service.clone()).await, serde_json::json!(["new"]));
        let response = service
            .admin_router()
            .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let text = axum::body::to_bytes(response.into_body(), 65_536)
            .await
            .unwrap();
        let text = String::from_utf8(text.to_vec()).unwrap();
        assert!(
            text.contains("artemis_profiles_retention_seconds 3600\n"),
            "{text}"
        );
        drop(service);
        let service = Profiles::open(config).unwrap();
        let response = service
            .admin_router()
            .oneshot(Request::get("/settings").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let saved: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(saved["retention_secs"], 3600);
    }

    #[tokio::test]
    async fn agent_sized_pushes_drop_delta_and_expose_pyroscope_type_labels() {
        let dir = tempfile::tempdir().unwrap();
        let service = Profiles::open(crate::config::Config {
            data_dir: dir.path().join("profiles"),
            credentials: vec![artemis_auth::Credential {
                tenant: "t".into(),
                token_sha256: "a".repeat(64),
                access: artemis_auth::Access::ReadWrite,
            }],
            ..Default::default()
        })
        .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let time = now.as_nanos() as i64 - 60_000_000_000;
        // More series than the old 16-profile cap: one per profiled container.
        let push = wire::Push {
            series: (0..20)
                .map(|index| wire::RawSeries {
                    labels: vec![
                        label("__name__", "block"),
                        label("__delta__", "false"),
                        label("service_name", &format!("svc-{index}")),
                    ],
                    samples: vec![wire::RawSample {
                        raw_profile: block_profile(time).into(),
                        id: String::new(),
                    }],
                })
                .collect(),
        };
        handle(
            &service,
            "t",
            Method::Push,
            "application/proto",
            &push.encode_to_vec(),
            false,
        )
        .unwrap();
        let start = now.as_millis() as i64 - 3_600_000;
        let end = now.as_millis() as i64 + 60_000;
        let delay = r#"{__profile_type__="block:delay:nanoseconds:contentions:count"}"#;
        let names = call(
            &service,
            "LabelNames",
            serde_json::json!({"start": start, "end": end, "matchers": [delay]}),
        )
        .await;
        let names: Vec<&str> = names["names"]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "__name__",
                "__period_type__",
                "__period_unit__",
                "__profile_type__",
                "__service_name__",
                "__type__",
                "__unit__",
                "service_name"
            ]
        );
        let types = call(
            &service,
            "LabelValues",
            serde_json::json!({"start": start, "end": end, "name": "__profile_type__"}),
        )
        .await;
        assert_eq!(
            types["names"],
            serde_json::json!([
                "block:contentions:count:contentions:count",
                "block:delay:nanoseconds:contentions:count"
            ])
        );
        let series = call(
            &service,
            "Series",
            serde_json::json!({"start": start, "end": end, "matchers": [delay],
                "labelNames": ["service_name", "__type__"]}),
        )
        .await;
        let series = series["labelsSet"].as_array().unwrap();
        assert_eq!(series.len(), 20);
        assert_eq!(series[0]["labels"][0]["name"], "__type__");
        assert_eq!(series[0]["labels"][0]["value"], "delay");
    }

    /// A CPU profile whose samples are chains of `depths` frames, leaf first.
    fn deep_cpu_profile(time_nanos: i64, depths: &[usize]) -> Vec<u8> {
        use crate::pprof::{Function, Line, Location};
        let deepest = depths.iter().copied().max().unwrap_or(0) as u64;
        let mut strings: Vec<String> = ["", "cpu", "nanoseconds"].map(String::from).into();
        let mut functions = Vec::new();
        let mut locations = Vec::new();
        for id in 1..=deepest {
            strings.push(format!("frame_{id}"));
            functions.push(Function {
                id,
                name: strings.len() as i64 - 1,
                ..Default::default()
            });
            locations.push(Location {
                id,
                line: vec![Line {
                    function_id: id,
                    ..Default::default()
                }],
                ..Default::default()
            });
        }
        let cpu = ValueType { r#type: 1, unit: 2 };
        Profile {
            string_table: strings,
            sample_type: vec![cpu.clone()],
            sample: depths
                .iter()
                .map(|&depth| Sample {
                    // Leaf first: frame_1 is the leaf, frame_<depth> the root.
                    location_id: (1..=depth as u64).collect(),
                    value: vec![10_000_000],
                    ..Default::default()
                })
                .collect(),
            function: functions,
            location: locations,
            time_nanos,
            period_type: Some(cpu),
            period: 10_000_000,
            ..Default::default()
        }
        .encode_to_vec()
    }

    fn open_profiles(dir: &std::path::Path, name: &str) -> Profiles {
        Profiles::open(crate::config::Config {
            data_dir: dir.join(name),
            credentials: vec![artemis_auth::Credential {
                tenant: "t".into(),
                token_sha256: "a".repeat(64),
                access: artemis_auth::Access::ReadWrite,
            }],
            ..Default::default()
        })
        .unwrap()
    }

    /// 30 series over 3 minutes; some carry `__delta__` or an empty label,
    /// which the store drops.
    fn test_pushes(now: std::time::Duration) -> Vec<(Vec<Label>, Vec<u8>, Vec<u8>)> {
        let mut out = Vec::new();
        for index in 0..30usize {
            let mut labels = vec![
                label("__name__", "process_cpu"),
                label("service_name", &format!("svc-{}", index % 7)),
                label("pod", &format!("pod-{index}")),
            ];
            if index % 4 == 1 {
                labels.push(label("__delta__", "false"));
            }
            if index % 5 == 2 {
                labels.push(label("node", ""));
            }
            for minute in 0..3i64 {
                let time = now.as_nanos() as i64 - (minute * 60 + index as i64) * 1_000_000_000;
                let depths = [3 + index % 5, 7, 2 + (index + minute as usize) % 9, 12];
                let pprof = deep_cpu_profile(time, &depths);
                let push = wire::Push {
                    series: vec![wire::RawSeries {
                        labels: labels.clone(),
                        samples: vec![wire::RawSample {
                            raw_profile: pprof.clone().into(),
                            id: String::new(),
                        }],
                    }],
                }
                .encode_to_vec();
                out.push((labels.clone(), pprof, push));
            }
        }
        out
    }

    fn push_to(service: &Profiles, push: &[u8]) {
        handle(service, "t", Method::Push, "application/proto", push, false).unwrap();
    }

    /// One store against three shards merged as a querier merges them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shards_merge_to_the_single_store_answer() {
        let dir = tempfile::tempdir().unwrap();
        let single = open_profiles(dir.path(), "single");
        let shards: Vec<Profiles> = (0..3)
            .map(|i| open_profiles(dir.path(), &format!("shard{i}")))
            .collect();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        for (labels, _, push) in test_pushes(now) {
            push_to(&single, &push);
            push_to(
                &shards[(crate::cluster::series_key(&labels) % 3) as usize],
                &push,
            );
        }
        let asked: Vec<(&Profiles, Option<crate::engine::Owned>)> =
            shards.iter().map(|shard| (shard, None)).collect();
        assert_shards_match(&single, &asked, now).await;
    }

    /// RF=2 from a time in the middle of the data (older profiles keep one
    /// owner): with all three ingesters and with each one down, every
    /// profile is counted once, late ones and relabelled series included.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn replicated_shards_count_each_profile_once() {
        let dir = tempfile::tempdir().unwrap();
        let single = open_profiles(dir.path(), "single");
        let shards: Vec<Profiles> = (0..3)
            .map(|i| open_profiles(dir.path(), &format!("shard{i}")))
            .collect();
        let members: Vec<String> = (0..3)
            .map(|i| format!("http://artemis-profiles-ingester-{i}.artemis-profiles-ingester:9015"))
            .collect();
        let ring = std::sync::Arc::new(artemis_cluster::ring::Ring::new(&members, 2).unwrap());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let since_ms = now.as_millis() as u64 - 90_000;
        let (mut one, mut two) = (0, 0);
        for (labels, pprof, push) in test_pushes(now) {
            push_to(&single, &push);
            let row = crate::engine::ProfileData {
                labels,
                pprof: pprof.into(),
            };
            let (_, owners) = crate::cluster::place(&ring, since_ms as i64 * 1_000_000, &row);
            match owners.len() {
                1 => one += 1,
                _ => two += 1,
            }
            for owner in owners {
                push_to(&shards[owner], &push);
            }
        }
        assert!(one > 20 && two > 20, "{one} {two}");
        for live in [vec![0, 1, 2], vec![1, 2], vec![0, 2], vec![0, 1]] {
            let asked: Vec<(&Profiles, Option<crate::engine::Owned>)> = live
                .iter()
                .map(|&me| {
                    let header = artemis_cluster::live::header(&ring, me, &live);
                    (
                        &shards[me],
                        Some(crate::cluster::owned(&ring, since_ms, &header).unwrap()),
                    )
                })
                .collect();
            if live.len() == 3 {
                assert_shards_match(&single, &asked, now).await;
            } else {
                // A down ingester takes its RF=1 profiles with it; the
                // replicated part must still be whole and counted once.
                let since = since_ms as i64;
                assert_shards_match_from(&single, &asked, now, Some(since)).await;
            }
        }
    }

    async fn assert_shards_match(
        single: &Profiles,
        shards: &[(&Profiles, Option<crate::engine::Owned>)],
        now: std::time::Duration,
    ) {
        assert_shards_match_from(single, shards, now, None).await;
    }

    async fn assert_shards_match_from(
        single: &Profiles,
        shards: &[(&Profiles, Option<crate::engine::Owned>)],
        now: std::time::Duration,
        from_ms: Option<i64>,
    ) {
        let start = from_ms.unwrap_or(now.as_millis() as i64 - 600_000);
        let end = now.as_millis() as i64 + 60_000;
        let cpu = "process_cpu:cpu:nanoseconds:cpu:nanoseconds";
        let body = |method: &str, value: serde_json::Value| (method.to_owned(), value.to_string());
        let partial = |method: Method, body: &str| -> Vec<bytes::Bytes> {
            shards
                .iter()
                .map(|(shard, owned)| {
                    let response = handle_share(
                        shard,
                        "t",
                        method,
                        "application/json",
                        body.as_bytes(),
                        true,
                        owned.clone(),
                    )
                    .unwrap();
                    futures_bytes(response)
                })
                .collect()
        };
        for (method, request) in [
            body(
                "SelectMergeStacktraces",
                serde_json::json!({"start": start, "end": end, "labelSelector": "{}", "profileTypeID": cpu, "maxNodes": 6}),
            ),
            body(
                "SelectMergeStacktraces",
                serde_json::json!({"start": start, "end": end, "labelSelector": "{service_name=\"svc-3\"}", "profileTypeID": cpu}),
            ),
            body(
                "SelectSeries",
                serde_json::json!({"start": start, "end": end, "labelSelector": "{}", "profileTypeID": cpu, "groupBy": ["service_name"], "step": 60.0}),
            ),
            body(
                "SelectSeries",
                serde_json::json!({"start": start, "end": end, "labelSelector": "{}", "profileTypeID": cpu, "groupBy": ["pod"], "step": 120.0, "aggregation": 1, "limit": 5}),
            ),
        ] {
            let want = call(single, &method, serde_json::from_str(&request).unwrap()).await;
            let rpc = Method::from_path(&format!("/querier.v1.QuerierService/{method}")).unwrap();
            let parts = partial(rpc, &request);
            let got = match rpc {
                Method::Merge => {
                    let req: wire::Merge = wire::json(request.as_bytes()).unwrap();
                    let (_, max_nodes) = merge_selection(req).unwrap();
                    let parts = parts
                        .iter()
                        .map(|b| crate::cluster::StacksPartial::decode(b.as_ref()).unwrap())
                        .collect();
                    let (stacks, count) = crate::cluster::merge_stacks(parts).unwrap();
                    serde_json::to_value(graph_response(stacks, count, max_nodes).unwrap()).unwrap()
                }
                _ => {
                    let req: wire::SelectSeries = wire::json(request.as_bytes()).unwrap();
                    let limit = series_limit(&req).unwrap();
                    let mut groups = SeriesGroups::new();
                    for b in &parts {
                        for group in crate::cluster::SeriesPartial::decode(b.as_ref())
                            .unwrap()
                            .groups
                        {
                            let points = groups.entry(group.labels).or_default();
                            for ((time, sum), count) in
                                group.times.into_iter().zip(group.sums).zip(group.counts)
                            {
                                let point = points.entry(time).or_default();
                                point.0 += i128::from(sum);
                                point.1 += count;
                            }
                        }
                    }
                    serde_json::to_value(finish_series(groups, req.aggregation, limit)).unwrap()
                }
            };
            assert!(want.to_string().len() > 40, "{method}: {want}");
            assert_eq!(got, want, "{method} {request}");
        }
    }

    fn futures_bytes(response: Response) -> bytes::Bytes {
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current()
                .block_on(axum::body::to_bytes(response.into_body(), 64 << 20))
                .unwrap()
        })
    }

    #[tokio::test]
    async fn alloy_shaped_pushes_are_accepted_like_pyroscope() {
        let dir = tempfile::tempdir().unwrap();
        let service = Profiles::open(crate::config::Config {
            data_dir: dir.path().join("profiles"),
            credentials: vec![artemis_auth::Credential {
                tenant: "t".into(),
                token_sha256: "a".repeat(64),
                access: artemis_auth::Access::ReadWrite,
            }],
            ..Default::default()
        })
        .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let time = now.as_nanos() as i64 - 60_000_000_000;
        let long = "c".repeat(2048);
        let alloy = |extra: &[(&str, &str)], depths: &[usize]| {
            let mut labels = vec![
                label("__name__", "process_cpu"),
                label("__delta__", "false"),
                label("service_name", "demo/api"),
                // pyroscope.ebpf and discovery relabeling: OTel-style names.
                label("service.name", "demo/api"),
                label("k8s.pod.name", "api-7d9c"),
                label("container.id", &long),
            ];
            labels.extend(extra.iter().map(|(name, value)| label(name, value)));
            wire::Push {
                series: vec![wire::RawSeries {
                    labels,
                    samples: vec![wire::RawSample {
                        raw_profile: deep_cpu_profile(time, depths).into(),
                        id: String::new(),
                    }],
                }],
            }
            .encode_to_vec()
        };
        let push = |body: Vec<u8>| {
            handle(
                &service,
                "t",
                Method::Push,
                "application/proto",
                &body,
                false,
            )
        };
        // The hub's deepest stacks and one deeper than Pyroscope's 1000.
        push(alloy(&[], &[290, 1200])).unwrap();
        let start = now.as_millis() as i64 - 3_600_000;
        let end = now.as_millis() as i64 + 60_000;
        let names = call(
            &service,
            "LabelNames",
            serde_json::json!({"start": start, "end": end}),
        )
        .await;
        for name in ["k8s_pod_name", "container_id", "service_name"] {
            assert!(
                names["names"].as_array().unwrap().contains(&name.into()),
                "{names}"
            );
        }
        assert!(!names.to_string().contains("service.name"), "{names}");
        assert!(!names.to_string().contains("__delta__"), "{names}");
        let values = call(
            &service,
            "LabelValues",
            serde_json::json!({"start": start, "end": end, "name": "container_id"}),
        )
        .await;
        assert_eq!(values["names"], serde_json::json!([long]));
        let graph = call(
            &service,
            "SelectMergeStacktraces",
            serde_json::json!({"start": start, "end": end, "labelSelector": "{}",
                "profileTypeID": "process_cpu:cpu:nanoseconds:cpu:nanoseconds", "maxNodes": 16384}),
        )
        .await;
        // The root level plus 1000 frames: the 1200-frame sample lost its
        // 200 leaf-most frames, the 290-frame one is whole.
        let levels = graph["flamegraph"]["levels"].as_array().unwrap();
        assert_eq!(levels.len(), 1001, "{}", levels.len());
        let names = graph["flamegraph"]["names"].as_array().unwrap();
        assert!(names.contains(&"frame_1".into()) && names.contains(&"frame_1200".into()));
        // The deepest level ends in frame_201, the cut sample's new leaf.
        let deepest = levels[1000]["values"].as_array().unwrap();
        let name = deepest[3].as_str().unwrap().parse::<usize>().unwrap();
        assert_eq!(names[name], "frame_201");
        assert_eq!(graph["flamegraph"]["total"], "20000000");

        // Refused as Pyroscope refuses them, with 400.
        let status = |result: Result<Response>| result.unwrap_err().into_response().status();
        for (extra, why) in [
            (
                vec![("service.name", "other")],
                "conflicting sanitized duplicate",
            ),
            (vec![("1st", "x")], "name starting with a digit"),
            (vec![("pod-name", "x")], "name with a dash"),
        ] {
            assert_eq!(
                status(push(alloy(&extra, &[3]))),
                StatusCode::BAD_REQUEST,
                "{why}"
            );
        }
        let over: Vec<(String, String)> = (0..25)
            .map(|index| (format!("l{index}"), "1".to_owned()))
            .collect();
        let over: Vec<(&str, &str)> = over.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        assert_eq!(
            status(push(alloy(&over, &[3]))),
            StatusCode::BAD_REQUEST,
            "31 labels"
        );
        assert_eq!(
            status(push(alloy(&[("v", &"x".repeat(2049))], &[3]))),
            StatusCode::BAD_REQUEST
        );
    }
}
