use artemis_agent::telemetry::{
    exporter::{decompress, retry_delay, retryable},
    model::{InvalidMetrics, normalize},
    prometheus,
};
use artemis_config::AgentConfig;
use artemis_protocol::remote_write;
use opentelemetry_proto::tonic::{
    collector::metrics::v1::ExportMetricsServiceRequest,
    common::v1::{AnyValue, KeyValue, any_value},
    metrics::v1::{Histogram, metric, number_data_point},
};
use proptest::prelude::*;
use prost::Message;
use std::{io::Write, time::Duration};

fn config() -> artemis_config::MetricsConfig {
    AgentConfig::parse("[metrics]\nexporter_url='http://127.0.0.1:4318/v1/metrics'")
        .unwrap()
        .metrics
        .unwrap()
}

fn request() -> ExportMetricsServiceRequest {
    prometheus::parse("# TYPE sensor_temperature gauge\nsensor_temperature{rack=\"a\",zone=\"west\"} 21.5 1700000000000\n", 1, "sensors", "localhost:9100", 10).unwrap()
}

fn rules_config(rules: &str) -> artemis_config::MetricsConfig {
    AgentConfig::parse(&format!(
        "[metrics]\nexporter_url='http://127.0.0.1:4318/v1/metrics'\n{rules}"
    ))
    .unwrap()
    .metrics
    .unwrap()
}

#[test]
fn scrape_processing_filters_scales_and_aggregates_by_timestamp_and_labels() {
    let mut config = rules_config(
        r#"
[metrics.filter.required_labels]
zone = "west"
[[metrics.process]]
name = "latency_ms"
rename_to = "latency_seconds_mean"
unit = "s"
scale = 0.001
aggregate = "mean"
group_by = ["job", "instance", "zone"]
"#,
    );
    let input = prometheus::parse(
        "# TYPE latency_ms gauge\nlatency_ms{rack=\"a\",zone=\"west\"} 20 1000\nlatency_ms{rack=\"b\",zone=\"west\"} 30 1000\nlatency_ms{rack=\"c\",zone=\"west\"} 40 1001\nlatency_ms{rack=\"d\",zone=\"east\"} 99 1000\n",
        1, "fixture", "localhost:9100", 10,
    ).unwrap();
    let normalized = normalize(input.clone(), &config).unwrap();
    assert_eq!(
        (
            normalized.samples,
            normalized.filtered,
            normalized.aggregated
        ),
        (2, 1, 1)
    );
    assert_eq!(normalized.series.len(), 1);
    let decoded = ExportMetricsServiceRequest::decode(normalized.bytes.as_slice()).unwrap();
    let metrics = &decoded.resource_metrics[0].scope_metrics[0].metrics;
    assert_eq!(metrics.len(), 1);
    assert_eq!(
        (metrics[0].name.as_str(), metrics[0].unit.as_str()),
        ("latency_seconds_mean", "s")
    );
    let Some(metric::Data::Gauge(gauge)) = &metrics[0].data else {
        panic!("expected gauge")
    };
    for (point, (time, expected)) in gauge
        .data_points
        .iter()
        .zip([(1_000_000_000, 0.025), (1_001_000_000, 0.04)])
    {
        assert_eq!(point.time_unix_nano, time);
        let Some(number_data_point::Value::AsDouble(value)) = point.value else {
            panic!("expected scaled float")
        };
        assert!((value - expected).abs() < 1e-12);
        assert_eq!(
            point
                .attributes
                .iter()
                .map(|label| label.key.as_str())
                .collect::<Vec<_>>(),
            ["instance", "job", "zone"]
        );
    }
    config.exporter_protocol = artemis_config::MetricsProtocol::PrometheusRemoteWrite;
    let normalized = normalize(input, &config).unwrap();
    let encoded = remote_write::compress(&normalized.bytes).unwrap();
    let decoded = remote_write::decode(&encoded, config.limits.batch_bytes).unwrap();
    assert_eq!(decoded.timeseries.len(), 1);
    assert_eq!(
        decoded.timeseries[0].labels[0].value,
        "latency_seconds_mean"
    );
    assert_eq!(
        decoded.timeseries[0]
            .samples
            .iter()
            .map(|sample| sample.timestamp)
            .collect::<Vec<_>>(),
        [1000, 1001]
    );
}

