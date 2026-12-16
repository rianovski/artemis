use std::path::Path;

use artemis_metrics::engine::{
    Batch, Engine, EngineError, Limits, Matcher, Point, STALE_NAN_BITS, Series, Timestamp, Value,
};
use artemis_protocol::remote_write::{Label, MetricMetadata, Sample, TimeSeries, WriteRequest};
use proptest::prelude::*;

fn open(path: &Path, limits: Limits) -> Engine {
    Engine::open(path, &["alpha".into(), "beta".into()], limits).unwrap()
}

fn label(name: &str, value: &str) -> Label {
    Label {
        name: name.into(),
        value: value.into(),
    }
}

fn batch(tenant: &str, name: &str, samples: &[(i64, Value)]) -> Batch {
    Batch {
        tenant: tenant.into(),
        metadata: vec![],
        series: vec![Series {
            labels: vec![label("__name__", name)],
            points: samples
                .iter()
                .map(|(time, value)| Point::new(Timestamp::milliseconds(*time), *value))
                .collect(),
        }],
    }
}

fn all(engine: &Engine, tenant: &str) -> Vec<Series> {
    engine
        .select(
            tenant,
            &[],
            Timestamp::milliseconds(i64::MIN),
            Timestamp {
                millis: i64::MAX,
                sub_millis_ns: 999_999,
            },
            100_000,
            1_000_000,
        )
        .unwrap()
}

