use artemis_metrics::{
    engine::{Batch, Engine, Point, STALE_NAN_BITS, Series, Timestamp, Value},
    query,
};
use artemis_protocol::remote_write::Label;

fn engine(path: &std::path::Path) -> Engine {
    let mut engine =
        Engine::open(path, ["alpha".into(), "beta".into()].as_slice(), limits()).unwrap();
    for (job, values) in [
        (
            "api",
            vec![
                (0, 1.0),
                (60_000, 3.0),
                (120_000, f64::from_bits(STALE_NAN_BITS)),
                (180_000, 7.0),
            ],
        ),
        ("worker", vec![(0, 2.0), (60_000, 4.0)]),
    ] {
        engine
            .ingest(Batch {
                tenant: "alpha".into(),
                metadata: vec![],
                series: vec![Series {
                    labels: vec![
                        Label {
                            name: "__name__".into(),
                            value: "requests_total".into(),
                        },
                        Label {
                            name: "job".into(),
                            value: job.into(),
                        },
                    ],
                    points: values
                        .into_iter()
                        .map(|(millis, value)| {
                            Point::new(Timestamp::milliseconds(millis), Value::float(value))
                        })
                        .collect(),
                }],
            })
            .unwrap();
    }
    engine
}

#[test]
fn scalar_arithmetic_uses_real_precedence_and_nonfinite_values() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("data"));
    for (expression, expected) in [
        ("1+1", "2"),
        ("2+3*4", "14"),
        ("(2+3)^2", "25"),
        ("-2+5", "3"),
        ("1/0", "+Inf"),
        ("0/0", "NaN"),
        ("scalar(vector(4))", "4"),
    ] {
        let data =
            query::instant(&engine, "alpha", expression, Timestamp::milliseconds(0)).unwrap();
        assert_eq!(data["resultType"], "scalar");
        assert_eq!(data["result"][1], expected, "{expression}");
    }
}

#[test]
fn instant_selection_matches_single_step_range_through_staleness_and_lookback() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("data"));
    for time in [
        0, 60_000, 120_000, 179_999, 180_000, 359_999, 360_000, 480_000,
    ] {
        for expression in [
            "requests_total",
            "sum(requests_total)",
            "requests_total{job=\"api\"}",
        ] {
            let at = Timestamp::milliseconds(time);
            let instant = query::instant(&engine, "alpha", expression, at).unwrap();
            let range = query::range(
                &engine,
                "alpha",
                expression,
                Timestamp::milliseconds(time - 1),
                at,
                1_000_000,
            )
            .unwrap();
            let mut expected: Vec<_> = range["result"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| {
                    row["values"].as_array().unwrap().last().unwrap()[0]
                        == serde_json::json!(time as f64 / 1000.0)
                })
                .cloned()
                .collect();
            for row in &mut expected {
                row["value"] = row["values"].as_array().unwrap().last().unwrap().clone();
                row.as_object_mut().unwrap().remove("values");
            }
            assert_eq!(
                instant["result"],
                serde_json::json!(expected),
                "{expression} at {time}"
            );
        }
    }
}

#[test]
fn every_range_step_answers_as_an_instant_query_does() {
    // Range queries reuse work across steps (an aggregation's groups, a
    // subquery's inner answers); each step must still equal the instant
    // query at its time.
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("data"));
    let step_ms = 30_000;
    let (start, end) = (-60_000i64, 540_000i64);
    for expression in [
        "sum by (job) (requests_total)",
        "max(requests_total)",
        "count without (job) (requests_total)",
        "sum by (job) (rate(requests_total[2m]))",
        "avg(increase(requests_total[3m]))",
        "max_over_time(requests_total[2m:30s])",
        "avg_over_time(sum by (job) (rate(requests_total[2m]))[3m:1m])",
        "max_over_time(max_over_time(requests_total[1m:30s])[2m:30s])",
        "sum by (job) (increase((max by (job) (requests_total))[3m:1m]))",
        "last_over_time(requests_total[2m])",
        "count(last_over_time(requests_total[10m]))",
        "max_over_time(last_over_time(requests_total[90s])[3m:30s])",
    ] {
        let range = query::range(
            &engine,
            "alpha",
            expression,
            Timestamp::milliseconds(start),
            Timestamp::milliseconds(end),
            i128::from(step_ms) * 1_000_000,
        )
        .unwrap();
        let mut from_range: Vec<(f64, String, String)> = Vec::new();
        for row in range["result"].as_array().unwrap() {
            for value in row["values"].as_array().unwrap() {
                from_range.push((
                    value[0].as_f64().unwrap(),
                    row["metric"].to_string(),
                    value[1].as_str().unwrap().to_owned(),
                ));
            }
        }
        let mut from_instants = Vec::new();
        for time in (start..=end).step_by(step_ms as usize) {
            let instant =
                query::instant(&engine, "alpha", expression, Timestamp::milliseconds(time))
                    .unwrap();
            for row in instant["result"].as_array().unwrap() {
                from_instants.push((
                    row["value"][0].as_f64().unwrap(),
                    row["metric"].to_string(),
                    row["value"][1].as_str().unwrap().to_owned(),
                ));
            }
        }
        from_range.sort_by(|a, b| a.partial_cmp(b).unwrap());
        from_instants.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert!(!from_range.is_empty(), "{expression}");
        assert_eq!(from_range, from_instants, "{expression}");
    }
}

#[test]
fn subqueries_answer_from_their_inner_expression_at_each_instant() {
    // A subquery keeps its inner answers between steps; the oracle here
    // never does: it asks the inner expression at each instant itself.
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("data"));
    let step_ms = 30_000i64;
    let (start, end) = (-60_000i64, 540_000i64);
    for (function, inner, range_ms, sub_ms) in [
        ("max_over_time", "requests_total", 120_000i64, 30_000i64),
        (
            "avg_over_time",
            "sum by (job) (rate(requests_total[2m]))",
            180_000,
            60_000,
        ),
        ("sum_over_time", "requests_total", 90_000, 30_000),
    ] {
        let expression = format!(
            "{function}(({inner})[{}s:{}s])",
            range_ms / 1000,
            sub_ms / 1000
        );
        let mut inner_at = std::collections::BTreeMap::new();
        let mut oracle: Vec<(f64, String, String)> = Vec::new();
        for time in (start..=end).step_by(step_ms as usize) {
            let first = (time - range_ms).div_euclid(sub_ms) * sub_ms + sub_ms;
            let mut by_series: std::collections::BTreeMap<String, Vec<f64>> = Default::default();
            for at in (first..=time).step_by(sub_ms as usize) {
                let answer = inner_at.entry(at).or_insert_with(|| {
                    query::instant(&engine, "alpha", inner, Timestamp::milliseconds(at)).unwrap()
                });
                for row in answer["result"].as_array().unwrap() {
                    let mut metric = row["metric"].clone();
                    metric.as_object_mut().unwrap().remove("__name__");
                    by_series
                        .entry(metric.to_string())
                        .or_default()
                        .push(row["value"][1].as_str().unwrap().parse().unwrap());
                }
            }
            for (metric, values) in by_series {
                let value = match function {
                    "max_over_time" => values.iter().copied().fold(f64::NAN, f64::max),
                    "sum_over_time" => values.iter().sum(),
                    _ => values.iter().sum::<f64>() / values.len() as f64,
                };
                oracle.push((time as f64 / 1000.0, metric, value.to_string()));
            }
        }
        let range = query::range(
            &engine,
            "alpha",
            &expression,
            Timestamp::milliseconds(start),
            Timestamp::milliseconds(end),
            i128::from(step_ms) * 1_000_000,
        )
        .unwrap();
        let mut answered = Vec::new();
        for row in range["result"].as_array().unwrap() {
            for value in row["values"].as_array().unwrap() {
                answered.push((
                    value[0].as_f64().unwrap(),
                    row["metric"].to_string(),
                    value[1]
                        .as_str()
                        .unwrap()
                        .parse::<f64>()
                        .unwrap()
                        .to_string(),
                ));
            }
        }
        oracle.sort_by(|a, b| a.partial_cmp(b).unwrap());
        answered.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert!(!answered.is_empty(), "{expression}");
        assert_eq!(answered, oracle, "{expression}");
    }
}

