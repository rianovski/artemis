use artemis_traces::{
    engine::{Engine, Error, Filter, IndexPolicy, Limits},
    model,
};
use opentelemetry_proto::tonic::{
    collector::trace::v1::ExportTraceServiceRequest,
    common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value},
    resource::v1::Resource,
    trace::v1::{ResourceSpans, ScopeSpans, Span, Status, span},
};
use proptest::prelude::*;
use prost::Message;

fn attribute(key: &str, value: any_value::Value) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue { value: Some(value) }),
        ..Default::default()
    }
}
fn text(key: &str, value: &str) -> KeyValue {
    attribute(key, any_value::Value::StringValue(value.into()))
}
fn span(trace: u8, id: u8, start: u64) -> Span {
    Span {
        trace_id: vec![trace; 16],
        span_id: vec![id; 8],
        name: format!("operation-{id}"),
        start_time_unix_nano: start,
        end_time_unix_nano: start + 10,
        flags: 0x8000_0301,
        ..Default::default()
    }
}
fn batch(service: &str, spans: Vec<Span>) -> ExportTraceServiceRequest {
    ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: vec![
                    text("service.name", service),
                    text("deployment.environment.name", "test"),
                ],
                ..Default::default()
            }),
            schema_url: "https://opentelemetry.io/schemas/1.30.0".into(),
            scope_spans: vec![ScopeSpans {
                scope: Some(InstrumentationScope {
                    name: "test.scope".into(),
                    version: "1.0".into(),
                    attributes: vec![text("scope.identity", "original")],
                    ..Default::default()
                }),
                schema_url: "https://opentelemetry.io/schemas/1.29.0".into(),
                spans,
            }],
        }],
    }
}
fn open(path: &std::path::Path, limits: Limits, indexes: IndexPolicy, sampling: u32) -> Engine {
    Engine::open(
        path,
        &["alpha".into(), "beta".into()],
        limits,
        indexes,
        sampling,
    )
    .unwrap()
}
fn canonical(request: ExportTraceServiceRequest) -> Vec<u8> {
    model::pack(&model::normalize(request).unwrap().entries).encode_to_vec()
}

#[test]
fn durable_records_preserve_ids_context_links_events_flags_exact_values_and_nanoseconds() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let mut entry = span(1, 2, 1_234_567_891);
    entry.attributes = vec![
        attribute("negative-zero", any_value::Value::DoubleValue(-0.0)),
        attribute("large", any_value::Value::IntValue(i64::MAX)),
    ];
    entry.events = vec![span::Event {
        time_unix_nano: entry.start_time_unix_nano + 1,
        name: "event".into(),
        attributes: vec![text("event.key", "event.value")],
        dropped_attributes_count: 2,
    }];
    entry.links = vec![span::Link {
        trace_id: vec![2; 16],
        span_id: vec![3; 8],
        trace_state: "vendor=opaque".into(),
        attributes: vec![text("link.key", "link.value")],
        flags: 0x8000_0301,
        ..Default::default()
    }];
    let request = batch("api", vec![entry]);
    let expected = canonical(request.clone());
    let before;
    {
        let mut engine = open(&path, Limits::default(), IndexPolicy::default(), 1_000_000);
        assert_eq!(
            engine.ingest("alpha", request.clone()).unwrap().persisted,
            1
        );
        before = engine.accounting("alpha").unwrap();
        assert!(engine.trace("beta", [1; 16]).unwrap().is_none());
        assert_eq!(
            engine
                .trace("alpha", [1; 16])
                .unwrap()
                .unwrap()
                .encode_to_vec(),
            expected
        );
    }
    let mut engine = open(&path, Limits::default(), IndexPolicy::default(), 1_000_000);
    assert_eq!(engine.accounting("alpha").unwrap(), before);
    let seq = engine.sequence();
    assert_eq!(engine.ingest("alpha", request).unwrap().duplicates, 1);
    assert_eq!(engine.sequence(), seq);
    engine.checkpoint().unwrap();
    drop(engine);
    let engine = open(&path, Limits::default(), IndexPolicy::default(), 1_000_000);
    assert_eq!(
        engine
            .trace("alpha", [1; 16])
            .unwrap()
            .unwrap()
            .encode_to_vec(),
        expected
    );
    assert_eq!(engine.accounting("alpha").unwrap(), before);
}