#[test]
fn domain_records_migrate_from_raw_and_roundtrip_compressed_exact_values() {
    if tsdb() {
        // Journal only: sub-millisecond times and integer values are exact
        // there; the TSDB stores whole milliseconds and float bits.
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("data");
    let raw = Limits {
        snapshot_compression: artemis_storage::Compression::None,
        ..self::limits()
    };
    let mut data = batch(
        "alpha",
        "compressed_values",
        &(0..2048)
            .map(|time| {
                (
                    time,
                    if time % 3 == 0 {
                        Value::Integer(i64::MAX - time)
                    } else {
                        Value::FloatBits(STALE_NAN_BITS + time as u64)
                    },
                )
            })
            .collect::<Vec<_>>(),
    );
    data.series[0].points.push(Point::new(
        Timestamp::nanoseconds(2_000_001),
        Value::float(-0.0),
    ));
    {
        let mut engine = open(&path, raw);
        engine.ingest(data.clone()).unwrap();
        engine.checkpoint().unwrap();
    }
    {
        let mut engine = open(&path, limits());
        engine.checkpoint().unwrap();
        assert_eq!(engine.ingest(data.clone()).unwrap(), 0);
    }
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["version"], 2);
    assert!(
        manifest["segments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|segment| segment.get("encoded_bytes").is_some())
    );
    let mut engine = open(&path, limits());
    assert_eq!(engine.accounting("alpha").unwrap().points, 2049);
    assert_eq!(engine.ingest(data).unwrap(), 0);
}

#[test]
fn fsynced_batches_replay_exact_bits_precise_times_and_metadata() {
    if tsdb() {
        // Journal only: sub-millisecond times and integer values are exact
        // there; the TSDB stores whole milliseconds and float bits.
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let expected;
    let accounting;
    {
        let mut engine = open(&path, limits());
        let mut data = batch(
            "alpha",
            "counter_total",
            &[
                (-1, Value::float(-0.0)),
                (0, Value::FloatBits(STALE_NAN_BITS)),
                (1, Value::float(f64::INFINITY)),
                (2, Value::Integer(i64::MAX)),
            ],
        );
        data.series[0].points.push(Point::new(
            Timestamp::nanoseconds(2_000_001),
            Value::Integer(i64::MIN),
        ));
        data.metadata.push(MetricMetadata {
            r#type: 1,
            metric_family_name: "counter_total".into(),
            help: "events".into(),
            unit: "events".into(),
        });
        assert_eq!(engine.ingest(data).unwrap(), 5);
        assert_eq!(engine.sequence(), 1);
        expected = all(&engine, "alpha");
        accounting = engine.accounting("alpha").unwrap();
    }
    let engine = open(&path, limits());
    assert_eq!(all(&engine, "alpha"), expected);
    assert_eq!(engine.accounting("alpha").unwrap(), accounting);
    assert!(all(&engine, "beta").is_empty());
    assert_eq!(engine.metadata("alpha").unwrap()[0].help, "events");
}

#[test]
fn retry_is_idempotent_conflict_and_invalid_batch_reject_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = open(&dir.path().join("data"), limits());
    let data = batch("alpha", "temperature", &[(1, Value::float(3.0))]);
    engine.ingest(data.clone()).unwrap();
    assert_eq!(engine.ingest(data).unwrap(), 0);
    assert_eq!(engine.sequence(), 1);
    let mut conflict = batch(
        "alpha",
        "temperature",
        &[(2, Value::float(4.0)), (1, Value::float(9.0))],
    );
    conflict.series.push(
        batch("alpha", "new_series", &[(3, Value::float(5.0))])
            .series
            .remove(0),
    );
    assert!(matches!(
        engine.ingest(conflict),
        Err(EngineError::Conflict)
    ));
    let mut invalid = batch("alpha", "new_series", &[(2, Value::float(5.0))]);
    invalid.series.push(
        batch("alpha", "invalid name", &[(3, Value::float(5.0))])
            .series
            .remove(0),
    );
    assert!(matches!(
        engine.ingest(invalid),
        Err(EngineError::Invalid(_))
    ));
    assert_eq!(engine.sequence(), 1);
    assert_eq!(engine.accounting("alpha").unwrap().points, 1);
    let conflicting_request = batch(
        "alpha",
        "new_series",
        &[(2, Value::float(1.0)), (2, Value::float(2.0))],
    );
    assert!(matches!(
        engine.ingest(conflicting_request),
        Err(EngineError::Conflict)
    ));
    assert_eq!(engine.sequence(), 1);
}

#[test]
fn indexes_are_tenant_scoped_and_missing_labels_equal_empty() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = open(&dir.path().join("data"), limits());
    for (tenant, value) in [("alpha", 1.0), ("beta", 2.0)] {
        let mut data = batch(tenant, "up", &[(1, Value::float(value))]);
        data.series[0].labels.push(label("job", "api"));
        engine.ingest(data).unwrap();
    }
    let mut empty = batch("alpha", "up", &[(2, Value::float(3.0))]);
    empty.series[0].labels.push(label("job", ""));
    engine.ingest(empty).unwrap();
    let query = |tenant: &str, matchers: &[Matcher]| {
        engine
            .select(
                tenant,
                matchers,
                Timestamp::milliseconds(0),
                Timestamp::milliseconds(3),
                10,
                10,
            )
            .unwrap()
    };
    let selected = query("alpha", &[Matcher::Equal("job".into(), "api".into())]);
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].points[0].value, Some(Value::float(1.0)));
    assert_eq!(
        query("alpha", &[Matcher::Equal("job".into(), "".into())]).len(),
        1
    );
    assert_eq!(
        query("alpha", &[Matcher::NotEqual("job".into(), "api".into())]).len(),
        1
    );
    assert!(query("alpha", &[Matcher::Equal("missing".into(), "x".into())]).is_empty());
    assert!(matches!(
        engine.accounting("unknown"),
        Err(EngineError::Tenant)
    ));
    assert!(matches!(
        engine.ingest(batch("unknown", "up", &[(1, Value::float(1.0))])),
        Err(EngineError::Tenant)
    ));
}