#[test]
fn indexed_selectors_regex_absence_tenants_and_stale_lookback() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("data"));
    let instant = |expression: &str, time| {
        query::instant(&engine, "alpha", expression, Timestamp::milliseconds(time)).unwrap()
    };
    assert_eq!(
        instant("requests_total{job=~\"api|worker\"}", 60_000)["result"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        instant("requests_total{job=~\"pi\"}", 60_000)["result"],
        serde_json::json!([])
    );
    assert_eq!(
        instant("requests_total{missing=\"\"}", 60_000)["result"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        instant("requests_total{job=\"api\"}", 120_000)["result"],
        serde_json::json!([])
    );
    assert_eq!(
        instant("requests_total{job=\"api\"}", 179_999)["result"],
        serde_json::json!([])
    );
    assert_eq!(
        instant("requests_total{job=\"api\"}", 180_000)["result"][0]["value"][1],
        "7"
    );
    assert_eq!(
        instant("requests_total{job=\"worker\"}", 360_000)["result"],
        serde_json::json!([])
    );
    assert!(
        query::instant(
            &engine,
            "beta",
            "requests_total",
            Timestamp::milliseconds(60_000)
        )
        .unwrap()["result"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn aggregation_grouping_and_scalar_vector_arithmetic() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("data"));
    for (expression, value) in [
        ("sum(requests_total)", "7"),
        ("avg(requests_total)", "3.5"),
        ("count(requests_total)", "2"),
        ("min(requests_total)", "3"),
        ("max(requests_total)", "4"),
        ("sum(requests_total) * 2", "14"),
    ] {
        let data = query::instant(
            &engine,
            "alpha",
            expression,
            Timestamp::milliseconds(60_000),
        )
        .unwrap();
        assert_eq!(data["result"][0]["metric"], serde_json::json!({}));
        assert_eq!(data["result"][0]["value"][1], value);
    }
    let data = query::instant(
        &engine,
        "alpha",
        "sum by(job)(requests_total)",
        Timestamp::milliseconds(60_000),
    )
    .unwrap();
    assert_eq!(data["result"].as_array().unwrap().len(), 2);
    assert_eq!(
        data["result"][0]["metric"],
        serde_json::json!({"job":"api"})
    );
    let data = query::instant(
        &engine,
        "alpha",
        "requests_total + 1",
        Timestamp::milliseconds(60_000),
    )
    .unwrap();
    assert!(data["result"][0]["metric"].get("__name__").is_none());
    assert_eq!(data["result"][0]["value"][1], "4");
}

#[test]
fn range_windows_exclude_left_boundary_ignore_stale_markers_and_preserve_last_name() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("data"));
    for (expression, expected) in [
        ("sum_over_time(requests_total{job=\"api\"}[2m])", "3"),
        ("count_over_time(requests_total{job=\"api\"}[2m])", "1"),
        ("last_over_time(requests_total{job=\"api\"}[2m])", "3"),
    ] {
        let data = query::instant(
            &engine,
            "alpha",
            expression,
            Timestamp::milliseconds(120_000),
        )
        .unwrap();
        assert_eq!(data["result"][0]["value"][1], expected);
        assert_eq!(
            data["result"][0]["metric"].get("__name__").is_some(),
            expression.starts_with("last_")
        );
    }
    let data = query::range(
        &engine,
        "alpha",
        "sum(requests_total)",
        Timestamp::milliseconds(0),
        Timestamp::milliseconds(180_000),
        60_000_000_000,
    )
    .unwrap();
    assert_eq!(
        data["result"][0]["values"],
        serde_json::json!([[0.0, "3"], [60.0, "7"], [120.0, "4"], [180.0, "11"]])
    );
    assert!(
        query::range(
            &engine,
            "alpha",
            "requests_total[1m]",
            Timestamp::milliseconds(0),
            Timestamp::milliseconds(1_000),
            1_000_000_000
        )
        .is_err()
    );
}

#[test]
fn counter_ranges_account_for_resets_gaps_staleness_and_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = engine(&dir.path().join("data"));
    engine
        .ingest(Batch {
            tenant: "alpha".into(),
            metadata: vec![],
            series: vec![Series {
                labels: vec![Label {
                    name: "__name__".into(),
                    value: "reseting_total".into(),
                }],
                points: [
                    (0, 100.0),
                    (10_000, 3.0),
                    (20_000, 8.0),
                    (30_000, f64::from_bits(STALE_NAN_BITS)),
                    (40_000, 2.0),
                    (50_000, 4.0),
                ]
                .into_iter()
                .map(|(ms, value)| Point::new(Timestamp::milliseconds(ms), Value::float(value)))
                .collect(),
            }],
        })
        .unwrap();
    let evaluate = |expression: &str, millis| {
        query::instant(
            &engine,
            "alpha",
            expression,
            Timestamp::milliseconds(millis),
        )
        .unwrap()["result"]
            .clone()
    };
    for (expression, time, expected) in [
        ("rate(reseting_total[1m])", 60_000, 0.225),
        ("increase((reseting_total[1m]))", 60_000, 13.5),
        ("resets(reseting_total[1m])", 60_000, 1.0),
        ("irate(reseting_total[30s])", 45_000, 0.1),
        ("irate(reseting_total[30s])", 60_000, 0.2),
        ("resets(reseting_total[10s])", 60_000 - 1, 0.0),
        ("increase(reseting_total[1m])", 15_000, 6.0),
    ] {
        let rows = evaluate(expression, time);
        let sample = rows[0]["value"][1]
            .as_str()
            .unwrap()
            .parse::<f64>()
            .unwrap();
        assert!(
            (sample - expected).abs() < 1e-12,
            "{expression} at {time}: {rows}"
        );
        assert_eq!(rows[0]["metric"], serde_json::json!({}));
    }
    assert_eq!(
        evaluate("rate(reseting_total[10s])", 55_000),
        serde_json::json!([])
    );
}

#[test]
fn dense_counter_windows_reuse_samples_across_evaluations() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = engine(&dir.path().join("data"));
    for batch in 0..5 {
        engine
            .ingest(Batch {
                tenant: "alpha".into(),
                metadata: vec![],
                series: vec![Series {
                    labels: vec![Label {
                        name: "__name__".into(),
                        value: "dense_total".into(),
                    }],
                    points: (batch * 1000..(batch + 1) * 1000)
                        .map(|ms| Point::new(Timestamp::milliseconds(ms), Value::Integer(ms)))
                        .collect(),
                }],
            })
            .unwrap();
    }
    let result = query::range(
        &engine,
        "alpha",
        "rate(dense_total[4s])",
        Timestamp::milliseconds(4000),
        Timestamp::milliseconds(4999),
        1_000_000,
    )
    .unwrap();
    let values = result["result"][0]["values"].as_array().unwrap();
    assert_eq!(values.len(), 1000);
    assert!(values.iter().all(|point| {
        (point[1].as_str().unwrap().parse::<f64>().unwrap() - 1000.0).abs() < 1e-9
    }));
}