#[test]
fn sum_aggregation_preserves_integers_and_rejects_unaligned_intervals() {
    let config = rules_config(
        "[[metrics.process]]\nname='jobs_total'\nrename_to='jobs_group_total'\naggregate='sum'",
    );
    let mut request = prometheus::parse(
        "# TYPE jobs_total counter\njobs_total{shard=\"a\"} 1\njobs_total{shard=\"b\"} 2\n",
        100,
        "fixture",
        "localhost:9100",
        10,
    )
    .unwrap();
    for (metric, value) in request.resource_metrics[0].scope_metrics[0]
        .metrics
        .iter_mut()
        .zip([9_007_199_254_740_992, 1])
    {
        let Some(metric::Data::Sum(sum)) = &mut metric.data else {
            panic!("expected sum")
        };
        sum.data_points[0].value = Some(number_data_point::Value::AsInt(value));
    }
    let normalized = normalize(request.clone(), &config).unwrap();
    let decoded = ExportMetricsServiceRequest::decode(normalized.bytes.as_slice()).unwrap();
    let Some(metric::Data::Sum(sum)) =
        &decoded.resource_metrics[0].scope_metrics[0].metrics[0].data
    else {
        panic!("expected sum")
    };
    assert!(sum.is_monotonic);
    assert_eq!(sum.aggregation_temporality, 2);
    assert_eq!(
        sum.data_points[0].value,
        Some(number_data_point::Value::AsInt(9_007_199_254_740_993))
    );
    let Some(metric::Data::Sum(sum)) =
        &mut request.resource_metrics[0].scope_metrics[0].metrics[1].data
    else {
        panic!("expected sum")
    };
    sum.data_points[0].start_time_unix_nano = 1;
    assert!(matches!(
        normalize(request, &config),
        Err(InvalidMetrics::Invalid)
    ));
}

#[test]
fn processing_rejects_alias_collisions_and_nonfinite_scaled_values() {
    let config = rules_config(
        "[[metrics.process]]\nname='temperature'\nrename_to='temperature_scaled'\nscale=2.0",
    );
    for input in [
        "temperature_scaled 1\n",
        "temperature 1.0e308\n",
        "temperature NaN\n",
    ] {
        let request = prometheus::parse(input, 1, "fixture", "localhost:9100", 10).unwrap();
        assert!(matches!(
            normalize(request, &config),
            Err(InvalidMetrics::Invalid)
        ));
    }
    for rule in [
        "name='raw'\naggregate='sum'",
        "name='raw'\nscale=-1.0",
        "name='raw'\nrename_to='raw'",
        "name='raw'\nrename_to='grouped'\naggregate='sum'\ngroup_by=['zone','zone']",
    ] {
        let input = format!(
            "[metrics]\nexporter_url='http://127.0.0.1:4318/v1/metrics'\n[[metrics.process]]\n{rule}"
        );
        assert!(AgentConfig::parse(&input).is_err(), "{rule}");
    }
}

#[test]
fn text_counter_gauge_and_escaped_labels_preserve_semantics() {
    let request = prometheus::parse("# TYPE jobs_total counter\njobs_total{path=\"C:\\\\data\\n\\\"file\\\"\"} 12\nsensor 3.5 1700000000000\n", 42, "worker", "localhost:9100", 10).unwrap();
    let metrics = &request.resource_metrics[0].scope_metrics[0].metrics;
    match metrics[0].data.as_ref().unwrap() {
        metric::Data::Sum(sum) => {
            assert!(sum.is_monotonic);
            assert_eq!(sum.aggregation_temporality, 2);
            assert_eq!(sum.data_points[0].start_time_unix_nano, 0);
            assert_eq!(sum.data_points[0].time_unix_nano, 42);
            let path = sum.data_points[0]
                .attributes
                .iter()
                .find(|kv| kv.key == "path")
                .unwrap();
            assert_eq!(
                path.value.as_ref().unwrap().value,
                Some(any_value::Value::StringValue("C:\\data\n\"file\"".into()))
            );
        }
        _ => panic!("counter was not a sum"),
    }
    match metrics[1].data.as_ref().unwrap() {
        metric::Data::Gauge(gauge) => assert_eq!(
            gauge.data_points[0].time_unix_nano,
            1_700_000_000_000_000_000
        ),
        _ => panic!("untyped was not a gauge"),
    }
}