#[test]
fn point_series_memory_and_query_budgets_are_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        max_tenant_points: 2,
        max_total_points: 3,
        max_tenant_series: 1,
        max_total_series: 2,
        ..self::limits()
    };
    let mut engine = open(&dir.path().join("data"), limits);
    engine
        .ingest(batch(
            "alpha",
            "up",
            &[(1, Value::float(1.0)), (2, Value::float(2.0))],
        ))
        .unwrap();
    assert!(matches!(
        engine.ingest(batch("alpha", "up", &[(3, Value::float(3.0))])),
        Err(EngineError::Limit("points"))
    ));
    assert!(matches!(
        engine.ingest(batch("alpha", "other", &[(1, Value::float(3.0))])),
        Err(EngineError::Limit("series"))
    ));
    engine
        .ingest(batch("beta", "up", &[(1, Value::float(4.0))]))
        .unwrap();
    assert!(matches!(
        engine.ingest(batch("beta", "up", &[(2, Value::float(5.0))])),
        Err(EngineError::Limit("points"))
    ));
    assert_eq!(engine.sequence(), 2);
    assert!(matches!(
        engine.select(
            "alpha",
            &[],
            Timestamp::milliseconds(0),
            Timestamp::milliseconds(3),
            1,
            1
        ),
        Err(EngineError::Limit("query points"))
    ));
    assert!(matches!(
        engine.select(
            "alpha",
            &[],
            Timestamp::milliseconds(0),
            Timestamp::milliseconds(3),
            0,
            10
        ),
        Err(EngineError::Limit("query series"))
    ));
    let limits = Limits {
        max_tenant_state_bytes: 1_024,
        ..self::limits()
    };
    let mut bounded = open(&dir.path().join("small"), limits);
    assert!(matches!(
        bounded.ingest(batch(
            "alpha",
            "up",
            &[(1, Value::float(1.0)), (2, Value::float(1.0))]
        )),
        Err(EngineError::Limit("state bytes"))
    ));
    assert_eq!(bounded.sequence(), 0);
}

#[test]
fn checkpoint_retention_rebuild_indexes_and_prevent_resurrection() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let expected;
    let accounting;
    {
        let mut engine = open(&path, limits());
        for tenant in ["alpha", "beta"] {
            engine
                .ingest(batch(
                    tenant,
                    "old",
                    &[(-3_600_001, Value::float(1.0)), (-1, Value::float(2.0))],
                ))
                .unwrap();
            engine
                .ingest(batch(
                    tenant,
                    "kept",
                    &[(0, Value::Integer(1)), (3_600_000, Value::Integer(2))],
                ))
                .unwrap();
        }
        engine.checkpoint().unwrap();
        let generation = engine.generation();
        engine.retain_from(Timestamp::milliseconds(0)).unwrap();
        assert!(engine.generation() > generation);
        assert_eq!(engine.accounting("alpha").unwrap().series, 1);
        assert_eq!(engine.accounting("alpha").unwrap().points, 2);
        assert!(matches!(
            engine.ingest(batch("alpha", "old", &[(-1, Value::float(2.0))])),
            Err(EngineError::Invalid(_))
        ));
        engine
            .ingest(batch("alpha", "kept", &[(3_600_001, Value::Integer(3))]))
            .unwrap();
        expected = all(&engine, "alpha");
        accounting = engine.accounting("alpha").unwrap();
    }
    let mut engine = open(&path, limits());
    assert_eq!(engine.retention_floor(), Some(Timestamp::milliseconds(0)));
    assert_eq!(engine.accounting("alpha").unwrap(), accounting);
    assert_eq!(all(&engine, "alpha"), expected);
    assert!(
        engine
            .select(
                "alpha",
                &[Matcher::Equal("__name__".into(), "old".into())],
                Timestamp::milliseconds(i64::MIN),
                Timestamp::milliseconds(0),
                1,
                10
            )
            .unwrap()
            .is_empty()
    );
    engine
        .retain_from(Timestamp::milliseconds(i64::MAX))
        .unwrap();
    assert!(all(&engine, "alpha").is_empty());
    drop(engine);
    let engine = open(&path, limits());
    assert!(all(&engine, "alpha").is_empty());
    assert_eq!(engine.accounting("alpha").unwrap().state_bytes, 0);
    assert_eq!(
        engine.retention_floor(),
        Some(Timestamp::milliseconds(i64::MAX))
    );
}