#[test]
fn unsupported_syntax_modifiers_depth_and_evaluation_limits_fail_explicitly() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("data"));
    for expression in [
        "requests_total + fill(0) requests_total",
        "requests_total + on(job) 1",
    ] {
        assert!(
            query::instant(
                &engine,
                "alpha",
                expression,
                Timestamp::milliseconds(60_000)
            )
            .is_err(),
            "{expression}"
        );
    }
    assert!(query::parse(&format!("{}1{}", "(".repeat(33), ")".repeat(33))).is_err());
    assert!(query::parse(&"1+".repeat(1_000)).is_err());
    assert!(
        query::range(
            &engine,
            "alpha",
            "1+1",
            Timestamp::milliseconds(0),
            Timestamp::milliseconds(11_000),
            1_000_000
        )
        .is_err()
    );
    assert!(query::parse_step("0").is_err());
    assert!(query::parse_step("NaN").is_err());
    assert!(query::parse("recording:Inf").is_ok());
    assert!(query::parse("recording:NaN").is_ok());
    assert!(query::parse("up{job=`raw\\`}[Inf]").is_err());
    assert!(query::parse("up # \" quoted comment\n[Inf]").is_err());
    for source in [
        "requests_total[NaN]",
        "requests_total[Inf]",
        "requests_total[1e309]",
        "requests_total[0xffffffffffffffffffff]",
        "requests_total offset 1e309",
    ] {
        assert!(query::parse(source).is_err(), "{source}");
    }
}

#[test]
fn numeric_duration_validation_handles_keyword_case_signs_comments_and_delimiters() {
    for source in [
        "up offset + 1e999",
        "up offset - 1e999",
        "up OFFSET 1e999",
        "up OfFsEt+1e999",
        "up offset-1e999",
        "up offset + # duration follows\n1e999",
        "sum(up offset 1e999)",
        "up offset 1e999+up",
        "up offset 0x7fffffffffffffff",
        "up OFFSET NaN",
        "up[1e999:1]",
        "up[1:1e999]",
    ] {
        assert_eq!(
            query::parse(source).unwrap_err().to_string(),
            "numeric duration out of range",
            "{source}"
        );
    }
    for source in [
        "up OFFSET + 60",
        "up offset-60",
        "sum(up offset 1m)",
        "up offset 31536001ms",
        "up[31536001ms]",
        "up{job=\"OFFSET 1e999\"}",
        "up{job=`offset + 1e999`}",
        "up # OFFSET 1e999",
        "Inf",
        "NaN",
        "1e999",
    ] {
        assert!(query::parse(source).is_ok(), "{source}");
    }
}

#[test]
fn numeric_rfc3339_times_and_duration_steps_handle_subseconds_and_negative_epochs() {
    assert_eq!(
        query::parse_time("1793794857.137").unwrap(),
        Timestamp {
            millis: 1_793_794_857_137,
            sub_millis_ns: 0
        }
    );
    assert_eq!(
        query::parse_time("1.25e1").unwrap(),
        Timestamp {
            millis: 12_500,
            sub_millis_ns: 0
        }
    );
    assert_eq!(
        query::parse_time("-0.000000001").unwrap(),
        Timestamp {
            millis: -1,
            sub_millis_ns: 999_999
        }
    );
    assert_eq!(
        query::parse_time("1970-01-01T00:00:00.000000123Z").unwrap(),
        Timestamp {
            millis: 0,
            sub_millis_ns: 123
        }
    );
    assert_eq!(query::parse_step("1m30s").unwrap(), 90_000_000_000);
    assert!(query::parse_time("Inf").is_err());
    assert!(query::parse_time("not-a-date").is_err());
}

#[test]
fn range_rejects_duplicate_labels_when_a_later_step_introduces_a_series() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = engine(&dir.path().join("data"));
    engine
        .ingest(Batch {
            tenant: "alpha".into(),
            metadata: vec![],
            series: vec![Series {
                labels: vec![
                    Label {
                        name: "__name__".into(),
                        value: "other_total".into(),
                    },
                    Label {
                        name: "job".into(),
                        value: "api".into(),
                    },
                ],
                points: vec![Point::new(
                    Timestamp::milliseconds(60_000),
                    Value::float(5.0),
                )],
            }],
        })
        .unwrap();
    let expression = "abs({__name__=~\"requests_total|other_total\"})";
    assert!(
        query::range(
            &engine,
            "alpha",
            expression,
            Timestamp::milliseconds(0),
            Timestamp::milliseconds(0),
            60_000_000_000,
        )
        .is_ok()
    );
    let error = query::range(
        &engine,
        "alpha",
        expression,
        Timestamp::milliseconds(0),
        Timestamp::milliseconds(60_000),
        60_000_000_000,
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "expression produces duplicate label sets"
    );
}

#[test]
fn selector_time_modifiers_shift_reads_and_preserve_output_times() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("data"));
    for expression in [
        "requests_total{job=\"api\"} offset 1m",
        "requests_total{job=\"api\"} @ 0",
        "requests_total{job=\"api\"} @ 60 offset 1m",
        "requests_total{job=\"api\"} offset 1m @ 60",
    ] {
        let data = query::instant(
            &engine,
            "alpha",
            expression,
            Timestamp::milliseconds(60_000),
        )
        .unwrap();
        assert_eq!(
            data["result"][0]["value"],
            serde_json::json!([60.0, "1"]),
            "{expression}"
        );
    }
    for (modifier, expected) in [("start()", "1"), ("end()", "3")] {
        let data = query::range(
            &engine,
            "alpha",
            &format!("requests_total{{job=\"api\"}} @ {modifier}"),
            Timestamp::milliseconds(0),
            Timestamp::milliseconds(60_000),
            30_000_000_000,
        )
        .unwrap();
        assert_eq!(
            data["result"][0]["values"],
            serde_json::json!([[0.0, expected], [30.0, expected], [60.0, expected]])
        );
    }
    let data = query::instant(
        &engine,
        "alpha",
        "requests_total{job=\"api\"} offset -60",
        Timestamp::milliseconds(0),
    )
    .unwrap();
    assert_eq!(data["result"][0]["value"], serde_json::json!([0.0, "3"]));
    assert!(
        query::instant(
            &engine,
            "alpha",
            "requests_total @ -1",
            Timestamp::milliseconds(60_000)
        )
        .unwrap()["result"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let data = query::instant(
        &engine,
        "alpha",
        "requests_total{job=\"api\"}[2m] offset 1m",
        Timestamp::milliseconds(120_000),
    )
    .unwrap();
    assert_eq!(
        data["result"][0]["values"],
        serde_json::json!([[0.0, "1"], [60.0, "3"]])
    );
    assert!(
        query::instant(
            &engine,
            "alpha",
            "requests_total offset -1s",
            Timestamp::milliseconds(i64::MAX)
        )
        .is_err()
    );
}

#[test]
fn ranking_preserves_instant_order_and_selects_each_range_step() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("data"));
    let data = query::instant(
        &engine,
        "alpha",
        "topk(2, requests_total)",
        Timestamp::milliseconds(0),
    )
    .unwrap();
    assert_eq!(data["result"][0]["metric"]["job"], "worker");
    assert_eq!(data["result"][1]["metric"]["job"], "api");
    let data = query::range(
        &engine,
        "alpha",
        "topk(1, requests_total)",
        Timestamp::milliseconds(0),
        Timestamp::milliseconds(180_000),
        60_000_000_000,
    )
    .unwrap();
    assert_eq!(data["result"][0]["metric"]["job"], "api");
    assert_eq!(
        data["result"][0]["values"],
        serde_json::json!([[180.0, "7"]])
    );
    assert_eq!(data["result"][1]["metric"]["job"], "worker");
    assert_eq!(
        data["result"][1]["values"],
        serde_json::json!([[0.0, "2"], [60.0, "4"], [120.0, "4"]])
    );
    for expression in [
        "topk(0, requests_total)",
        "bottomk(-1, requests_total)",
        "topk(1, missing)",
    ] {
        assert!(query::instant(&engine, "alpha", expression, Timestamp::milliseconds(0))
            .unwrap()["result"].as_array().unwrap().is_empty());
    }
    for expression in ["topk(0/0, requests_total)", "bottomk(1/0, requests_total)"] {
        assert!(query::instant(&engine, "alpha", expression, Timestamp::milliseconds(0)).is_err());
    }
}

