use artemis_agent::telemetry::model::{InvalidMetrics, normalize};
use artemis_config::AgentConfig;
use opentelemetry_proto::tonic::{
    collector::metrics::v1::ExportMetricsServiceRequest,
    common::v1::{AnyValue, KeyValue, any_value},
    metrics::v1::{Histogram, HistogramDataPoint, Metric, ResourceMetrics, ScopeMetrics, metric},
};
use prost::Message;

fn request() -> ExportMetricsServiceRequest {
    ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            scope_metrics: vec![ScopeMetrics {
                metrics: vec![Metric {
                    name: "latency_ms".into(),
                    unit: "ms".into(),
                    data: Some(metric::Data::Histogram(Histogram {
                        aggregation_temporality: 2,
                        data_points: vec![HistogramDataPoint {
                            time_unix_nano: 2000,
                            start_time_unix_nano: 1000,
                            count: 3,
                            sum: Some(32.0),
                            min: Some(3.0),
                            max: Some(20.0),
                            explicit_bounds: vec![0.0, 10.0, 50.0],
                            bucket_counts: vec![0, 2, 1, 0],
                            ..Default::default()
                        }],
                    })),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
}

fn points(request: &mut ExportMetricsServiceRequest) -> &mut Histogram {
    let Some(metric::Data::Histogram(value)) =
        &mut request.resource_metrics[0].scope_metrics[0].metrics[0].data
    else {
        panic!("expected histogram")
    };
    value
}

fn config(rules: &str) -> artemis_config::MetricsConfig {
    AgentConfig::parse(&format!(
        "[metrics]\nexporter_url='http://127.0.0.1:4318/v1/metrics'\n{rules}"
    ))
    .unwrap()
    .metrics
    .unwrap()
}

#[test]
fn histogram_roundtrip_preserves_buckets_statistics_temporality_and_identity() {
    for temporality in [1, 2] {
        let mut input = request();
        points(&mut input).aggregation_temporality = temporality;
        let normalized = normalize(input.clone(), &config("")).unwrap();
        assert_eq!(
            (
                normalized.samples,
                normalized.filtered,
                normalized.series.len()
            ),
            (1, 0, 1)
        );
        assert_eq!(
            ExportMetricsServiceRequest::decode(normalized.bytes.as_slice()).unwrap(),
            input
        );
        let mut second = input.clone();
        let point = &mut points(&mut second).data_points[0];
        point.time_unix_nano += 1;
        point.bucket_counts = vec![0, 1, 2, 0];
        assert_eq!(
            normalize(second, &config("")).unwrap().series,
            normalized.series
        );
        let filtered = normalize(
            input,
            &config("[metrics.filter]\ndrop_names=['latency_ms']"),
        )
        .unwrap();
        assert_eq!(
            (filtered.samples, filtered.filtered, filtered.series.len()),
            (0, 1, 0)
        );
    }
}

#[test]
fn histogram_scaling_and_aligned_sum_aggregation_preserve_distribution() {
    let mut input = request();
    let mut other = points(&mut input).data_points[0].clone();
    other.attributes = vec![KeyValue {
        key: "rack".into(),
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue("b".into())),
        }),
        ..Default::default()
    }];
    points(&mut input).data_points.push(other);
    let config = config(
        "[[metrics.process]]\nname='latency_ms'\nrename_to='latency_seconds'\nunit='s'\nscale=0.001\naggregate='sum'",
    );
    let normalized = normalize(input.clone(), &config).unwrap();
    assert_eq!(
        (
            normalized.samples,
            normalized.aggregated,
            normalized.series.len()
        ),
        (1, 1, 1)
    );
    let mut decoded = ExportMetricsServiceRequest::decode(normalized.bytes.as_slice()).unwrap();
    let point = &points(&mut decoded).data_points[0];
    assert_eq!(point.explicit_bounds, [0.0, 0.01, 0.05]);
    assert_eq!(point.bucket_counts, [0, 4, 2, 0]);
    assert_eq!(
        (point.count, point.sum, point.min, point.max),
        (6, Some(0.064), Some(0.003), Some(0.02))
    );
    assert_eq!(
        decoded.resource_metrics[0].scope_metrics[0].metrics[0].name,
        "latency_seconds"
    );
    for mismatch in [true, false] {
        let mut bad = input.clone();
        let point = &mut points(&mut bad).data_points[1];
        if mismatch {
            point.explicit_bounds[1] = 20.0;
        } else {
            point.start_time_unix_nano += 1;
        }
        assert_eq!(normalize(bad, &config).err(), Some(InvalidMetrics::Invalid));
    }
}

#[test]
fn histogram_validation_precedes_filtering_and_enforces_structure_and_budgets() {
    let filtered = config("[metrics.filter]\ndrop_names=['latency_ms']");
    for case in 0..10 {
        let mut bad = request();
        let point = &mut points(&mut bad).data_points[0];
        match case {
            0 => point.count += 1,
            1 => point.explicit_bounds[1] = f64::NAN,
            2 => point.explicit_bounds[1] = 0.0,
            3 => point.bucket_counts.clear(),
            4 => point.bucket_counts = vec![u64::MAX, 1, 0, 0],
            5 => point.time_unix_nano = 0,
            6 => point.flags = 2,
            7 => point.min = Some(21.0),
            8 => point.start_time_unix_nano = 3000,
            _ => point.exemplars.push(Default::default()),
        }
        assert!(normalize(bad, &filtered).is_err(), "case {case}");
    }
    let mut input = request();
    let extra = points(&mut input).data_points[0].clone();
    points(&mut input).data_points.push(extra);
    let mut limited = config("");
    limited.limits.batch_samples = 1;
    assert_eq!(
        normalize(input, &limited).err(),
        Some(InvalidMetrics::TooLarge)
    );
    let mut input = request();
    let point = &mut points(&mut input).data_points[0];
    point.explicit_bounds = (0..1024).map(f64::from).collect();
    point.bucket_counts = vec![0; 1025];
    point.count = 0;
    point.sum = None;
    assert_eq!(
        normalize(input, &filtered).err(),
        Some(InvalidMetrics::TooLarge)
    );
}

#[test]
fn histogram_aggregation_rejects_duplicates_nonfinite_values_and_count_overflow() {
    let config = config(
        "[[metrics.process]]\nname='latency_ms'\nrename_to='group_latency_ms'\naggregate='sum'",
    );
    for case in 0..3 {
        let mut input = request();
        let first = &mut points(&mut input).data_points[0];
        if case == 1 {
            first.sum = Some(f64::NAN);
        }
        if case == 2 {
            first.count = u64::MAX;
            first.bucket_counts = vec![0, u64::MAX, 0, 0];
        }
        let mut second = first.clone();
        if case == 2 {
            second.attributes.push(KeyValue {
                key: "rack".into(),
                value: Some(AnyValue {
                    value: Some(any_value::Value::IntValue(2)),
                }),
                ..Default::default()
            });
        }
        points(&mut input).data_points.push(second);
        assert_eq!(
            normalize(input, &config).err(),
            Some(InvalidMetrics::Invalid)
        );
    }
}