#[test]
fn batch_conflict_duplicates_invalid_data_and_capacity_are_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = open(
        &dir.path().join("data"),
        Limits {
            max_tenant_spans: 2,
            ..Limits::default()
        },
        IndexPolicy::default(),
        1_000_000,
    );
    let original = span(1, 1, 100);
    engine
        .ingest("alpha", batch("api", vec![original.clone()]))
        .unwrap();
    let seq = engine.sequence();
    let mut conflict = original.clone();
    conflict.name = "conflict".into();
    // A conflicting span is dropped alone; the rest of its batch is kept
    // and the first stored version stays.
    let outcome = engine
        .ingest("alpha", batch("api", vec![span(2, 2, 200), conflict]))
        .unwrap();
    assert_eq!(outcome.conflicts, 1);
    assert_eq!(outcome.persisted, 1);
    assert!(engine.trace("alpha", [2; 16]).unwrap().is_some());
    let kept = engine.trace("alpha", [1; 16]).unwrap().unwrap();
    assert!(format!("{kept:?}").contains(&format!("{:?}", original.name)));
    assert!(!format!("{kept:?}").contains("\"conflict\""));
    assert!(engine.sequence() > seq);
    let seq = engine.sequence();
    let mut invalid = span(2, 2, 200);
    invalid.trace_id = vec![0; 16];
    assert!(
        engine
            .ingest("alpha", batch("api", vec![span(3, 3, 300), invalid]))
            .is_err()
    );
    assert_eq!(engine.sequence(), seq);
    assert!(matches!(
        engine.ingest(
            "alpha",
            batch("api", vec![span(2, 2, 200), span(3, 3, 300)])
        ),
        Err(Error::Limit(_))
    ));
    assert_eq!(engine.sequence(), seq);
    let result = engine
        .ingest(
            "alpha",
            batch("api", vec![original.clone(), original, span(2, 2, 200)]),
        )
        .unwrap();
    assert_eq!((result.persisted, result.duplicates), (0, 3));
    assert_eq!(engine.accounting("alpha").unwrap().spans, 2);
    assert_eq!(
        engine
            .ingest("beta", batch("api", vec![span(1, 1, 100)]))
            .unwrap()
            .persisted,
        1
    );
}

#[test]
fn configured_indexes_and_fallback_scans_agree_and_rebuild_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let mut engine = open(&path, Limits::default(), IndexPolicy::default(), 1_000_000);
    for number in 1..=6 {
        let mut entry = span(number, 1, number as u64 * 100);
        entry
            .attributes
            .push(text("route", if number % 2 == 0 { "even" } else { "odd" }));
        engine
            .ingest(
                "alpha",
                batch(if number < 4 { "api" } else { "worker" }, vec![entry]),
            )
            .unwrap();
    }
    let filters = vec![
        Filter::new(
            artemis_traces::engine::Scope::Resource,
            "service.name",
            artemis_traces::engine::Operator::Equal,
            artemis_traces::engine::TagValue::String("api".into()),
        ),
        Filter::new(
            artemis_traces::engine::Scope::Span,
            "route",
            artemis_traces::engine::Operator::Equal,
            artemis_traces::engine::TagValue::String("even".into()),
        ),
    ];
    let expected = engine.search("alpha", &filters, 0, u64::MAX, 100).unwrap();
    assert_eq!(expected, vec![[2; 16]]);
    assert!(
        engine
            .search("beta", &filters, 0, u64::MAX, 100)
            .unwrap()
            .is_empty()
    );
    drop(engine);
    let engine = open(
        &path,
        Limits::default(),
        IndexPolicy {
            resource_attributes: vec![],
            span_attributes: vec!["route".into()],
        },
        1_000_000,
    );
    assert_eq!(
        engine.search("alpha", &filters, 0, u64::MAX, 100).unwrap(),
        expected
    );
    assert!(
        engine
            .search("alpha", &filters, 400, u64::MAX, 100)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn retention_publishes_floor_before_pruning_and_blocks_late_reinsertion() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let mut engine = open(&path, Limits::default(), IndexPolicy::default(), 1_000_000);
    engine
        .ingest(
            "alpha",
            batch("api", vec![span(1, 1, 100), span(2, 1, 200)]),
        )
        .unwrap();
    engine.retain_from(150).unwrap();
    assert!(engine.trace("alpha", [1; 16]).unwrap().is_none());
    assert_eq!(engine.accounting("alpha").unwrap().spans, 1);
    drop(engine);
    let mut engine = open(&path, Limits::default(), IndexPolicy::default(), 1_000_000);
    assert_eq!(engine.retention_floor(), 150);
    assert!(
        engine
            .ingest("alpha", batch("api", vec![span(1, 1, 100)]))
            .is_err()
    );
    assert!(engine.retain_from(149).is_err());
    assert!(engine.trace("alpha", [2; 16]).unwrap().is_some());
}