fn values(data: &serde_json::Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = data["result"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["metric"].to_string(),
                row["value"][1].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    out.sort();
    out
}

#[test]
fn rollups_label_rewrites_absent_clamp_time_and_subqueries() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("data"));
    let at = Timestamp::milliseconds(180_000);
    let run = |expression: &str| values(&query::instant(&engine, "alpha", expression, at).unwrap());
    let api = r#"{"job":"api"}"#;
    let worker = r#"{"job":"worker"}"#;
    assert_eq!(
        run("max_over_time(requests_total[5m])"),
        [(api.into(), "7".into()), (worker.into(), "4".into())]
    );
    assert_eq!(
        run("tlast_over_time(requests_total{job=\"worker\"}[5m])"),
        [(worker.into(), "60".into())]
    );
    // MetricsQL's default_rollup is last_over_time and keeps the name;
    // vmalert restores alert state with it.
    assert_eq!(
        run("default_rollup(requests_total{job=\"worker\"}[5m])"),
        run("last_over_time(requests_total{job=\"worker\"}[5m])")
    );
    assert_eq!(
        run("default_rollup(requests_total{job=\"worker\"}[5m])")[0].0,
        r#"{"__name__":"requests_total","job":"worker"}"#
    );
    assert_eq!(
        run("tfirst_over_time(requests_total{job=\"api\"}[5m])"),
        [(api.into(), "0".into())]
    );
    assert_eq!(
        run("stddev_over_time(requests_total{job=\"worker\"}[5m])"),
        [(worker.into(), "1".into())]
    );
    assert_eq!(
        run("quantile_over_time(0.5, requests_total{job=\"api\"}[5m])"),
        [(api.into(), "3".into())]
    );
    assert_eq!(
        run(r#"label_replace(requests_total, "svc", "s-$1", "job", "(a.*)")"#),
        [
            (
                r#"{"__name__":"requests_total","job":"api","svc":"s-api"}"#.into(),
                "7".into()
            ),
            (
                r#"{"__name__":"requests_total","job":"worker"}"#.into(),
                "4".into()
            ),
        ]
    );
    assert_eq!(
        run(r#"label_join(requests_total{job="api"}, "both", "/", "__name__", "job")"#),
        [(
            r#"{"__name__":"requests_total","both":"requests_total/api","job":"api"}"#.into(),
            "7".into()
        )]
    );
    assert_eq!(
        run(r#"absent(requests_total{job="none",env=~"x"})"#),
        [(r#"{"job":"none"}"#.into(), "1".into())]
    );
    assert!(run("absent(requests_total)").is_empty());
    assert_eq!(
        run("clamp(requests_total, 2, 5)"),
        [(api.into(), "5".into()), (worker.into(), "4".into())]
    );
    assert!(run("clamp(requests_total, 5, 2)").is_empty());
    assert_eq!(
        run("sum_over_time(requests_total{job=\"api\"}[3m:1m])"),
        [(api.into(), "10".into())]
    );
    assert_eq!(
        run("deriv(requests_total{job=\"worker\"}[5m])"),
        [(worker.into(), (2.0f64 / 60.0).to_string())]
    );
    assert_eq!(
        run("quantile(0.5, requests_total)"),
        [("{}".into(), "5.5".into())]
    );
    assert_eq!(run("stddev(requests_total)"), [("{}".into(), "1.5".into())]);
    assert_eq!(
        run("stdvar by (job) (requests_total)"),
        [(api.into(), "0".into()), (worker.into(), "0".into())]
    );
    let data = query::instant(&engine, "alpha", "time()", at).unwrap();
    assert_eq!(data["result"][1], "180");
    let sorted = query::instant(&engine, "alpha", "sort_desc(requests_total)", at).unwrap();
    assert_eq!(sorted["result"][0]["value"][1], "7");
    assert!(
        query::instant(
            &engine,
            "alpha",
            r#"label_replace(requests_total, "1bad", "", "job", "")"#,
            at
        )
        .is_err()
    );
    assert!(
        query::instant(
            &engine,
            "alpha",
            r#"label_replace(requests_total, "x", "", "job", "(")"#,
            at
        )
        .is_err()
    );
}

#[test]
fn victoriametrics_dialect_drops_nan_and_does_not_extrapolate_counters() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = engine(&dir.path().join("data"));
    let at = Timestamp::milliseconds(60_000);
    let worker = r#"{"job":"worker"}"#;
    let prometheus = values(
        &query::instant(
            &engine,
            "alpha",
            "rate(requests_total{job=\"worker\"}[5m])",
            at,
        )
        .unwrap(),
    );
    assert_ne!(
        prometheus,
        [(worker.to_owned(), (2.0f64 / 60.0).to_string())]
    );
    assert_eq!(
        values(&query::instant(&engine, "alpha", "requests_total * (0/0)", at).unwrap()).len(),
        2
    );
    engine.set_dialect(query::Dialect::VictoriaMetrics);
    let run = |expression: &str| values(&query::instant(&engine, "alpha", expression, at).unwrap());
    // No sample before the window and a small first value: counted from zero.
    assert_eq!(
        run("increase(requests_total{job=\"worker\"}[2m])"),
        [(worker.into(), "4".into())]
    );
    assert_eq!(
        run("rate(requests_total{job=\"worker\"}[5m])"),
        [(worker.into(), (2.0f64 / 60.0).to_string())]
    );
    // The sample before a 30 s window starts it.
    assert_eq!(
        run("increase(requests_total{job=\"worker\"}[30s])"),
        [(worker.into(), "2".into())]
    );
    assert!(run("requests_total * (0/0)").is_empty());
    let range = query::range(
        &engine,
        "alpha",
        "requests_total * (0/0)",
        Timestamp::milliseconds(0),
        at,
        60_000_000_000,
    )
    .unwrap();
    assert_eq!(range["result"].as_array().unwrap().len(), 0);
}

#[test]
fn victoria_bare_selectors_stop_after_the_scrape_interval_and_one_sample_has_slope_zero() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = Engine::open(
        dir.path().join("data"),
        ["alpha".into()].as_slice(),
        limits(),
    )
    .unwrap();
    let series = |name: &str, points: Vec<(i64, f64)>| Series {
        labels: vec![Label {
            name: "__name__".into(),
            value: name.into(),
        }],
        points: points
            .into_iter()
            .map(|(millis, value)| Point::new(Timestamp::milliseconds(millis), Value::float(value)))
            .collect(),
    };
    engine
        .ingest(Batch {
            tenant: "alpha".into(),
            metadata: vec![],
            series: vec![
                // Scraped every 10 s, stopped at 100 s.
                series("gone", (0..=10).map(|i| (i * 10_000, i as f64)).collect()),
                series("fresh", vec![(190_000, 5.0)]),
                // A counter that dips by less than an eighth (a partial reset).
                series(
                    "dips_total",
                    vec![
                        (160_000, 92.0),
                        (170_000, 97.0),
                        (180_000, 88.0),
                        (190_000, 89.0),
                    ],
                ),
                series("single_total", vec![(190_000, 88.0)]),
            ],
        })
        .unwrap();
    // Evaluations at 105, 135, 165 and 195 s: the sample at 100 s is 5, 35,
    // 65 and 95 s old.
    let points = |engine: &Engine| {
        query::range(
            engine,
            "alpha",
            "gone",
            Timestamp::milliseconds(105_000),
            Timestamp::milliseconds(195_000),
            30_000_000_000,
        )
        .unwrap()["result"][0]["values"]
            .as_array()
            .unwrap()
            .len()
    };
    let at = Timestamp::milliseconds(195_000);
    let slope =
        |engine: &Engine| values(&query::instant(engine, "alpha", "deriv(fresh[5m])", at).unwrap());
    // PromQL: the five-minute lookback; deriv needs two samples.
    assert_eq!(points(&engine), 4);
    assert!(slope(&engine).is_empty());
    assert_eq!(
        values(&query::instant(&engine, "alpha", "-(fresh - fresh)", at).unwrap()),
        [("{}".to_owned(), "-0".to_owned())]
    );
    // MetricsQL: the step (30 s), as the series' 10 s interval tolerates no
    // more; that interval is read from the two samples before the first
    // evaluation, not guessed from the step (which would allow 37.5 s).
    engine.set_dialect(query::Dialect::VictoriaMetrics);
    assert_eq!(points(&engine), 1);
    assert_eq!(slope(&engine), [("{}".to_owned(), "0".to_owned())]);
    let increase = |expression: &str| {
        values(&query::instant(&engine, "alpha", expression, at).unwrap())[0]
            .1
            .clone()
    };
    // The dip adds its 9 back and 89 is then compared with 88, not 97:
    // 89 + 9 - 92 (92 is far above the first step, so it is the baseline).
    assert_eq!(increase("increase(dips_total[1m])"), "6");
    // One sample and nothing after it: no step to judge 88 by, so it is the
    // baseline and nothing increased.
    assert_eq!(increase("increase(single_total[1m])"), "0");
    // `-x` is `0 - x`: dividing by a negated zero slope is +Inf, not -Inf.
    assert_eq!(
        values(&query::instant(&engine, "alpha", "fresh / -deriv(fresh[5m])", at).unwrap()),
        [("{}".to_owned(), "+Inf".to_owned())]
    );
}

/// `ARTEMIS_METRICS_TEST_STORAGE=tsdb` runs this suite against the TSDB.
fn limits() -> artemis_metrics::engine::Limits {
    let mut limits = artemis_metrics::engine::Limits::default();
    if std::env::var("ARTEMIS_METRICS_TEST_STORAGE").as_deref() == Ok("tsdb") {
        limits.storage = artemis_metrics::engine::StorageKind::Tsdb;
    }
    limits
}

#[test]
fn counter_functions_read_subqueries() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("data"));
    let answer = query::instant(
        &engine,
        "alpha",
        "sum by (job) (increase((max by (job) (requests_total))[3m:1m]))",
        Timestamp::milliseconds(180_000),
    )
    .unwrap();
    let rows = answer["result"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{answer}");
    for row in rows {
        let value: f64 = row["value"][1].as_str().unwrap().parse().unwrap();
        assert!(value.is_finite() && value >= 0.0, "{answer}");
    }
    // Subquery instants 60s, 120s, 180s: api goes 3 -> 7, worker stays 4.
    let value = |job: &str| -> f64 {
        let row = rows.iter().find(|row| row["metric"]["job"] == job).unwrap();
        row["value"][1].as_str().unwrap().parse().unwrap()
    };
    assert!(value("api") >= 4.0, "{answer}");
    assert_eq!(value("worker"), 0.0, "{answer}");
}

#[test]
fn last_over_time_sees_the_latest_real_point_of_its_window() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("data"));
    // api: 1 at 0s, 3 at 60s, stale at 120s, 7 at 180s; worker: 2, 4.
    for (time, worker, api) in [
        (120_000, Some(4.0), Some(3.0)),
        (170_000, Some(4.0), Some(3.0)),
        (200_000, Some(4.0), Some(7.0)),
    ] {
        let answer = query::instant(
            &engine,
            "alpha",
            "last_over_time(requests_total[3m])",
            Timestamp::milliseconds(time),
        )
        .unwrap();
        let value = |job: &str| {
            answer["result"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["metric"]["job"] == job)
                .map(|row| row["value"][1].as_str().unwrap().parse::<f64>().unwrap())
        };
        assert_eq!(value("worker"), worker, "{time} {answer}");
        assert_eq!(value("api"), api, "{time} {answer}");
    }
}