#[test]
fn remote_write_preserves_staleness_and_rejects_unsupported_records() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = open(&dir.path().join("data"), limits());
    let series = TimeSeries {
        labels: vec![label("__name__", "up")],
        samples: vec![Sample {
            value: Some(f64::from_bits(STALE_NAN_BITS)),
            timestamp: -1,
        }],
        exemplars: vec![],
        histograms: vec![],
    };
    assert_eq!(
        engine
            .remote_write(
                "alpha",
                WriteRequest {
                    timeseries: vec![series.clone()],
                    metadata: vec![]
                }
            )
            .unwrap(),
        1
    );
    assert!(all(&engine, "alpha")[0].points[0].value.unwrap().is_stale());
    for histograms in [true, false] {
        let mut unsupported = series.clone();
        if histograms {
            unsupported.histograms.push(vec![1]);
        } else {
            unsupported.exemplars.push(vec![1]);
        }
        assert!(matches!(
            engine.remote_write(
                "alpha",
                WriteRequest {
                    timeseries: vec![unsupported],
                    metadata: vec![]
                }
            ),
            Err(EngineError::Invalid(_))
        ));
    }
    assert_eq!(engine.sequence(), 1);
}

#[test]
fn metadata_replacements_checkpoint_and_replay_keep_exact_accounting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let expected;
    {
        let mut engine = open(&path, limits());
        for help in ["a", "longer help", "x"] {
            let data = Batch {
                tenant: "alpha".into(),
                series: vec![],
                metadata: vec![MetricMetadata {
                    r#type: 2,
                    metric_family_name: "up".into(),
                    help: help.into(),
                    unit: "".into(),
                }],
            };
            engine.ingest(data).unwrap();
        }
        expected = engine.accounting("alpha").unwrap();
        assert_eq!(expected.metadata, 1);
        engine.checkpoint().unwrap();
    }
    let engine = open(&path, limits());
    assert_eq!(engine.accounting("alpha").unwrap(), expected);
    assert_eq!(engine.metadata("alpha").unwrap()[0].help, "x");
}

#[test]
fn malformed_points_labels_and_reconfigured_tenants_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let mut engine = open(&path, limits());
    for (timestamp, value) in [
        (None, Some(Value::Integer(1))),
        (Some(Timestamp::milliseconds(1)), None),
        (
            Some(Timestamp {
                millis: 1,
                sub_millis_ns: 1_000_000,
            }),
            Some(Value::Integer(1)),
        ),
    ] {
        let mut data = batch("alpha", "up", &[]);
        data.series[0].points.push(Point { timestamp, value });
        assert!(matches!(engine.ingest(data), Err(EngineError::Invalid(_))));
    }
    let mut data = batch("alpha", "up", &[(1, Value::Integer(1))]);
    data.series[0].labels.push(label("__name__", "up"));
    assert!(matches!(engine.ingest(data), Err(EngineError::Invalid(_))));
    engine
        .ingest(batch(
            "alpha",
            "up",
            &[(1, Value::Integer(1)), (2, Value::Integer(1))],
        ))
        .unwrap();
    drop(engine);
    assert!(Engine::open(&path, &["beta".into()], limits()).is_err());
    let limits = Limits {
        max_tenant_state_bytes: 1_024,
        ..self::limits()
    };
    assert!(Engine::open(&path, &["alpha".into()], limits).is_err());
}

#[test]
fn automatic_checkpoints_allow_more_than_a_wal_of_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let limits = Limits {
        max_batch_bytes: 1_024,
        max_wal_bytes: 2_048,
        ..self::limits()
    };
    let expected;
    {
        let mut engine = open(&path, limits.clone());
        for time in 0..100 {
            engine
                .ingest(batch("alpha", "up", &[(time, Value::Integer(time))]))
                .unwrap();
        }
        assert_eq!(engine.sequence(), 100);
        expected = all(&engine, "alpha");
    }
    let engine = open(&path, limits);
    assert_eq!(all(&engine, "alpha"), expected);
}