#[test]
fn sampling_is_trace_consistent_persisted_data_is_not_resampled_and_validation_precedes_sampling() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let mut engine = open(&path, Limits::default(), IndexPolicy::default(), 500_000);
    let mut retained = 0;
    for trace in 1..=64 {
        let result = engine
            .ingest(
                "alpha",
                batch("api", vec![span(trace, 1, 100), span(trace, 2, 200)]),
            )
            .unwrap();
        assert!(result.persisted == 0 || result.persisted == 2);
        assert_eq!(result.persisted + result.sampled_out, 2);
        retained += result.persisted;
    }
    assert!(retained > 0 && retained < 128);
    drop(engine);
    let mut engine = open(&path, Limits::default(), IndexPolicy::default(), 0);
    assert_eq!(engine.accounting("alpha").unwrap().spans, retained);
    let mut invalid = span(1, 1, 100);
    invalid.end_time_unix_nano = 1;
    assert!(engine.ingest("alpha", batch("api", vec![invalid])).is_err());
    assert_eq!(
        engine
            .ingest("alpha", batch("api", vec![span(65, 1, 100)]))
            .unwrap()
            .sampled_out,
        1
    );
}

#[test]
fn service_graph_pairs_only_retained_client_server_spans_in_the_same_tenant() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let mut engine = open(&path, Limits::default(), IndexPolicy::default(), 1_000_000);
    let mut client = span(1, 1, 100);
    client.kind = 3;
    let mut server = span(1, 2, 120);
    server.kind = 2;
    server.parent_span_id = vec![1; 8];
    server.status = Some(Status {
        code: 2,
        message: "failure".into(),
    });
    engine
        .ingest("alpha", batch("client", vec![client.clone()]))
        .unwrap();
    engine
        .ingest("beta", batch("server", vec![server.clone()]))
        .unwrap();
    assert!(engine.service_graph("alpha").unwrap().is_empty());
    assert!(engine.service_graph("beta").unwrap().is_empty());
    engine
        .ingest("alpha", batch("server", vec![server.clone()]))
        .unwrap();
    let edges = engine.service_graph("alpha").unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!((&*edges[0].client, &*edges[0].server), ("client", "server"));
    assert_eq!(
        (
            edges[0].retained_requests,
            edges[0].retained_errors,
            edges[0].retained_duration_ns
        ),
        (1, 1, 10)
    );
    engine
        .ingest("alpha", batch("server", vec![server]))
        .unwrap();
    assert_eq!(engine.service_graph("alpha").unwrap(), edges);
    engine.retain_from(115).unwrap();
    assert!(engine.service_graph("alpha").unwrap().is_empty());
}

#[test]
fn profile_dictionary_references_are_nonfatal_and_canonical_accounting_survives_replay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let mut entry = span(1, 1, 100);
    entry.attributes.push(KeyValue {
        key: String::new(),
        key_strindex: 42,
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValueStrindex(7)),
        }),
    });
    entry
        .attributes
        .push(attribute("empty", any_value::Value::StringValueStrindex(9)));
    let mut engine = open(&path, Limits::default(), IndexPolicy::default(), 1_000_000);
    let result = engine.ingest("alpha", batch("api", vec![entry])).unwrap();
    assert!(result.ignored_profile_references > 0);
    let accounted = engine.accounting("alpha").unwrap();
    drop(engine);
    let engine = open(&path, Limits::default(), IndexPolicy::default(), 1_000_000);
    assert_eq!(engine.accounting("alpha").unwrap(), accounted);
    let trace = engine.trace("alpha", [1; 16]).unwrap().unwrap();
    assert_eq!(
        trace.resource_spans[0].scope_spans[0].spans[0]
            .attributes
            .len(),
        1
    );
}

