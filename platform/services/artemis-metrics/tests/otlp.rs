use artemis_metrics::{
    engine::{Engine, Limits, STALE_NAN_BITS, Timestamp, Value},
    otlp,
};
use opentelemetry_proto::tonic::{
    collector::metrics::v1::ExportMetricsServiceRequest,
    common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value},
    metrics::v1::{
        Gauge, Histogram, HistogramDataPoint, Metric, NumberDataPoint, ResourceMetrics,
        ScopeMetrics, Sum, metric, number_data_point,
    },
    resource::v1::Resource,
};

fn attr(key: &str, value: any_value::Value) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue { value: Some(value) }),
        ..Default::default()
    }
}
fn request() -> ExportMetricsServiceRequest {
    ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: Some(Resource {
                attributes: vec![attr(
                    "service.name",
                    any_value::Value::StringValue("api".into()),
                )],
                ..Default::default()
            }),
            schema_url: "https://example.test/resource".into(),
            scope_metrics: vec![ScopeMetrics {
                scope: Some(InstrumentationScope {
                    name: "test-scope".into(),
                    version: "1.0".into(),
                    ..Default::default()
                }),
                schema_url: "https://example.test/scope".into(),
                metrics: vec![Metric {
                    name: "cpu.load".into(),
                    unit: "1".into(),
                    description: "load".into(),
                    data: Some(metric::Data::Gauge(Gauge {
                        data_points: vec![NumberDataPoint {
                            attributes: vec![attr(
                                "region",
                                any_value::Value::StringValue("ap".into()),
                            )],
                            time_unix_nano: 1_234_567_890,
                            value: Some(number_data_point::Value::AsInt(i64::MAX)),
                            ..Default::default()
                        }],
                    })),
                    ..Default::default()
                }],
            }],
        }],
    }
}

#[test]
fn scalar_context_labels_integer_precision_and_nanoseconds_persist() {
    let data = otlp::convert(request(), "alpha", &limits()).unwrap();
    assert_eq!(
        data.series[0].points[0].value,
        Some(Value::Integer(i64::MAX))
    );
    assert_eq!(
        data.series[0].points[0].timestamp,
        Some(Timestamp {
            millis: 1234,
            sub_millis_ns: 567_890
        })
    );
    for (key, value) in [
        ("__name__", "cpu_load"),
        ("resource_service_name", "api"),
        ("otel_scope_name", "test-scope"),
        ("region", "ap"),
    ] {
        assert!(
            data.series[0]
                .labels
                .iter()
                .any(|label| label.name == key && label.value == value)
        );
    }
    assert_eq!(data.metadata[0].help, "load");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    {
        let mut engine = Engine::open(&path, &["alpha".into()], limits()).unwrap();
        engine.ingest(data.clone()).unwrap();
        engine.checkpoint().unwrap();
    }
    let mut engine = Engine::open(&path, &["alpha".into()], limits()).unwrap();
    assert_eq!(engine.ingest(data).unwrap(), 0);
    assert_eq!(engine.accounting("alpha").unwrap().points, 1);
}

#[test]
fn canonical_identity_distinguishes_original_names_types_schemas_and_scopes() {
    let original = request();
    let baseline = otlp::convert(original.clone(), "alpha", &limits()).unwrap();
    for index in 0..5 {
        let mut changed = original.clone();
        let resource = &mut changed.resource_metrics[0];
        match index {
            0 => resource.resource.as_mut().unwrap().attributes[0].key = "service_name".into(),
            1 => resource.schema_url = "https://other.test".into(),
            2 => resource.scope_metrics[0].scope.as_mut().unwrap().version = "2".into(),
            3 => resource.scope_metrics[0].metrics[0].name = "cpu_load".into(),
            _ => {
                let Some(metric::Data::Gauge(gauge)) =
                    &mut resource.scope_metrics[0].metrics[0].data
                else {
                    unreachable!()
                };
                gauge.data_points[0].attributes[0].value = Some(AnyValue {
                    value: Some(any_value::Value::BytesValue(b"ap".to_vec())),
                });
            }
        }
        let changed = otlp::convert(changed, "alpha", &limits()).unwrap();
        assert_ne!(changed.series[0].labels, baseline.series[0].labels);
    }
    let mut reordered = original;
    let resource = reordered.resource_metrics[0].resource.as_mut().unwrap();
    resource.dropped_attributes_count = 99;
    assert_eq!(
        otlp::convert(reordered, "alpha", &limits()).unwrap().series[0].labels,
        baseline.series[0].labels
    );
}