#[test]
fn latest_selection_keeps_stale_markers_and_charges_only_selected_points() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = open(&dir.path().join("data"), limits());
    engine
        .ingest(batch(
            "alpha",
            "up",
            &[
                (1, Value::Integer(1)),
                (2, Value::Integer(2)),
                (3, Value::FloatBits(STALE_NAN_BITS)),
                (4, Value::Integer(4)),
            ],
        ))
        .unwrap();
    let start = Timestamp::milliseconds(1);
    let end = Timestamp::milliseconds(3);
    assert!(matches!(
        engine.select("alpha", &[], start, end, 1, 1),
        Err(EngineError::Limit("query points"))
    ));
    // The latest real sample stays with the marker after it, for
    // `last_over_time`, which skips markers.
    assert!(matches!(
        engine.select_latest("alpha", &[], start, end, 1, 1),
        Err(EngineError::Limit("query points"))
    ));
    let result = engine
        .select_latest("alpha", &[], start, end, 1, 2)
        .unwrap();
    assert_eq!(
        result[0].points,
        vec![
            Point::new(Timestamp::milliseconds(2), Value::Integer(2)),
            Point::new(end, Value::FloatBits(STALE_NAN_BITS))
        ]
    );
    assert!(matches!(
        engine.select_latest("alpha", &[], start, end, 1, 0),
        Err(EngineError::Limit("query points"))
    ));
    assert!(matches!(
        engine.select_latest("alpha", &[], start, end, 0, 2),
        Err(EngineError::Limit("query series"))
    ));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]
    #[test]
    fn latest_selection_matches_last_stored_point_in_each_interval(
        values in prop::collection::btree_map(-1000i64..1000, any::<u64>(), 1..80),
        start in -1100i64..1100,
        width in 0i64..2200,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = open(&dir.path().join("data"), limits());
        let samples: Vec<_> = values.into_iter().map(|(time, bits)| (time, Value::FloatBits(bits))).collect();
        engine.ingest(batch("alpha", "value", &samples)).unwrap();
        let lower = Timestamp::milliseconds(start);
        let upper = Timestamp::milliseconds(start + width);
        let mut expected = engine.select("alpha", &[], lower, upper, 10, 100).unwrap();
        for row in &mut expected {
            row.points = row.points.last().cloned().into_iter().collect();
        }
        let latest = engine.select_latest("alpha", &[], lower, upper, 10, 1).unwrap();
        prop_assert_eq!(latest, expected);
        prop_assert!(engine.select_latest("beta", &[], lower, upper, 10, 1).unwrap().is_empty());
        let first = Timestamp::milliseconds(start + width / 2);
        let mut expected = engine.select("alpha", &[], lower, upper, 10, 100).unwrap();
        for row in &mut expected {
            let split = row.points.partition_point(|point| point.timestamp.unwrap() <= first);
            row.points.drain(..split.saturating_sub(1));
        }
        prop_assert_eq!(engine.select_instant_window("alpha", &[], lower, (first, upper), 10, 100).unwrap(), expected);
    }

    #[test]
    fn arbitrary_float_bits_extreme_timestamps_and_label_order_survive_checkpoints(bits in any::<u64>(), millis in any::<i64>(), reverse in any::<bool>()) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data");
        let mut data = batch("alpha", "value", &[(millis, Value::FloatBits(bits))]);
        data.series[0].labels.push(label("job", "api"));
        if reverse { data.series[0].labels.reverse(); }
        {
            let mut engine = open(&path, limits());
            engine.ingest(data.clone()).unwrap();
            engine.checkpoint().unwrap();
            prop_assert_eq!(engine.ingest(data.clone()).unwrap(), 0);
        }
        let mut engine = open(&path, limits());
        let stored = all(&engine, "alpha");
        prop_assert_eq!(stored[0].points[0].value, Some(Value::FloatBits(bits)));
        prop_assert_eq!(stored[0].points[0].timestamp, Some(Timestamp::milliseconds(millis)));
        prop_assert_eq!(engine.ingest(data).unwrap(), 0);
    }
}