#[test]
fn long_string_attributes_and_status_messages_are_cut_like_tempo_not_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let mut entry = span(1, 1, 100);
    // 4095 ASCII bytes then a 2-byte character: the cut lands mid-character.
    let long = format!("{}é{}", "a".repeat(4095), "b".repeat(5000));
    entry.attributes.push(text("db.statement", &long));
    entry.status = Some(Status {
        message: "x".repeat(9000),
        ..Default::default()
    });
    let mut engine = open(&path, Limits::default(), IndexPolicy::default(), 1_000_000);
    let result = engine.ingest("alpha", batch("api", vec![entry])).unwrap();
    assert_eq!(result.persisted, 1);
    assert_eq!(result.truncated_values, 2);
    drop(engine);
    let engine = open(&path, Limits::default(), IndexPolicy::default(), 1_000_000);
    let trace = engine.trace("alpha", [1; 16]).unwrap().unwrap();
    let stored = &trace.resource_spans[0].scope_spans[0].spans[0];
    let value = stored
        .attributes
        .iter()
        .find(|kv| kv.key == "db.statement")
        .and_then(|kv| kv.value.as_ref())
        .and_then(|v| v.value.as_ref());
    assert_eq!(
        value,
        Some(&any_value::Value::StringValue("a".repeat(4095)))
    );
    assert_eq!(stored.status.as_ref().unwrap().message.len(), 4096);
}

#[test]
fn a_checkpoint_packed_past_one_request_reopens() {
    // A checkpoint packs records up to max_batch_bytes (16 MiB at the hub),
    // past what one request may carry (256 resources, 2 MiB). The M2 traces
    // store crash-looped on "invalid stored spans" after such a checkpoint.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let limits = Limits {
        max_batch_bytes: 16_777_216,
        max_wal_bytes: 67_108_864,
        ..Limits::default()
    };
    let mut engine = open(&path, limits.clone(), IndexPolicy::default(), 1_000_000);
    for service in 0..300u32 {
        let mut entry = span(1, 1, 100);
        entry.trace_id = [service.to_be_bytes().as_slice(), &[7; 12]].concat();
        let result = engine
            .ingest("alpha", batch(&format!("svc-{service}"), vec![entry]))
            .unwrap();
        assert_eq!(result.persisted, 1);
    }
    engine.checkpoint().unwrap();
    drop(engine);
    let engine = open(&path, limits, IndexPolicy::default(), 1_000_000);
    for service in [0u32, 150, 299] {
        let trace: [u8; 16] = [service.to_be_bytes().as_slice(), &[7; 12]]
            .concat()
            .try_into()
            .unwrap();
        assert!(
            engine.trace("alpha", trace).unwrap().is_some(),
            "svc-{service}"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]
    #[test]
    fn arbitrary_attribute_float_bits_survive_compressed_checkpoint_and_retry(bits in any::<u64>(),stamp in 1u64..u64::MAX-10){
        let dir=tempfile::tempdir().unwrap();let path=dir.path().join("data");
        let mut entry=span(1,1,stamp);entry.attributes.push(attribute("bits",any_value::Value::DoubleValue(f64::from_bits(bits))));
        let request=batch("api",vec![entry]);let expected=canonical(request.clone());
        let mut engine=open(&path,Limits::default(),IndexPolicy::default(),1_000_000);
        prop_assert_eq!(engine.ingest("alpha",request.clone()).unwrap().persisted,1);
        engine.checkpoint().unwrap();drop(engine);
        let mut engine=open(&path,Limits::default(),IndexPolicy::default(),1_000_000);
        prop_assert_eq!(engine.trace("alpha",[1;16]).unwrap().unwrap().encode_to_vec(),expected);
        prop_assert_eq!(engine.ingest("alpha",request).unwrap().duplicates,1);
    }
}