/// A source that never cuts counter selections, to compare answers with.
struct Whole<'a>(&'a Engine);

impl query::Source for Whole<'_> {
    fn select(
        &self,
        tenant: &str,
        matchers: &[artemis_metrics::engine::Matcher],
        start: Timestamp,
        end: Timestamp,
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, artemis_metrics::engine::EngineError> {
        self.0
            .select(tenant, matchers, start, end, max_series, max_points)
    }
    fn select_instant_window(
        &self,
        tenant: &str,
        matchers: &[artemis_metrics::engine::Matcher],
        lookback_start: Timestamp,
        window: (Timestamp, Timestamp),
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, artemis_metrics::engine::EngineError> {
        self.0.select_instant_window(
            tenant,
            matchers,
            lookback_start,
            window,
            max_series,
            max_points,
        )
    }
    fn query_limits(&self) -> query::QueryLimits {
        query::Source::query_limits(self.0)
    }
    fn dialect(&self) -> query::Dialect {
        query::Source::dialect(self.0)
    }
    fn metadata(
        &self,
        tenant: &str,
    ) -> Result<
        Vec<artemis_protocol::remote_write::MetricMetadata>,
        artemis_metrics::engine::EngineError,
    > {
        query::Source::metadata(self.0, tenant)
    }
}

#[test]
fn long_counter_windows_answer_alike_from_cut_selections() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = Engine::open(dir.path().join("data"), ["alpha".into()].as_slice(), {
        let mut limits = limits();
        limits.storage = artemis_metrics::engine::StorageKind::Tsdb;
        limits
    })
    .unwrap();
    engine.set_query_limits(query::QueryLimits {
        max_series: 100,
        max_input_points: 10_000_000,
        max_input_bytes: 1 << 31,
        max_output_points: 100_000,
        max_work: 100_000_000,
    });
    engine.set_dialect(query::Dialect::VictoriaMetrics);
    // Three days of a counter every 15 s (jittered), with full and partial
    // resets and a gap, ingested in parts with checkpoints between.
    let day = 86_400_000i64;
    let mut value = 0.0;
    let mut points = Vec::new();
    for i in 0..(3 * day / 15_000) {
        let t = i * 15_000 + (i * 37) % 900;
        if (40_000..40_400).contains(&i) {
            continue;
        }
        value += ((i * 7919) % 17) as f64;
        if i % 4999 == 2500 {
            value = 1.0;
        }
        if i % 7001 == 3000 {
            value -= 5.0;
        }
        points.push(Point::new(Timestamp::milliseconds(t), Value::float(value)));
    }
    for part in points.chunks(5_000) {
        engine
            .ingest(Batch {
                tenant: "alpha".into(),
                metadata: vec![],
                series: vec![Series {
                    labels: vec![
                        Label {
                            name: "__name__".into(),
                            value: "calls_total".into(),
                        },
                        Label {
                            name: "job".into(),
                            value: "api".into(),
                        },
                    ],
                    points: part.to_vec(),
                }],
            })
            .unwrap();
        engine.checkpoint().unwrap();
    }
    let end = 3 * day - 60_000;
    for expression in [
        "rate(calls_total[1d])",
        "increase(calls_total[2d])",
        "increase(calls_total[1h])",
        "irate(calls_total[6h])",
        "resets(calls_total[2d])",
        "sum(rate(calls_total[3h] offset 1h))",
        // Short counter windows a subquery evaluates for hours.
        "avg_over_time((sum by (job) (rate(calls_total[5m])))[12h:5m] offset 12h)",
        "avg_over_time(((sum by (job) (rate(calls_total[5m]))) ^ 2)[12h:5m])",
        "max_over_time(increase(calls_total[10m])[1d:7m])",
        "avg_over_time(rate(calls_total[5m] offset 3m)[6h:1m])",
        "min_over_time(irate(calls_total[2m])[3h:30s])",
        "max_over_time(avg_over_time(rate(calls_total[2m])[1h:1m])[12h:1h])",
        // Each window's largest and smallest samples.
        "group by (job) (max_over_time(calls_total[2d] offset 1h))",
        "max_over_time(calls_total[1d])",
        "min_over_time(calls_total[3h] offset 7m)",
        "max_over_time(calls_total[2h]) - min_over_time(calls_total[2h])",
    ] {
        let at = Timestamp::milliseconds(end);
        // An instant time off the millisecond, as API callers send it.
        let odd = Timestamp {
            millis: end - 7,
            sub_millis_ns: 654_321,
        };
        assert_eq!(
            values(&query::instant(&engine, "alpha", expression, odd).unwrap()),
            values(&query::instant(&Whole(&engine), "alpha", expression, odd).unwrap()),
            "instant off the millisecond {expression}"
        );
        assert_eq!(
            values(&query::instant(&engine, "alpha", expression, at).unwrap()),
            values(&query::instant(&Whole(&engine), "alpha", expression, at).unwrap()),
            "instant {expression}"
        );
        let (start, step) = (Timestamp::milliseconds(end - day), 1_800_000_000_000);
        assert_eq!(
            query::range(&engine, "alpha", expression, start, at, step).unwrap(),
            query::range(&Whole(&engine), "alpha", expression, start, at, step).unwrap(),
            "range {expression}"
        );
    }
    // The cut selection is a small part of the whole.
    let matchers = [artemis_metrics::engine::Matcher::Equal(
        "__name__".into(),
        "calls_total".into(),
    )];
    let windows = artemis_metrics::thin::Windows {
        first_ms: end,
        last_ms: end,
        step_ms: 1,
        range_ms: 2 * day,
    };
    let count = |rows: Vec<Series>| rows.iter().map(|s| s.points.len()).sum::<usize>();
    let whole = count(
        engine
            .select(
                "alpha",
                &matchers,
                Timestamp::milliseconds(0),
                Timestamp::milliseconds(end),
                10,
                10_000_000,
            )
            .unwrap(),
    );
    let cut = count(
        engine
            .select_thinned(
                "alpha",
                &matchers,
                Timestamp::milliseconds(0),
                Timestamp::milliseconds(end),
                artemis_metrics::thin::Cut::Counter(windows),
                10,
                10_000_000,
            )
            .unwrap(),
    );
    assert!(cut * 20 < whole, "{cut} of {whole}");
    // A subquery's short rates select only their edges too: 12 hours of
    // 5-minute rates fit a budget the whole selection exceeds.
    engine.set_query_limits(query::QueryLimits {
        max_series: 100,
        max_input_points: 1_500,
        max_input_bytes: 1 << 31,
        max_output_points: 100_000,
        max_work: 100_000_000,
    });
    let expression = "avg_over_time((sum by (job) (rate(calls_total[5m])))[12h:5m])";
    let at = Timestamp::milliseconds(end);
    assert!(query::instant(&Whole(&engine), "alpha", expression, at).is_err());
    query::instant(&engine, "alpha", expression, at).unwrap();
    // So do two days of a series under max_over_time.
    let expression = "group by (job) (max_over_time(calls_total[2d] offset 1h))";
    assert!(query::instant(&Whole(&engine), "alpha", expression, at).is_err());
    query::instant(&engine, "alpha", expression, at).unwrap();
}