#[test]
fn classic_distributions_preserve_components_in_both_export_protocols() {
    let text = "# TYPE temperature histogram\ntemperature_bucket{le=\"-1\"} 1 1000\ntemperature_bucket{le=\"+Inf\"} 2 1000\ntemperature_count 2 1000\ntemperature_sum -1.5 1000\n# TYPE duration summary\nduration{quantile=\"0.5\"} -2 1000\nduration{quantile=\"1\"} 3 1000\nduration_count 2 1000\nduration_sum -1 1000\n";
    let input = prometheus::parse(text, 1, "fixture", "localhost:9100", 8).unwrap();
    let mut config = config();
    let normalized = normalize(input.clone(), &config).unwrap();
    assert_eq!(normalized.samples, 8);
    assert_eq!(normalized.series.len(), 8);
    let decoded = ExportMetricsServiceRequest::decode(normalized.bytes.as_slice()).unwrap();
    let mut actual = std::collections::BTreeMap::new();
    for metric in &decoded.resource_metrics[0].scope_metrics[0].metrics {
        let points = match metric.data.as_ref().unwrap() {
            metric::Data::Sum(sum) => {
                assert!(metric.name.ends_with("_bucket") || metric.name.ends_with("_count"));
                assert!(sum.is_monotonic);
                assert_eq!(sum.aggregation_temporality, 2);
                &sum.data_points
            }
            metric::Data::Gauge(gauge) => {
                assert!(metric.name.ends_with("_sum") || metric.name == "duration");
                &gauge.data_points
            }
            _ => panic!("expected scalar distribution component"),
        };
        for point in points {
            assert_eq!(point.time_unix_nano, 1_000_000_000);
            let mut labels =
                std::collections::BTreeMap::from([("__name__".to_owned(), metric.name.clone())]);
            for label in &point.attributes {
                let Some(any_value::Value::StringValue(value)) =
                    &label.value.as_ref().unwrap().value
                else {
                    panic!("expected string label")
                };
                labels.insert(label.key.clone(), value.clone());
            }
            let Some(number_data_point::Value::AsDouble(value)) = point.value else {
                panic!("expected float sample")
            };
            assert!(actual.insert(labels, value).is_none());
        }
    }
    assert_eq!(actual.values().filter(|value| **value < 0.0).count(), 3);
    config.exporter_protocol = artemis_config::MetricsProtocol::PrometheusRemoteWrite;
    let normalized = normalize(input, &config).unwrap();
    let encoded = remote_write::compress(&normalized.bytes).unwrap();
    let decoded = remote_write::decode(&encoded, config.limits.batch_bytes).unwrap();
    assert_eq!(decoded.timeseries.len(), 8);
    for series in decoded.timeseries {
        let labels = series
            .labels
            .into_iter()
            .map(|label| (label.name, label.value))
            .collect();
        let expected = actual.remove(&labels).unwrap();
        assert_eq!(series.samples.len(), 1);
        assert_eq!(series.samples[0].timestamp, 1000);
        assert_eq!(series.samples[0].value, Some(expected));
    }
    assert!(actual.is_empty());
}

#[test]
fn classic_distributions_validate_boundaries_counts_and_metadata_order() {
    for text in [
        "# TYPE h histogram\nh_bucket{le=\"NaN\"} 1\n",
        "# TYPE h histogram\nh_bucket{le=\"no\"} 1\n",
        "# TYPE h histogram\nh_bucket{le=\"+Inf\"} -1\n",
        "# TYPE h histogram\nh_count -1\n",
        "# TYPE h histogram\nh 1\n",
        "# TYPE s summary\ns{quantile=\"NaN\"} 1\n",
        "# TYPE s summary\ns{quantile=\"+Inf\"} 1\n",
        "# TYPE s summary\ns{quantile=\"-0.1\"} 1\n",
        "# TYPE s summary\ns{quantile=\"1.1\"} 1\n",
        "# TYPE s summary\ns_count -1\n",
        "h_bucket{le=\"+Inf\"} 1\n# TYPE h histogram\n",
        "h_sum 1\n# TYPE h histogram\n",
        "s_count 1\n# TYPE s summary\n",
    ] {
        assert_eq!(
            prometheus::parse(text, 1, "fixture", "host:80", 10).unwrap_err(),
            InvalidMetrics::Invalid,
            "{text}"
        );
    }
}