/// Hub-shaped writes: 150 spans of ~20 attributes a request, the hub's
/// limits and indexes. Run with `--ignored --nocapture` to see where the
/// time under the engine lock goes.
#[test]
#[ignore]
fn bench_hub_shaped_ingest() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        max_batch_bytes: 16_777_216,
        max_tenant_spans: 100_000,
        max_total_spans: 200_000,
        max_query_spans: 20_000_000,
        max_tenant_bytes: 134_217_728,
        max_total_bytes: 268_435_456,
        max_wal_bytes: 268_435_456,
        seal_bytes: 134_217_728,
        seal_idle_secs: 30,
        ..Default::default()
    };
    let indexes = IndexPolicy {
        resource_attributes: [
            "service.name",
            "k8s.cluster.name",
            "artemis.project",
            "deployment.environment.name",
            "service.version",
            "telemetry.sdk.language",
            "k8s.pod.name",
        ]
        .map(String::from)
        .to_vec(),
        span_attributes: [
            "http.route",
            "http.response.status_code",
            "server.address",
            "server.port",
            "db.system",
            "db.system.name",
            "db.operation.name",
            "network.peer.address",
            "artemis.http.host",
            "url.path",
            "client.address",
            "rpc.system",
            "messaging.system",
            "http.method",
            "http.status_code",
            "db.namespace",
        ]
        .map(String::from)
        .to_vec(),
    };
    let mut engine = open(&dir.path().join("data"), limits, indexes, 1_000_000);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    let make = |n: u64| {
        let spans = (0..150u64)
            .map(|i| {
                let mut s = span(0, 0, now - 1_000_000_000 + n * 1000 + i);
                s.trace_id = [n.to_be_bytes(), (i / 10).to_be_bytes()].concat();
                s.span_id = (n * 1000 + i + 1).to_be_bytes().to_vec();
                s.parent_span_id = (n * 1000 + i.max(1)).to_be_bytes().to_vec();
                s.kind = if i % 2 == 0 { 2 } else { 3 };
                s.end_time_unix_nano = s.start_time_unix_nano + 5_000_000;
                s.attributes = vec![
                    text("http.route", &format!("/api/v1/items/{}", i % 30)),
                    text("http.method", "GET"),
                    attribute("http.response.status_code", any_value::Value::IntValue(200)),
                    text("server.address", "svc.namespace.svc.cluster.local"),
                    attribute("server.port", any_value::Value::IntValue(8080)),
                    text("url.path", &format!("/api/v1/items/{}/detail", n % 500)),
                    text("client.address", "10.42.3.17"),
                    text("db.system", "postgresql"),
                    text(
                        "db.query.text",
                        "select * from items where id = $1 and owner = $2",
                    ),
                    text("network.peer.address", "10.43.0.10"),
                    text(
                        "user_agent.original",
                        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36",
                    ),
                    text("thread.name", "http-nio-8080-exec-7"),
                    text("code.function", "com.example.items.ItemController.detail"),
                ];
                s
            })
            .collect();
        let mut request = batch(&format!("service-{}", n % 40), spans);
        let resource = request.resource_spans[0].resource.as_mut().unwrap();
        for (k, v) in [
            ("k8s.cluster.name", "demo-shop-sit"),
            ("artemis.project", "demo-shop"),
            ("service.version", "1.4.2"),
            ("telemetry.sdk.language", "java"),
            ("k8s.pod.name", "items-7c9d8f6b5-x2k4p"),
            ("k8s.namespace.name", "demo-shop"),
            ("host.name", "worker-03"),
            ("process.runtime.name", "OpenJDK Runtime Environment"),
        ] {
            resource.attributes.push(text(k, v));
        }
        request
    };
    let requests: Vec<_> = (1..=3000).map(make).collect();
    let started = std::time::Instant::now();
    for request in requests.iter().take(300).cloned() {
        model::normalize(request).unwrap();
    }
    let normalize = started.elapsed() / 300;
    let mut worst = std::time::Duration::ZERO;
    let started = std::time::Instant::now();
    for request in requests {
        let one = std::time::Instant::now();
        engine.ingest("alpha", request).unwrap();
        worst = worst.max(one.elapsed());
    }
    let total = started.elapsed();
    eprintln!(
        "normalize {normalize:?}/request, ingest {:?}/request, worst {worst:?}, {:.0} spans/s",
        total / 3000,
        3000.0 * 150.0 / total.as_secs_f64()
    );
    let one = std::time::Instant::now();
    let reader = engine.snapshot("alpha", (0, u64::MAX), None).unwrap();
    eprintln!("search snapshot under the lock {:?}", one.elapsed());
    drop(reader);
}