#[test]
fn unsupported_temporality_kinds_exemplars_and_mapped_collisions_reject() {
    for case in 0..4 {
        let mut data = request();
        let metric = &mut data.resource_metrics[0].scope_metrics[0].metrics[0];
        let Some(metric::Data::Gauge(gauge)) = &mut metric.data else {
            unreachable!()
        };
        match case {
            0 => {
                metric.data = Some(metric::Data::Sum(Sum {
                    data_points: gauge.data_points.clone(),
                    aggregation_temporality: 1,
                    is_monotonic: true,
                }))
            }
            1 => metric.data = Some(metric::Data::Histogram(Default::default())),
            2 => gauge.data_points[0].exemplars.push(Default::default()),
            _ => gauge.data_points[0].attributes.extend([
                attr("a.b", any_value::Value::IntValue(1)),
                attr("a_b", any_value::Value::IntValue(2)),
            ]),
        }
        assert!(otlp::convert(data, "alpha", &limits()).is_err());
    }
}

#[test]
fn cumulative_sum_and_no_recorded_value_are_explicit_and_bounded() {
    let mut data = request();
    let metric = &mut data.resource_metrics[0].scope_metrics[0].metrics[0];
    let Some(metric::Data::Gauge(gauge)) = &mut metric.data else {
        unreachable!()
    };
    gauge.data_points[0].flags = 1;
    metric.data = Some(metric::Data::Sum(Sum {
        data_points: gauge.data_points.clone(),
        aggregation_temporality: 2,
        is_monotonic: true,
    }));
    let batch = otlp::convert(data.clone(), "alpha", &limits()).unwrap();
    assert_eq!(
        batch.series[0].points[0].value,
        Some(Value::FloatBits(STALE_NAN_BITS))
    );
    assert_eq!(batch.metadata[0].r#type, 1);
    let limits = Limits {
        max_batch_bytes: 256,
        ..limits()
    };
    assert!(otlp::convert(data, "alpha", &limits).is_err());
}

#[test]
fn repeated_series_coalesce_without_unbounded_context_expansion() {
    let mut data = request();
    let metric = &mut data.resource_metrics[0].scope_metrics[0].metrics[0];
    let Some(metric::Data::Gauge(gauge)) = &mut metric.data else {
        unreachable!()
    };
    let mut point = gauge.data_points[0].clone();
    point.time_unix_nano += 1;
    gauge.data_points.push(point);
    let batch = otlp::convert(data, "alpha", &limits()).unwrap();
    assert_eq!(batch.series.len(), 1);
    assert_eq!(batch.series[0].points.len(), 2);
    let mut large = request();
    large.resource_metrics[0]
        .resource
        .as_mut()
        .unwrap()
        .attributes = (0..32)
        .map(|i| {
            attr(
                &format!("attribute{i}"),
                any_value::Value::StringValue("x".repeat(256)),
            )
        })
        .collect();
    let metric = &mut large.resource_metrics[0].scope_metrics[0].metrics[0];
    let Some(metric::Data::Gauge(gauge)) = &mut metric.data else {
        unreachable!()
    };
    gauge.data_points = (0..100)
        .map(|index| {
            let mut point = gauge.data_points[0].clone();
            point
                .attributes
                .push(attr("identity", any_value::Value::IntValue(index)));
            point
        })
        .collect();
    assert!(
        otlp::convert(
            large,
            "alpha",
            &Limits {
                max_batch_bytes: 32_768,
                ..limits()
            }
        )
        .is_err()
    );
}

fn histogram_request() -> ExportMetricsServiceRequest {
    let mut request = request();
    let metric = &mut request.resource_metrics[0].scope_metrics[0].metrics[0];
    metric.name = "latency".into();
    metric.data = Some(metric::Data::Histogram(Histogram {
        aggregation_temporality: 2,
        data_points: vec![HistogramDataPoint {
            time_unix_nano: 1_234_567_890,
            start_time_unix_nano: 1_000_000_000,
            count: 3,
            sum: Some(32.0),
            min: Some(3.0),
            max: Some(20.0),
            explicit_bounds: vec![0.0, 10.0, 50.0],
            bucket_counts: vec![0, 2, 1, 0],
            ..Default::default()
        }],
    }));
    request
}

#[test]
fn histogram_projection_preserves_cumulative_buckets_and_survives_checkpoint() {
    let batch = otlp::convert(histogram_request(), "alpha", &limits()).unwrap();
    assert_eq!(batch.series.len(), 8);
    assert_eq!(batch.metadata[0].r#type, 3);
    let mut actual = std::collections::BTreeMap::new();
    let mut identities = std::collections::BTreeSet::new();
    for series in &batch.series {
        let labels: std::collections::BTreeMap<_, _> = series
            .labels
            .iter()
            .map(|label| (label.name.as_str(), label.value.as_str()))
            .collect();
        assert_eq!(labels["otel_kind"], "cumulative_histogram");
        identities.insert(labels["otel_identity_0"]);
        assert_eq!(
            series.points[0].timestamp,
            Some(Timestamp::nanoseconds(1_234_567_890))
        );
        actual.insert(
            (labels["__name__"], labels.get("le").copied().unwrap_or("")),
            series.points[0].value,
        );
    }
    assert_eq!(
        identities.len(),
        1,
        "bucket boundaries must not fragment quantile groups"
    );
    for (boundary, value) in [("0", 0), ("10", 2), ("50", 3), ("+Inf", 3)] {
        assert_eq!(
            actual[&("latency_bucket", boundary)],
            Some(Value::Integer(value))
        );
    }
    assert_eq!(actual[&("latency_count", "")], Some(Value::Integer(3)));
    for (name, value) in [
        ("latency_sum", 32.0),
        ("latency_min", 3.0),
        ("latency_max", 20.0),
    ] {
        assert_eq!(actual[&(name, "")], Some(Value::float(value)));
    }
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("data");
    {
        let mut engine = Engine::open(&path, &["alpha".into()], limits()).unwrap();
        assert_eq!(engine.ingest(batch.clone()).unwrap(), 8);
        engine.checkpoint().unwrap();
    }
    let mut engine = Engine::open(&path, &["alpha".into()], limits()).unwrap();
    assert_eq!(engine.ingest(batch).unwrap(), 0);
    assert_eq!(engine.accounting("alpha").unwrap().points, 8);
}

#[test]
fn histogram_expansion_limits_invalid_inputs_and_absent_fields_are_explicit() {
    for case in 0..6 {
        let mut bad = histogram_request();
        let Some(metric::Data::Histogram(histogram)) =
            &mut bad.resource_metrics[0].scope_metrics[0].metrics[0].data
        else {
            unreachable!()
        };
        let point = &mut histogram.data_points[0];
        match case {
            0 => histogram.aggregation_temporality = 1,
            1 => point.count = 4,
            2 => point.exemplars.push(Default::default()),
            3 => point
                .attributes
                .push(attr("le", any_value::Value::StringValue("shadow".into()))),
            4 => {
                point.bucket_counts.clear();
                point.explicit_bounds.clear();
                point.count = u64::MAX;
            }
            _ => point.explicit_bounds[1] = f64::INFINITY,
        }
        assert!(
            otlp::convert(bad, "alpha", &limits()).is_err(),
            "case {case}"
        );
    }
    for limits in [
        Limits {
            max_batch_points: 7,
            ..limits()
        },
        Limits {
            max_batch_series: 7,
            ..limits()
        },
        Limits {
            max_batch_bytes: 1024,
            ..limits()
        },
    ] {
        assert!(otlp::convert(histogram_request(), "alpha", &limits).is_err());
    }
    let mut request = histogram_request();
    let Some(metric::Data::Histogram(histogram)) =
        &mut request.resource_metrics[0].scope_metrics[0].metrics[0].data
    else {
        unreachable!()
    };
    let point = &mut histogram.data_points[0];
    point.explicit_bounds.clear();
    point.bucket_counts.clear();
    point.sum = None;
    point.min = None;
    point.max = None;
    point.flags = 1;
    let batch = otlp::convert(request, "alpha", &limits()).unwrap();
    assert_eq!(batch.series.len(), 1);
    assert_eq!(
        batch.series[0].points[0].value,
        Some(Value::FloatBits(STALE_NAN_BITS))
    );
}

#[test]
fn alloy_projection_writes_series_as_the_hub_pipeline_does() {
    let config: artemis_metrics::config::Config = artemis_metrics::config::Config::parse(
        r#"
[[credentials]]
tenant = "alpha"
token_sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
access = "read_write"
[otlp]
projection = "alloy"
scope_name_label = true
exported_job_instance = true
drop_target_info_without_job = true
le_format = "prometheus3"
[otlp.static_labels]
job = "unified-agent"
collector_hub = "artemis-hub"
"#,
    )
    .unwrap();
    let mut request = request();
    let scope = &mut request.resource_metrics[0].scope_metrics[0];
    scope.metrics.push(Metric {
        name: "http.server.request.duration".into(),
        unit: "s".into(),
        data: Some(metric::Data::Histogram(Histogram {
            aggregation_temporality: 2,
            data_points: vec![HistogramDataPoint {
                time_unix_nano: 1_234_567_890,
                count: 3,
                sum: Some(1.5),
                bucket_counts: vec![1, 2, 0],
                explicit_bounds: vec![0.5, 1.0],
                ..Default::default()
            }],
        })),
        ..Default::default()
    });
    // Delta sums are dropped, as Alloy drops them.
    scope.metrics.push(Metric {
        name: "delta.hits".into(),
        data: Some(metric::Data::Sum(Sum {
            aggregation_temporality: 1,
            is_monotonic: true,
            data_points: vec![NumberDataPoint {
                time_unix_nano: 1_234_567_890,
                value: Some(number_data_point::Value::AsInt(1)),
                ..Default::default()
            }],
        })),
        ..Default::default()
    });
    let batch = otlp::convert_with(request, "alpha", &limits(), &config.otlp).unwrap();
    let series: Vec<Vec<(String, String)>> = batch
        .series
        .iter()
        .map(|s| {
            s.labels
                .iter()
                .map(|l| (l.name.clone(), l.value.clone()))
                .collect()
        })
        .collect();
    let find = |name: &str, extra: &[(&str, &str)]| {
        series.iter().find(|labels| {
            labels.iter().any(|(k, v)| k == "__name__" && v == name)
                && extra
                    .iter()
                    .all(|(k, v)| labels.iter().any(|(a, b)| a == k && b == v))
        })
    };
    let gauge = find("cpu_load_ratio", &[]).expect("gauge named with its unit");
    let want: Vec<(String, String)> = [
        ("__name__", "cpu_load_ratio"),
        ("collector_hub", "artemis-hub"),
        ("exported_job", "api"),
        ("job", "unified-agent"),
        ("otel_scope_name", "test-scope"),
        ("region", "ap"),
        ("service_name", "api"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    assert_eq!(gauge, &want);
    for le in ["0.5", "1.0", "+Inf"] {
        assert!(
            find("http_server_request_duration_seconds_bucket", &[("le", le)]).is_some(),
            "le={le}"
        );
    }
    assert!(find("http_server_request_duration_seconds_count", &[]).is_some());
    assert!(find("http_server_request_duration_seconds_sum", &[]).is_some());
    assert!(find("target_info", &[("exported_job", "api")]).is_some());
    assert!(
        !series
            .iter()
            .flatten()
            .any(|(k, v)| k == "__name__" && v.contains("delta"))
    );
    assert!(
        !series
            .iter()
            .flatten()
            .any(|(k, _)| k.starts_with("otel_identity") || k == "otel_scope_version")
    );
}

#[test]
fn alloy_settings_need_the_alloy_projection() {
    use artemis_metrics::config::{Config, Error};
    let credential = "[[credentials]]\ntenant = \"alpha\"\ntoken_sha256 = \"0000000000000000000000000000000000000000000000000000000000000000\"\naccess = \"read_write\"\n";
    assert!(Config::parse(credential).is_ok());
    assert!(matches!(
        Config::parse(&format!("{credential}[otlp]\nscope_name_label = true\n")),
        Err(Error::Otlp(_))
    ));
    assert!(matches!(
        Config::parse(&format!(
            "{credential}[otlp]\nprojection = \"alloy\"\n[otlp.static_labels]\n__name__ = \"x\"\n"
        )),
        Err(Error::Otlp(_))
    ));
}

/// `ARTEMIS_METRICS_TEST_STORAGE=tsdb` runs this suite against the TSDB.
fn limits() -> artemis_metrics::engine::Limits {
    let mut limits = artemis_metrics::engine::Limits::default();
    if std::env::var("ARTEMIS_METRICS_TEST_STORAGE").as_deref() == Ok("tsdb") {
        limits.storage = artemis_metrics::engine::StorageKind::Tsdb;
    }
    limits
}
