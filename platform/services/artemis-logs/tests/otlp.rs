use artemis_logs::{
    engine::{Engine, Limits},
    model::label_value,
    otlp::{KeyPattern, Mapping, Projection, project},
    query::{Direction, Query},
};
use opentelemetry_proto::tonic::{
    collector::logs::v1::ExportLogsServiceRequest,
    common::v1::{AnyValue, InstrumentationScope, KeyValue, KeyValueList, any_value::Value},
    logs::v1::{LogRecord, ResourceLogs, ScopeLogs},
    resource::v1::Resource,
};

fn attribute(key: &str, value: Value) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue { value: Some(value) }),
        ..Default::default()
    }
}

fn request() -> ExportLogsServiceRequest {
    ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes: vec![
                    attribute("service.name", Value::StringValue("checkout".into())),
                    attribute("customer.id", Value::StringValue("unique-customer".into())),
                ],
                ..Default::default()
            }),
            scope_logs: vec![ScopeLogs {
                scope: Some(InstrumentationScope {
                    name: "checkout.events".into(),
                    ..Default::default()
                }),
                log_records: vec![LogRecord {
                    observed_time_unix_nano: 1_794_190_000_000_000_123,
                    severity_number: 9,
                    severity_text: "INFO".into(),
                    trace_id: vec![0x12; 16],
                    span_id: vec![0xab; 8],
                    attributes: vec![
                        attribute("http.route", Value::StringValue("/orders".into())),
                        attribute("dictionary", Value::StringValueStrindex(7)),
                    ],
                    body: Some(AnyValue {
                        value: Some(Value::KvlistValue(KeyValueList {
                            values: vec![
                                attribute("order", Value::IntValue(i64::MAX)),
                                attribute("accepted", Value::BoolValue(true)),
                            ],
                        })),
                    }),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
}

#[test]
fn otlp_projection_and_checkpoint_preserve_structured_body_and_correlation_filter() {
    let projected = project(request(), 4, &Projection::default()).unwrap();
    assert_eq!(projected.ignored_dictionary_references, 1);
    assert_eq!(projected.streams[0].labels.len(), 1);
    assert_eq!(projected.streams[0].labels[0].name, "service_name");
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("data");
    let tenants = ["alpha".into(), "beta".into()];
    {
        let mut engine = Engine::open(&path, &tenants, Limits::default()).unwrap();
        engine.ingest("alpha", projected.streams).unwrap();
        engine.retain_from(1).unwrap();
    }
    let engine = Engine::open(&path, &tenants, Limits::default()).unwrap();
    let expression = format!(
        r#"{{service_name="checkout"}} | severity_text="INFO" | trace_id="{}""#,
        "12".repeat(16)
    );
    let query = Query::parse(&expression).unwrap();
    let rows = engine
        .query("alpha", &query, 0, i64::MAX as u64, Direction::Backward, 10)
        .unwrap();
    assert_eq!(rows.len(), 1);
    let record = &rows[0].event;
    assert_eq!(record.timestamp_ns, 1_794_190_000_000_000_123);
    assert_eq!(
        record.line,
        r#"{"accepted":true,"order":9223372036854775807}"#
    );
    assert_eq!(
        label_value(&record.metadata, "scope_name"),
        "checkout.events"
    );
    assert_eq!(
        label_value(&record.metadata, "resource_customer_id"),
        "unique-customer"
    );
    assert_eq!(label_value(&record.metadata, "span_id"), "ab".repeat(8));
    assert!(
        engine
            .query("beta", &query, 0, i64::MAX as u64, Direction::Backward, 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn projection_rejects_colliding_names_and_malformed_trace_context() {
    let mut batch = request();
    batch.resource_logs[0].scope_logs[0].log_records[0]
        .attributes
        .push(attribute(
            "http_route",
            Value::StringValue("ambiguous".into()),
        ));
    assert!(project(batch, 4, &Projection::default()).is_err());
    let mut batch = request();
    batch.resource_logs[0].scope_logs[0].log_records[0]
        .trace_id
        .clear();
    assert!(project(batch, 4, &Projection::default()).is_err());
    let policy = Projection {
        indexed_resource_attributes: vec!["service.name".into(), "service_name".into()],
        ..Default::default()
    };
    assert!(policy.validate().is_err());
}

#[test]
fn loki_mapping_names_metadata_as_loki_otlp_config_does() {
    let mut batch = request();
    let resource = batch.resource_logs[0].resource.as_mut().unwrap();
    resource.attributes.push(attribute(
        "cluster",
        Value::StringValue("demo-shop-dev".into()),
    ));
    let record = &mut batch.resource_logs[0].scope_logs[0].log_records[0];
    record.attributes.push(attribute(
        "loki.format",
        Value::StringValue("logfmt".into()),
    ));
    record
        .attributes
        .push(attribute("cluster", Value::StringValue("other".into())));
    let policy = Projection {
        indexed_resource_attributes: vec!["cluster".into(), "service_name".into()],
        mapping: Mapping::Loki,
        drop_log_attributes: Some(serde_json::from_str::<KeyPattern>(r#""loki\\..*""#).unwrap()),
    };
    policy.validate().unwrap();
    let projected = project(batch, 4, &policy).unwrap();
    let stream = &projected.streams[0];
    assert_eq!(label_value(&stream.labels, "cluster"), "demo-shop-dev");
    // A resource with service.name is never given a discovered service_name.
    assert!(projected.named.contains(&stream.labels));
    let metadata = &stream.events[0].metadata;
    // No resource_ prefix, Loki's observed-time key, and a log attribute named
    // like a stream label kept as <name>_extracted.
    assert_eq!(label_value(metadata, "customer_id"), "unique-customer");
    assert_eq!(label_value(metadata, "resource_customer_id"), "");
    assert_eq!(
        label_value(metadata, "observed_timestamp"),
        "1794190000000000123"
    );
    assert_eq!(label_value(metadata, "cluster_extracted"), "other");
    assert_eq!(label_value(metadata, "loki_format"), "");
    assert_eq!(label_value(metadata, "http_route"), "/orders");
}

#[test]
fn loki_mapping_drops_service_name_without_service_dot_name() {
    // The Artemis Sensor's VM file logs: service_name from the file, no
    // service.name. Loki drops it and discovers a name (unknown_service).
    let mut batch = request();
    batch.resource_logs[0].resource.as_mut().unwrap().attributes = vec![
        attribute("service_name", Value::StringValue("syslog".into())),
        attribute("source", Value::StringValue("file".into())),
    ];
    let policy = Projection {
        indexed_resource_attributes: vec!["service_name".into(), "source".into()],
        mapping: Mapping::Loki,
        drop_log_attributes: None,
    };
    let projected = project(batch, 4, &policy).unwrap();
    let stream = &projected.streams[0];
    assert_eq!(label_value(&stream.labels, "source"), "file");
    assert_eq!(label_value(&stream.labels, "service_name"), "");
    assert_eq!(label_value(&stream.events[0].metadata, "service_name"), "");
    assert!(projected.named.is_empty());
}