/// `ARTEMIS_METRICS_TEST_STORAGE=tsdb` runs this suite against the TSDB.
fn limits() -> artemis_metrics::engine::Limits {
    let mut limits = artemis_metrics::engine::Limits::default();
    if std::env::var("ARTEMIS_METRICS_TEST_STORAGE").as_deref() == Ok("tsdb") {
        limits.storage = artemis_metrics::engine::StorageKind::Tsdb;
    }
    limits
}

fn tsdb() -> bool {
    std::env::var("ARTEMIS_METRICS_TEST_STORAGE").as_deref() == Ok("tsdb")
}

#[test]
fn tsdb_skips_only_out_of_order_samples_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let strict = Limits {
        storage: artemis_metrics::engine::StorageKind::Tsdb,
        ..Limits::default()
    };
    let mut engine = open(&dir.path().join("strict"), strict.clone());
    engine
        .ingest(batch("alpha", "up", &[(10_000, Value::float(1.0))]))
        .unwrap();
    let late = batch(
        "alpha",
        "up",
        &[(5_000, Value::float(2.0)), (20_000, Value::float(3.0))],
    );
    assert!(engine.ingest(late.clone()).is_err());
    let mut lenient = strict;
    lenient.skip_out_of_order = true;
    let mut engine = open(&dir.path().join("lenient"), lenient);
    engine
        .ingest(batch("alpha", "up", &[(10_000, Value::float(1.0))]))
        .unwrap();
    assert_eq!(engine.ingest(late).unwrap(), 1);
    let times: Vec<_> = all(&engine, "alpha")[0]
        .points
        .iter()
        .map(|p| p.timestamp.unwrap().millis)
        .collect();
    assert_eq!(times, vec![10_000, 20_000]);
}

#[test]
fn conflicting_metadata_in_one_batch_keeps_the_samples() {
    for storage in [
        artemis_metrics::engine::StorageKind::Journal,
        artemis_metrics::engine::StorageKind::Tsdb,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = open(
            &dir.path().join("data"),
            Limits {
                storage,
                ..Limits::default()
            },
        );
        let mut data = batch("alpha", "requests_total", &[(1_000, Value::float(1.0))]);
        for help in ["from one target", "from another"] {
            data.metadata.push(MetricMetadata {
                r#type: 1,
                metric_family_name: "requests_total".into(),
                help: help.into(),
                unit: String::new(),
            });
        }
        assert_eq!(engine.ingest(data).unwrap(), 1);
    }
}

#[test]
fn a_series_twice_in_one_remote_write_keeps_both_samples() {
    // A distributor batches consecutive records of one queue into one
    // request, so a series can appear twice, in time order.
    let dir = tempfile::tempdir().unwrap();
    let mut engine = open(
        &dir.path().join("data"),
        Limits {
            storage: artemis_metrics::engine::StorageKind::Tsdb,
            ..Limits::default()
        },
    );
    let series = |time: i64, value: f64| TimeSeries {
        labels: vec![Label {
            name: "__name__".into(),
            value: "up".into(),
        }],
        samples: vec![Sample {
            timestamp: time,
            value: Some(value),
        }],
        exemplars: vec![],
        histograms: vec![],
    };
    let written = engine
        .remote_write(
            "alpha",
            WriteRequest {
                timeseries: vec![series(1_000, 1.0), series(2_000, 2.0)],
                metadata: vec![],
            },
        )
        .unwrap();
    assert_eq!(written, 2);
    let times: Vec<_> = all(&engine, "alpha")[0]
        .points
        .iter()
        .map(|p| p.timestamp.unwrap().millis)
        .collect();
    assert_eq!(times, vec![1_000, 2_000]);
}