/// A source that fetches a plan's selections ahead, as the sharded querier
/// does: every answer must equal the one-by-one plan's.
struct Ahead<'a> {
    engine: &'a Engine,
    batches: std::sync::atomic::AtomicUsize,
    fetched: std::sync::atomic::AtomicUsize,
    points: Option<usize>,
}

impl query::Source for Ahead<'_> {
    fn select(
        &self,
        tenant: &str,
        matchers: &[artemis_metrics::engine::Matcher],
        start: Timestamp,
        end: Timestamp,
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, artemis_metrics::engine::EngineError> {
        query::Source::select(
            self.engine,
            tenant,
            matchers,
            start,
            end,
            max_series,
            max_points,
        )
    }
    fn select_instant_window(
        &self,
        tenant: &str,
        matchers: &[artemis_metrics::engine::Matcher],
        lookback_start: Timestamp,
        window: (Timestamp, Timestamp),
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, artemis_metrics::engine::EngineError> {
        query::Source::select_instant_window(
            self.engine,
            tenant,
            matchers,
            lookback_start,
            window,
            max_series,
            max_points,
        )
    }
    fn select_cut(
        &self,
        tenant: &str,
        matchers: &[artemis_metrics::engine::Matcher],
        range: (Timestamp, Timestamp),
        windows: artemis_metrics::thin::Cut,
        limits: (usize, usize),
    ) -> Result<Vec<Series>, artemis_metrics::engine::EngineError> {
        query::Source::select_cut(self.engine, tenant, matchers, range, windows, limits)
    }
    fn query_limits(&self) -> query::QueryLimits {
        let mut limits = query::Source::query_limits(self.engine);
        if let Some(points) = self.points {
            limits.max_input_points = points;
        }
        limits
    }
    fn dialect(&self) -> query::Dialect {
        query::Source::dialect(self.engine)
    }
    fn metadata(
        &self,
        tenant: &str,
    ) -> Result<
        Vec<artemis_protocol::remote_write::MetricMetadata>,
        artemis_metrics::engine::EngineError,
    > {
        query::Source::metadata(self.engine, tenant)
    }
    fn parallel_selects(&self) -> bool {
        true
    }
    fn select_many(
        &self,
        tenant: &str,
        calls: &[query::Call],
    ) -> Vec<Result<Vec<Series>, artemis_metrics::engine::EngineError>> {
        self.batches
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.fetched
            .fetch_add(calls.len(), std::sync::atomic::Ordering::Relaxed);
        calls.iter().map(|call| call.run(self, tenant)).collect()
    }
}

#[test]
fn selections_fetched_ahead_answer_as_one_by_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = engine(&dir.path().join("data"));
    for dialect in [query::Dialect::Prometheus, query::Dialect::VictoriaMetrics] {
        engine.set_dialect(dialect);
        let ahead = Ahead {
            engine: &engine,
            batches: Default::default(),
            fetched: Default::default(),
            points: None,
        };
        for expression in [
            "sum(requests_total) / count(requests_total)",
            "requests_total{job=\"api\"} + on() group_left requests_total{job=\"worker\"}",
            "sum(rate(requests_total[5m])) + sum(increase(requests_total[5m]))",
            "max_over_time(requests_total[3h]) - min_over_time(requests_total[3h])",
            "sum_over_time(requests_total[3m]) + sum_over_time(requests_total[3m])",
            "last_over_time(requests_total[10m]) or requests_total offset 1m",
            "requests_total unless requests_total{job=\"nope\"}",
        ] {
            for time in [60_000, 180_000] {
                let at = Timestamp::milliseconds(time);
                assert_eq!(
                    query::instant(&ahead, "alpha", expression, at).map_err(|e| e.to_string()),
                    query::instant(&engine, "alpha", expression, at).map_err(|e| e.to_string()),
                    "{dialect:?} {expression} @ {time}"
                );
            }
            assert_eq!(
                query::range(
                    &ahead,
                    "alpha",
                    expression,
                    Timestamp::milliseconds(0),
                    Timestamp::milliseconds(240_000),
                    30_000_000_000,
                )
                .map_err(|e| e.to_string()),
                query::range(
                    &engine,
                    "alpha",
                    expression,
                    Timestamp::milliseconds(0),
                    Timestamp::milliseconds(240_000),
                    30_000_000_000,
                )
                .map_err(|e| e.to_string()),
                "{dialect:?} range {expression}"
            );
        }
        assert!(ahead.batches.load(std::sync::atomic::Ordering::Relaxed) > 0);
        // A lone selector is not fetched ahead.
        let before = ahead.batches.load(std::sync::atomic::Ordering::Relaxed);
        query::instant(
            &ahead,
            "alpha",
            "requests_total",
            Timestamp::milliseconds(60_000),
        )
        .unwrap();
        assert_eq!(
            ahead.batches.load(std::sync::atomic::Ordering::Relaxed),
            before
        );
    }
}

