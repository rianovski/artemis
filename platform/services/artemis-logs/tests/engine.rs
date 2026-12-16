use artemis_logs::{
    engine::{Engine, Error, Limits},
    model::{Event, HOUR_NS, Label, Stream, decode_json, decode_snappy},
    query::{Direction, Query},
};

fn label(name: &str, value: &str) -> Label {
    Label {
        name: name.into(),
        value: value.into(),
    }
}

fn stream(environment: &str, events: &[(u64, &str)]) -> Stream {
    Stream {
        labels: vec![label("environment", environment), label("app", "checkout")],
        events: events
            .iter()
            .map(|&(timestamp_ns, line)| Event {
                timestamp_ns,
                line: line.into(),
                metadata: vec![label("span_id", "0123456789abcdef"), label("level", "info")],
            })
            .collect(),
    }
}

fn tenants() -> Vec<String> {
    vec!["alpha".into(), "beta".into()]
}

#[test]
fn replay_retention_and_index_rebuild_preserve_tenant_scope_and_tie_order() {
    let directory = tempfile::tempdir().unwrap();
    let selector =
        Query::parse(r#"{app="checkout",environment=~"prod|stage"} |= "order" != "skip""#).unwrap();
    let start = HOUR_NS + 1;
    let tied = start + 3;
    let later = 2 * HOUR_NS + 2;
    let original = {
        let mut engine = Engine::open(
            &directory.path().join("data"),
            &tenants(),
            Limits::default(),
        )
        .unwrap();
        assert_eq!(
            engine
                .ingest(
                    "alpha",
                    vec![
                        stream(
                            "prod",
                            &[
                                (tied, "order alpha"),
                                (start, "old order"),
                                (tied, "order duplicate"),
                                (tied, "order duplicate")
                            ]
                        ),
                        stream("stage", &[(tied, "order stage"), (later, "order later")]),
                    ]
                )
                .unwrap(),
            6
        );
        engine
            .ingest("beta", vec![stream("prod", &[(tied, "order secret beta")])])
            .unwrap();
        let rows = engine
            .query("alpha", &selector, tied, later + 1, Direction::Forward, 100)
            .unwrap();
        let names: Vec<_> = rows.iter().map(|row| row.event.line.as_str()).collect();
        assert_eq!(
            names,
            [
                "order alpha",
                "order duplicate",
                "order duplicate",
                "order stage",
                "order later"
            ]
        );
        rows
    };
    {
        let mut engine = Engine::open(
            &directory.path().join("data"),
            &tenants(),
            Limits::default(),
        )
        .unwrap();
        assert_eq!(
            engine
                .query("alpha", &selector, tied, later + 1, Direction::Forward, 100)
                .unwrap(),
            original
        );
        engine.retain_from(tied).unwrap();
        let sequence = engine.sequence();
        assert!(
            engine
                .ingest("alpha", vec![stream("prod", &[(start, "late order")])])
                .is_err()
        );
        assert_eq!(engine.sequence(), sequence);
        assert_eq!(engine.accounting("alpha").unwrap().events, 5);
    }
    let limits = Limits {
        index_labels: vec!["environment".into()],
        ..Limits::default()
    };
    let engine = Engine::open(&directory.path().join("data"), &tenants(), limits).unwrap();
    assert_eq!(engine.retention_floor(), tied);
    assert_eq!(
        engine
            .query("alpha", &selector, 0, later + 1, Direction::Forward, 100)
            .unwrap(),
        original
    );
    let descending: Vec<_> = original.iter().rev().take(3).cloned().collect();
    assert_eq!(
        engine
            .query("alpha", &selector, 0, later + 1, Direction::Backward, 3)
            .unwrap(),
        descending
    );
    let discovery = Query::parse(r#"{app="checkout",environment=~"prod|stage"}"#).unwrap();
    assert_eq!(
        engine
            .series("alpha", Some(&discovery), later, later + 1)
            .unwrap()
            .len(),
        1
    );
    let beta = engine
        .query("beta", &selector, 0, later + 1, Direction::Backward, 100)
        .unwrap();
    assert_eq!(beta.len(), 1);
    assert_eq!(beta[0].event.line, "order secret beta");
}

#[test]
fn rejected_batch_does_not_mutate_journal_or_stream_indexes() {
    let directory = tempfile::tempdir().unwrap();
    let limits = Limits {
        max_tenant_streams: 1,
        ..Limits::default()
    };
    let mut engine = Engine::open(&directory.path().join("data"), &tenants(), limits).unwrap();
    assert!(matches!(
        engine.ingest(
            "alpha",
            vec![stream("prod", &[(1, "a")]), stream("stage", &[(2, "b")])]
        ),
        Err(Error::Limit(_))
    ));
    assert_eq!(engine.sequence(), 0);
    assert_eq!(engine.accounting("alpha").unwrap().streams, 0);
    assert!(engine.series("alpha", None, 0, 3).unwrap().is_empty());
    assert!(
        engine
            .ingest("wrong", vec![stream("prod", &[(1, "unknown")])])
            .is_err()
    );
    assert_eq!(
        engine
            .ingest("alpha", vec![stream("stage", &[(2, "b")])])
            .unwrap(),
        1
    );
    assert_eq!(engine.sequence(), 1);
}

#[test]
fn query_honors_anchored_label_regex_missing_labels_and_visit_budget() {
    let directory = tempfile::tempdir().unwrap();
    let limits = Limits {
        max_visited_events: 2,
        ..Limits::default()
    };
    let mut engine = Engine::open(&directory.path().join("data"), &tenants(), limits).unwrap();
    engine
        .ingest(
            "alpha",
            vec![
                stream("production", &[(10, "order success")]),
                stream(
                    "prod",
                    &[(11, "order error"), (12, "order ok"), (13, "order retry")],
                ),
            ],
        )
        .unwrap();
    let query =
        Query::parse(r#"{app="checkout",environment=~"prod",missing!="x"} |~ `order (ok|retry)`"#)
            .unwrap();
    let rows = engine
        .query("alpha", &query, 0, 20, Direction::Forward, 1)
        .unwrap();
    assert_eq!(rows[0].event.line, "order ok");
    assert!(matches!(
        engine.query("alpha", &query, 0, 20, Direction::Forward, 2),
        Err(Error::Limit("visited events"))
    ));
    assert!(Query::parse(r#"{environment=~".*"}"#).is_err());
    assert!(
        !Query::parse(r#"{app="checkout"} | json"#)
            .unwrap()
            .is_selector()
    );
    assert!(Query::parse(r#"{app="checkout"} | json | json"#).is_err());
}

#[test]
fn json_stage_preserves_pipeline_order_and_bounds_expansion() {
    let directory = tempfile::tempdir().unwrap();
    let mut engine = Engine::open(
        &directory.path().join("data"),
        &tenants(),
        Limits::default(),
    )
    .unwrap();
    let oversized = format!(r#"{{"value":"{}"}}"#, "x".repeat(4097));
    let body = r#"{"level":"warn","level":"error","app":"body","http":{"status":5.03e2},"array":[1],"empty":null}"#;
    engine
        .ingest(
            "alpha",
            vec![stream(
                "prod",
                &[(10, body), (11, "broken"), (12, &oversized)],
            )],
        )
        .unwrap();
    let lookup = |source| {
        let query = Query::parse(source).unwrap();
        engine
            .query("alpha", &query, 0, 20, Direction::Forward, 10)
            .unwrap()
    };
    let rows = lookup(
        r#"{app="checkout"} | json | level="info" | level_extracted="warn" | http_status="5.03e2" | app_extracted="body""#,
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].event.line, body);
    assert_eq!(
        rows[0].parsed,
        [
            label("app_extracted", "body"),
            label("http_status", "5.03e2"),
            label("level_extracted", "warn"),
        ]
    );
    assert!(lookup(r#"{app="checkout"} | level="warn" | json"#).is_empty());
    assert_eq!(
        lookup(r#"{app="checkout"} | json != "broken" | level_extracted="warn""#).len(),
        1
    );
    let errors = lookup(r#"{app="checkout"} | json | __error__="JSONParserErr""#);
    assert_eq!(
        errors
            .iter()
            .map(|row| row.event.timestamp_ns)
            .collect::<Vec<_>>(),
        [11, 12]
    );
}

#[test]
fn json_ingest_validates_duplicate_keys_timestamp_types_and_preserves_metadata() {
    let decoded = decode_json(br#"{"streams":[{"stream":{"env":"prod","app":"checkout"},"values":[["1794190000000000123","plain"],["1794190000000000124","structured",{"trace_id":"abc"}]]}]}"#).unwrap();
    assert_eq!(decoded[0].labels[0], label("app", "checkout"));
    assert_eq!(decoded[0].events[0].timestamp_ns, 1_794_190_000_000_000_123);
    assert!(decoded[0].events[0].metadata.is_empty());
    assert_eq!(
        decoded[0].events[1].metadata,
        vec![label("trace_id", "abc")]
    );
    for invalid in [
        br#"{"streams":[{"stream":{"app":"a","app":"b"},"values":[["1","line"]]}]}"#.as_slice(),
        br#"{"streams":[{"stream":{"app":"a"},"values":[[1,"line"]]}]}"#,
        br#"{"streams":[{"stream":{"app":"a"},"values":[["1","line",{"trace_id":"a","trace_id":"b"}]]}]}"#,
    ] {
        assert!(decode_json(invalid).is_err());
    }
}

#[test]
fn loki_wire_fields_decode_from_raw_snappy() {
    fn field(number: u8, value: &[u8]) -> Vec<u8> {
        assert!(value.len() < 128);
        [[number * 8 + 2, value.len() as u8].as_slice(), value].concat()
    }
    let timestamp = field(1, &[8, 7, 16, 13]);
    let line = field(2, b"wire entry");
    let trace = field(3, &[field(1, b"trace_id"), field(2, b"abc")].concat());
    let stream = [
        field(1, br#"{app="checkout"}"#),
        field(2, &[timestamp, line, trace].concat()),
    ]
    .concat();
    let payload = snap::raw::Encoder::new()
        .compress_vec(&field(1, &stream))
        .unwrap();
    let decoded = decode_snappy(&payload).unwrap();
    assert_eq!(decoded[0].labels, vec![label("app", "checkout")]);
    assert_eq!(decoded[0].events[0].timestamp_ns, 7_000_000_013);
    assert_eq!(
        decoded[0].events[0].metadata,
        vec![label("trace_id", "abc")]
    );
}

#[test]
fn global_tenant_partition_budget_is_released_by_durable_retention() {
    let directory = tempfile::tempdir().unwrap();
    let limits = Limits {
        max_tenant_partitions: 1,
        max_total_tenant_partitions: 1,
        ..Limits::default()
    };
    let path = directory.path().join("data");
    let mut engine = Engine::open(&path, &tenants(), limits.clone()).unwrap();
    engine
        .ingest("alpha", vec![stream("prod", &[(1, "first")])])
        .unwrap();
    assert!(matches!(
        engine.ingest("beta", vec![stream("prod", &[(1, "blocked")])]),
        Err(Error::Limit(_))
    ));
    engine.retain_from(HOUR_NS).unwrap();
    engine
        .ingest("beta", vec![stream("prod", &[(HOUR_NS + 1, "retained")])])
        .unwrap();
    drop(engine);
    let engine = Engine::open(&path, &tenants(), limits).unwrap();
    assert_eq!(engine.accounting("alpha").unwrap().events, 0);
    assert_eq!(engine.accounting("beta").unwrap().events, 1);
}

#[test]
fn drop_and_keep_remove_stream_labels_metadata_and_parsed_fields() {
    let directory = tempfile::tempdir().unwrap();
    let mut engine = Engine::open(
        &directory.path().join("data"),
        &tenants(),
        Limits::default(),
    )
    .unwrap();
    engine
        .ingest(
            "alpha",
            vec![stream(
                "prod",
                &[(10, "status=500 user=a"), (11, "{broken")],
            )],
        )
        .unwrap();
    let lookup = |source: &str| {
        let query = Query::parse(source).unwrap();
        engine
            .query("alpha", &query, 0, 20, Direction::Forward, 10)
            .unwrap()
    };
    // A removed stream label shows as a marker; later stages no longer see it.
    let rows = lookup(r#"{app="checkout"} |= "status" | logfmt | drop environment, user"#);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].parsed,
        [label("\0environment", ""), label("status", "500")]
    );
    assert!(lookup(r#"{app="checkout"} | drop environment | environment="prod""#).is_empty());
    // A matcher removes only a matching value.
    let rows =
        lookup(r#"{app="checkout"} |= "status" | logfmt | drop level="warn", status=~"5..""#);
    assert_eq!(rows[0].parsed, [label("user", "a")]);
    // keep removes every other label, metadata included.
    let rows = lookup(r#"{app="checkout"} |= "status" | logfmt | keep app, status, user="b""#);
    assert_eq!(
        rows[0].parsed,
        [
            label("\0environment", ""),
            label("\0level", ""),
            label("\0span_id", ""),
            label("status", "500"),
        ]
    );
    // Dropping __error__ keeps a line a parser failed on, without the error.
    let rows = lookup(r#"{app="checkout"} |= "broken" | json | drop __error__, __error_details__"#);
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0]
            .parsed
            .iter()
            .all(|label| !label.name.starts_with("__"))
    );
    for refused in [
        r#"{app="checkout"} | drop"#,
        r#"{app="checkout"} | keep a,"#,
        r#"{app="checkout"} | drop 1a"#,
    ] {
        assert!(Query::parse(refused).is_err(), "{refused}");
    }
}