#[test]
fn distribution_components_obey_sample_limits_and_relabel_identity() {
    let config = rules_config(
        "[[metrics.scrape]]\nurl='http://localhost:9100/metrics'\njob='fixture'\n[[metrics.scrape.metric_relabel_configs]]\naction='labeldrop'\nregex='le'",
    );
    let text =
        "# TYPE h histogram\nh_bucket{le=\"0\"} 1\nh_bucket{le=\"+Inf\"} 2\nh_count 2\nh_sum -1\n";
    assert_eq!(
        prometheus::parse(text, 1, "fixture", "host:80", 3).unwrap_err(),
        InvalidMetrics::TooLarge
    );
    assert_eq!(
        prometheus::parse_with_relabel(
            text,
            1,
            "fixture",
            "host:80",
            4,
            &config.scrape[0].metric_relabel_configs
        )
        .unwrap_err(),
        InvalidMetrics::Invalid
    );
    let mut config = config;
    config.filter.drop_names = vec!["h_bucket".to_owned()];
    let normalized = normalize(
        prometheus::parse(text, 1, "fixture", "host:80", 4).unwrap(),
        &config,
    )
    .unwrap();
    assert_eq!((normalized.samples, normalized.filtered), (2, 2));
}

#[test]
fn text_rejects_unsupported_ambiguous_and_malformed_payloads() {
    for text in [
        "# TYPE latency histogram\nlatency_bucket 1\n",
        "# TYPE latency summary\nlatency 1\n",
        "x 1",
        "x{a=\"1\",a=\"2\"} 1\n",
        "x{a=\"\\t\"} 1\n",
        "x 1\nx 2\n",
        "x 1\n# TYPE x counter\n",
        "x 1 -1\n",
        "x 1 18446744073709551615\n",
        "x 1 2 extra\n",
        "x{job=\"spoof\"} 1\n",
        "# TYPE x counter\nx -1\n",
        "x{a=\"unterminated} 1\n",
        "x{}1\n",
        "x{__name__=\"spoof\"} 1\n",
        "{\"dotted.name\"} 1\n",
    ] {
        assert!(
            prometheus::parse(text, 1, "test", "host:80", 10).is_err(),
            "accepted {text}"
        );
    }
    assert!(prometheus::parse("x 1\ny 2\n", 1, "test", "host:80", 1).is_err());
}