#[test]
fn selections_fetched_ahead_keep_the_query_point_budget() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("data"));
    // Each selector alone fits; together they pass the budget.
    let ahead = Ahead {
        engine: &engine,
        batches: Default::default(),
        fetched: Default::default(),
        points: Some(6),
    };
    let one = query::instant(
        &ahead,
        "alpha",
        "sum_over_time(requests_total[10m])",
        Timestamp::milliseconds(180_000),
    );
    assert!(one.is_ok(), "{one:?}");
    let both = query::instant(
        &ahead,
        "alpha",
        "sum_over_time(requests_total[10m]) + sum_over_time(requests_total{job=\"api\"}[10m])",
        Timestamp::milliseconds(180_000),
    );
    assert!(both.is_err(), "{both:?}");
    assert_eq!(ahead.fetched.load(std::sync::atomic::Ordering::Relaxed), 2);
}

#[test]
fn long_ranges_of_bare_selectors_answer_alike_when_cut() {
    use artemis_metrics::engine::{Limits, StorageKind};
    let dir = tempfile::tempdir().unwrap();
    let open = |name: &str, storage: StorageKind| {
        let limits = Limits {
            storage,
            ..Limits::default()
        };
        let mut engine =
            Engine::open(dir.path().join(name), ["alpha".into()].as_slice(), limits).unwrap();
        engine.set_dialect(query::Dialect::VictoriaMetrics);
        engine
    };
    let mut cut = open("tsdb", StorageKind::Tsdb);
    let mut whole = open("journal", StorageKind::default());
    const HOUR: i64 = 3_600_000;
    let gauge = |job: &str, points: Vec<(i64, f64)>| Series {
        labels: vec![
            Label {
                name: "__name__".into(),
                value: "gauge".into(),
            },
            Label {
                name: "job".into(),
                value: job.into(),
            },
        ],
        points: points
            .into_iter()
            .map(|(t, v)| Point::new(Timestamp::milliseconds(t), Value::float(v)))
            .collect(),
    };
    // Hour by hour, as scrapes arrive: a steady 15 s series, one scraped
    // every 40 s that goes stale and comes back, one that stops at hour 5.
    for hour in 0..12 {
        let from = hour * HOUR;
        let steady: Vec<_> = (0..240)
            .map(|i| (from + i * 15_000, ((from / 15_000 + i) % 11) as f64))
            .collect();
        let mut slow: Vec<_> = (0..90)
            .map(|i| (from + i * 40_000 + 7, ((i * 3) % 5) as f64))
            .collect();
        if hour == 4 {
            slow.truncate(30);
            slow.push((from + 30 * 40_000 + 7, f64::from_bits(STALE_NAN_BITS)));
        }
        if hour == 5 {
            slow.clear();
        }
        let mut series = vec![gauge("steady", steady), gauge("slow", slow)];
        if hour < 5 {
            series.push(gauge(
                "stops",
                (0..120).map(|i| (from + i * 30_000, i as f64)).collect(),
            ));
        }
        for engine in [&mut cut, &mut whole] {
            engine
                .ingest(Batch {
                    tenant: "alpha".into(),
                    metadata: vec![],
                    series: series.clone(),
                })
                .unwrap();
        }
    }
    let sorted = |mut data: serde_json::Value| {
        data["result"]
            .as_array_mut()
            .unwrap()
            .sort_by_key(|row| row["metric"].to_string());
        data
    };
    for expression in [
        "gauge",
        "sum(gauge)",
        "max by (job) (gauge)",
        "gauge offset 10m",
        "count(gauge > 3)",
        "max by (job) (gauge) * on (job) group_left() group by (job) (gauge)",
        "max_over_time(gauge[30m:5m])",
        "tfirst_over_time(gauge[40m])",
        "tlast_over_time(gauge[30m])",
        "min by (job) (tfirst_over_time(gauge[50m]))",
    ] {
        for at in [6 * HOUR, 11 * HOUR + 1_234, 12 * HOUR] {
            let answer = |engine: &Engine| {
                sorted(
                    query::instant(engine, "alpha", expression, Timestamp::milliseconds(at))
                        .unwrap(),
                )
            };
            assert_eq!(answer(&cut), answer(&whole), "{expression} at {at}");
        }
        for (start, end, step) in [
            (HOUR, 11 * HOUR, 60_000_000_000i128),
            (HOUR + 7_000, 11 * HOUR, 300_000_000_000),
            (2 * HOUR, 6 * HOUR, 37_000_000_000),
        ] {
            let answer = |engine: &Engine| {
                sorted(
                    query::range(
                        engine,
                        "alpha",
                        expression,
                        Timestamp::milliseconds(start),
                        Timestamp::milliseconds(end),
                        step,
                    )
                    .unwrap(),
                )
            };
            assert_eq!(
                answer(&cut),
                answer(&whole),
                "{expression} {start}..{end} step {step}"
            );
        }
    }
}

/// An engine whose outermost subqueries keep their answers across queries,
/// noting where each selection starts.
struct Reusing<'a> {
    engine: &'a Engine,
    cache: std::sync::Arc<query::SubqueryCache>,
    starts: std::sync::Mutex<Vec<i128>>,
}

impl Reusing<'_> {
    fn note(&self, start: Timestamp) {
        self.starts.lock().unwrap().push(query::nanos(start));
    }
}

impl query::Source for Reusing<'_> {
    fn select(
        &self,
        tenant: &str,
        matchers: &[artemis_metrics::engine::Matcher],
        start: Timestamp,
        end: Timestamp,
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, artemis_metrics::engine::EngineError> {
        self.note(start);
        query::Source::select(
            self.engine,
            tenant,
            matchers,
            start,
            end,
            max_series,
            max_points,
        )
    }
    fn select_instant_window(
        &self,
        tenant: &str,
        matchers: &[artemis_metrics::engine::Matcher],
        lookback_start: Timestamp,
        window: (Timestamp, Timestamp),
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, artemis_metrics::engine::EngineError> {
        self.note(lookback_start);
        query::Source::select_instant_window(
            self.engine,
            tenant,
            matchers,
            lookback_start,
            window,
            max_series,
            max_points,
        )
    }
    fn query_limits(&self) -> query::QueryLimits {
        query::Source::query_limits(self.engine)
    }
    fn dialect(&self) -> query::Dialect {
        query::Source::dialect(self.engine)
    }
    fn subquery_cache(&self) -> Option<std::sync::Arc<query::SubqueryCache>> {
        Some(self.cache.clone())
    }
    fn metadata(
        &self,
        tenant: &str,
    ) -> Result<
        Vec<artemis_protocol::remote_write::MetricMetadata>,
        artemis_metrics::engine::EngineError,
    > {
        query::Source::metadata(self.engine, tenant)
    }
}

#[test]
fn subqueries_answer_alike_from_kept_answers_and_select_less() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine =
        Engine::open(dir.path().join("e"), ["alpha".into()].as_slice(), limits()).unwrap();
    engine.set_dialect(query::Dialect::VictoriaMetrics);
    const MINUTE: i64 = 60_000;
    let series = |job: &str, every: i64, f: fn(i64) -> f64| Series {
        labels: vec![
            Label {
                name: "__name__".into(),
                value: "gauge".into(),
            },
            Label {
                name: "job".into(),
                value: job.into(),
            },
        ],
        points: (0..12 * 60 * MINUTE / every)
            .map(|i| Point::new(Timestamp::milliseconds(i * every), Value::float(f(i))))
            .collect(),
    };
    engine
        .ingest(Batch {
            tenant: "alpha".into(),
            metadata: vec![],
            series: vec![
                series("api", 15_000, |i| (i % 13) as f64),
                series("web", 60_000, |i| ((i * 7) % 5) as f64 + 0.5),
            ],
        })
        .unwrap();
    let reusing = Reusing {
        engine: &engine,
        cache: std::sync::Arc::new(query::SubqueryCache::with_timing(
            1 << 24,
            0,
            std::time::Duration::from_secs(3600),
        )),
        starts: Default::default(),
    };
    let at = |minutes: i64| Timestamp::milliseconds(minutes * MINUTE + 1_234);
    for expression in [
        "avg_over_time((sum by (job) (avg_over_time(gauge[5m])))[3h:5m])",
        "avg_over_time(((max(gauge)) ^ 2)[3h:5m])",
        "avg_over_time(((max(gauge)) ^ 2)[3h:5m] offset 2h)",
        "max_over_time(gauge[1h:1m]) - min_over_time(gauge[1h:1m])",
        "quantile_over_time(0.9, sum(gauge)[2h:10m])",
    ] {
        for minutes in [300, 301, 307, 330, 331, 420, 600] {
            reusing.starts.lock().unwrap().clear();
            let kept = query::instant(&reusing, "alpha", expression, at(minutes)).unwrap();
            let fresh = query::instant(&engine, "alpha", expression, at(minutes)).unwrap();
            assert_eq!(kept, fresh, "{expression} at {minutes}m");
        }
        let kept = query::range(
            &reusing,
            "alpha",
            expression,
            at(400),
            at(500),
            90_000_000_000,
        )
        .unwrap();
        let fresh = query::range(
            &engine,
            "alpha",
            expression,
            at(400),
            at(500),
            90_000_000_000,
        )
        .unwrap();
        assert_eq!(kept, fresh, "{expression} over 400-500m");
    }
    // Asked again a minute later, the 3-hour subquery selects only around
    // its newest instants.
    let expression = "avg_over_time((sum by (job) (avg_over_time(gauge[5m])))[3h:5m])";
    query::instant(&reusing, "alpha", expression, at(700)).unwrap();
    reusing.starts.lock().unwrap().clear();
    query::instant(&reusing, "alpha", expression, at(701)).unwrap();
    let earliest = *reusing.starts.lock().unwrap().iter().min().unwrap();
    assert!(
        earliest >= query::nanos(at(680)),
        "selected from {}m",
        earliest / 60_000_000_000
    );
}