#[test]
fn scrape_relabels_before_filtering_and_checks_post_relabel_identity() {
    let config = AgentConfig::parse(
        r#"
[metrics]
exporter_url = "http://127.0.0.1:4318/v1/metrics"
[[metrics.scrape]]
url = "http://127.0.0.1:9100/metrics"
job = "test"
[[metrics.scrape.metric_relabel_configs]]
action = "keep"
source_labels = ["job"]
regex = "test"
[[metrics.scrape.metric_relabel_configs]]
action = "drop"
source_labels = ["__name__"]
regex = "internal"
[[metrics.scrape.metric_relabel_configs]]
source_labels = ["__name__", "zone"]
separator = ":"
regex = "(jobs_total):([a-z]+)"
target_label = "__name__"
replacement = "${1}_${2}"
[[metrics.scrape.metric_relabel_configs]]
action = "labeldrop"
regex = "pod|zone"
[[metrics.scrape.metric_relabel_configs]]
action = "labelkeep"
regex = "__name__|job|instance"
"#,
    )
    .unwrap()
    .metrics
    .unwrap();
    let rules = &config.scrape[0].metric_relabel_configs;
    let text = "# TYPE jobs_total counter\njobs_total{zone=\"west\",pod=\"a\"} 3\ninternal 5\ninternal_secondary 8\n";
    let parse = |input, max_samples| {
        prometheus::parse_with_relabel(input, 1, "test", "localhost:9100", max_samples, rules)
    };
    let parsed = parse(text, 3).unwrap();
    let metrics = &parsed.resource_metrics[0].scope_metrics[0].metrics;
    assert_eq!(metrics.len(), 2);
    assert_eq!(metrics[0].name, "jobs_total_west");
    assert_eq!(metrics[1].name, "internal_secondary");
    let Some(metric::Data::Sum(sum)) = &metrics[0].data else {
        panic!("renamed counter lost its type");
    };
    let labels: Vec<_> = sum.data_points[0]
        .attributes
        .iter()
        .map(|label| label.key.as_str())
        .collect();
    assert_eq!(labels, ["instance", "job"]);
    assert_eq!(parse(text, 2).unwrap_err(), InvalidMetrics::TooLarge);
    assert_eq!(
        parse("x{pod=\"a\"} 3\nx{pod=\"b\"} 4\n", 2).unwrap_err(),
        InvalidMetrics::Invalid
    );
}

#[test]
fn remote_write_merges_raw_batches_and_rejects_empty_label_collisions() {
    let config = AgentConfig::parse(
        r#"
[metrics]
exporter_url = "http://127.0.0.1:9090/api/v1/write"
exporter_protocol = "prometheus_remote_write"
[[metrics.scrape]]
url = "http://127.0.0.1:9100/metrics"
job = "node"
"#,
    )
    .unwrap()
    .metrics
    .unwrap();
    let normalize_text = |text| {
        normalize(
            prometheus::parse(
                text,
                1_700_000_000_000_000_000,
                "node",
                "localhost:9100",
                10,
            )
            .unwrap(),
            &config,
        )
    };
    let mut merged = normalize_text("temp{z=\"last\",a=\"first\",empty=\"\"} -0 1700000000000\n")
        .unwrap()
        .bytes;
    merged.extend_from_slice(
        &normalize_text("temp{z=\"last\",a=\"first\"} 1 1700000000001\n")
            .unwrap()
            .bytes,
    );
    let body = remote_write::compress(&merged).unwrap();
    let request = remote_write::decode(&body, config.limits.batch_bytes).unwrap();
    assert_eq!(request.timeseries.len(), 2);
    let first = &request.timeseries[0];
    assert_eq!(
        first
            .labels
            .iter()
            .map(|label| label.name.as_str())
            .collect::<Vec<_>>(),
        ["__name__", "a", "instance", "job", "z"]
    );
    assert_eq!(
        first.samples[0].value.unwrap().to_bits(),
        (-0.0_f64).to_bits()
    );
    assert_eq!(first.samples[0].timestamp, 1_700_000_000_000);
    let second = &request.timeseries[1];
    assert_eq!(first.labels, second.labels);
    assert_eq!(second.samples[0].timestamp, 1_700_000_000_001);
    assert!(matches!(
        normalize_text("temp{empty=\"\"} 0\ntemp 1\n"),
        Err(InvalidMetrics::Invalid)
    ));
}

#[test]
fn types_and_numeric_values_are_not_silently_changed() {
    let mut input = request();
    let metric = &mut input.resource_metrics[0].scope_metrics[0].metrics[0];
    let metric::Data::Gauge(gauge) = metric.data.as_mut().unwrap() else {
        unreachable!()
    };
    gauge.data_points[0].value = Some(number_data_point::Value::AsInt(i64::MAX));
    let encoded = normalize(input, &config()).unwrap();
    let decoded = ExportMetricsServiceRequest::decode(encoded.bytes.as_slice()).unwrap();
    let metric::Data::Gauge(gauge) = decoded.resource_metrics[0].scope_metrics[0].metrics[0]
        .data
        .as_ref()
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(
        gauge.data_points[0].value,
        Some(number_data_point::Value::AsInt(i64::MAX))
    );
}