/// A range query walks each series once for all its steps, on several threads
/// when there are many series; every step must still get what evaluating the
/// query at that instant gives.
#[test]
fn each_step_of_a_range_query_answers_as_an_instant_query_does() {
    const SERIES: i64 = 600;
    const SAMPLES: i64 = 120;
    let dir = tempfile::tempdir().unwrap();
    for (storage, dialect) in [
        (
            artemis_metrics::engine::StorageKind::Tsdb,
            query::Dialect::VictoriaMetrics,
        ),
        (
            artemis_metrics::engine::StorageKind::Tsdb,
            query::Dialect::Prometheus,
        ),
        (
            artemis_metrics::engine::StorageKind::Journal,
            query::Dialect::Prometheus,
        ),
    ] {
        let mut engine = Engine::open(
            dir.path().join(format!("{storage:?}-{dialect:?}")),
            ["alpha".into()].as_slice(),
            artemis_metrics::engine::Limits {
                storage,
                max_batch_bytes: 16 << 20,
                max_wal_bytes: 64 << 20,
                max_batch_points: 100_000,
                max_tenant_points: 1_000_000,
                max_tenant_state_bytes: 128 << 20,
                max_total_state_bytes: 256 << 20,
                ..Default::default()
            },
        )
        .unwrap();
        engine.set_dialect(dialect);
        engine.set_query_limits(query::QueryLimits {
            max_input_points: 1_000_000,
            max_input_bytes: 1 << 30,
            max_work: 100_000_000,
            ..Default::default()
        });
        // MetricsQL estimates each series' scrape interval from the first
        // samples selected, which are not the same for a range and an
        // instant: there the scrapes are regular.
        let regular = dialect == query::Dialect::VictoriaMetrics;
        let series = (0..SERIES)
            .map(|id| {
                let mut total = 0.0;
                Series {
                    labels: [
                        ("__name__", "work_total".to_owned()),
                        ("group", format!("{}", id % 7)),
                        ("id", format!("{id}")),
                    ]
                    .map(|(name, value)| Label {
                        name: name.into(),
                        value,
                    })
                    .to_vec(),
                    points: (0..SAMPLES)
                        // Some series pause, some start again from zero, some
                        // say that they stopped.
                        .filter(|index| regular || id % 5 != 0 || !(40..60).contains(index))
                        .map(|index| {
                            total += ((id * 31 + index * 17) % 23) as f64 / 3.0;
                            if id % 11 == 0 && index % 50 == 49 {
                                total = 1.0;
                            }
                            let value = if !regular && id % 13 == 0 && index % 30 == 29 {
                                Value::FloatBits(STALE_NAN_BITS)
                            } else {
                                Value::float(total)
                            };
                            Point::new(Timestamp::milliseconds(index * 15_000 + id % 3), value)
                        })
                        .collect(),
                }
            })
            .collect();
        engine
            .ingest(Batch {
                tenant: "alpha".into(),
                metadata: vec![],
                series,
            })
            .unwrap();
        let read = |row: &serde_json::Value| {
            let number: f64 = row[1].as_str().unwrap().parse().unwrap();
            (row[0].to_string(), number)
        };
        let (start, step, steps) = (-300_000i64, 300_000i64, 9);
        for expression in [
            "work_total",
            "rate(work_total[5m])",
            "increase(work_total[2m] offset 1m)",
            "resets(work_total[10m])",
            "irate(work_total[5m])",
            "max_over_time(work_total[5m])",
            "quantile_over_time(0.4, work_total[4m])",
            "predict_linear(work_total[5m], 60)",
            "last_over_time(work_total[1m])",
            "sum(work_total)",
            "sum by (group) (rate(work_total[5m]))",
            "avg without (id) (increase(work_total[5m] @ 900))",
            "min by (group) (avg_over_time(work_total[3m]))",
            "sum by (group) (rate(work_total[5m])) / on (group) count by (group) (work_total)",
            "topk(3, rate(work_total[5m]))",
            "max_over_time(sum by (group) (rate(work_total[2m]))[6m:1m])",
        ] {
            let mut expected = std::collections::BTreeMap::<String, Vec<_>>::new();
            for index in 0..steps {
                let at = Timestamp::milliseconds(start + index * step);
                let data = query::instant(&engine, "alpha", expression, at).unwrap();
                for row in data["result"].as_array().unwrap() {
                    expected
                        .entry(row["metric"].to_string())
                        .or_default()
                        .push(read(&row["value"]));
                }
            }
            let data = query::range(
                &engine,
                "alpha",
                expression,
                Timestamp::milliseconds(start),
                Timestamp::milliseconds(start + (steps - 1) * step),
                i128::from(step) * 1_000_000,
            )
            .unwrap();
            let answered: std::collections::BTreeMap<String, Vec<_>> = data["result"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    let values = row["values"].as_array().unwrap();
                    (row["metric"].to_string(), values.iter().map(read).collect())
                })
                .collect();
            assert!(!expected.is_empty(), "{expression}");
            assert!(
                answered.keys().eq(expected.keys()),
                "{expression} {storage:?} {dialect:?}"
            );
            for (metric, expected) in &expected {
                let answered = &answered[metric];
                assert_eq!(answered.len(), expected.len(), "{expression} {metric}");
                for ((at, a), (time, b)) in answered.iter().zip(expected) {
                    // Resets before the window, which only the range selects,
                    // may move a sum's last digit.
                    assert!(
                        at == time && (a - b).abs() <= 1e-9 * b.abs().max(1e-3),
                        "{expression} {metric} {storage:?} {dialect:?}: {a} is {b} at {time}"
                    );
                }
            }
        }
    }
}