#[test]
fn unsupported_metrics_reject_the_whole_request_even_when_filtered() {
    let mut input = request();
    input.resource_metrics[0].scope_metrics[0].metrics[0].data =
        Some(metric::Data::Histogram(Histogram::default()));
    let mut config = config();
    config.filter.drop_names.push("sensor_temperature".into());
    assert!(matches!(
        normalize(input, &config),
        Err(InvalidMetrics::Unsupported)
    ));
}

#[test]
fn filters_match_exact_names_and_string_point_labels() {
    let mut config = config();
    config
        .filter
        .required_labels
        .insert("rack".into(), "a".into());
    assert_eq!(normalize(request(), &config).unwrap().samples, 1);
    config
        .filter
        .required_labels
        .insert("rack".into(), "b".into());
    let normalized = normalize(request(), &config).unwrap();
    assert_eq!(normalized.samples, 0);
    assert_eq!(normalized.filtered, 1);
    assert!(normalized.bytes.is_empty());
    config.filter.required_labels.clear();
    config.filter.drop_names.push("sensor_temperature".into());
    assert_eq!(normalize(request(), &config).unwrap().samples, 0);
}

#[test]
fn gzip_has_compressed_and_decompressed_limits() {
    let mut writer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    writer.write_all(&vec![b'a'; 1025]).unwrap();
    let body = writer.finish().unwrap();
    assert!(body.len() < 1024);
    assert!(decompress(&body, Some("gzip"), 1024).is_err());
    assert_eq!(
        decompress(&body, Some("gzip"), 1025).unwrap(),
        vec![b'a'; 1025]
    );
    assert!(decompress(b"invalid", Some("gzip"), 1024).is_err());
    assert!(decompress(b"x", Some("br"), 1024).is_err());
}

#[test]
fn retry_codes_and_retry_after_obey_budgets() {
    for code in [429, 502, 503, 504] {
        assert!(retryable(reqwest::StatusCode::from_u16(code).unwrap()));
    }
    for code in [400, 401, 404, 413, 500, 501] {
        assert!(!retryable(reqwest::StatusCode::from_u16(code).unwrap()));
    }
    assert_eq!(
        retry_delay(Some("1"), 10, 2000, 0),
        Some(Duration::from_secs(1))
    );
    assert!(retry_delay(Some("3"), 10, 2000, 0).is_none());
    assert_eq!(
        retry_delay(Some("Thu, 01 Jan 1970 00:00:00 GMT"), 10, 2000, 0),
        Some(Duration::ZERO)
    );
    let jitter = retry_delay(None, 100, 2000, 2).unwrap();
    assert!((Duration::from_millis(400)..=Duration::from_millis(600)).contains(&jitter));
}

proptest! {
    #[test]
    fn integer_serialization_and_label_order_preserve_series_identity(value in any::<i64>(), rack in "[a-zA-Z0-9]{1,32}") {
        let mut input = request();
        let metric::Data::Gauge(gauge) = input.resource_metrics[0].scope_metrics[0].metrics[0].data.as_mut().unwrap() else { unreachable!() };
        gauge.data_points[0].value = Some(number_data_point::Value::AsInt(value));
        gauge.data_points[0].attributes.push(KeyValue { key: "property".into(), value: Some(AnyValue { value: Some(any_value::Value::StringValue(rack)) }), ..Default::default() });
        let original = normalize(input.clone(), &config()).unwrap();
        let metric::Data::Gauge(gauge) = input.resource_metrics[0].scope_metrics[0].metrics[0].data.as_mut().unwrap() else { unreachable!() };
        gauge.data_points[0].attributes.reverse();
        let reversed = normalize(input, &config()).unwrap();
        prop_assert_eq!(&original.series, &reversed.series);
        prop_assert_eq!(&original.bytes, &reversed.bytes);
        let decoded = ExportMetricsServiceRequest::decode(original.bytes.as_slice()).unwrap();
        prop_assert_eq!(normalize(decoded, &config()).unwrap().bytes, original.bytes);
    }

    #[test]
    fn arbitrary_text_never_panics(source in ".{0,2048}") {
        let _ = prometheus::parse(&source, 1, "property-test", "localhost:80", 16);
    }
}
