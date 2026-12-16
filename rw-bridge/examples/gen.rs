// Writes a remote write 2.0 body shaped like an agent's (≈4 MiB uncompressed).
use prost::Message;
#[derive(Clone, PartialEq, Message)]
struct S {
    #[prost(double, tag = "1")]
    v: f64,
    #[prost(int64, tag = "2")]
    t: i64,
}
#[derive(Clone, PartialEq, Message)]
struct T {
    #[prost(uint32, repeated, tag = "1")]
    l: Vec<u32>,
    #[prost(message, repeated, tag = "2")]
    s: Vec<S>,
}
#[derive(Clone, PartialEq, Message)]
struct R {
    #[prost(string, repeated, tag = "4")]
    sym: Vec<String>,
    #[prost(message, repeated, tag = "5")]
    ts: Vec<T>,
}
fn main() {
    let mut sym = vec![String::new()];
    let mut idx = std::collections::HashMap::new();
    let mut r = |s: String, sym: &mut Vec<String>| {
        *idx.entry(s.clone()).or_insert_with(|| {
            sym.push(s);
            (sym.len() - 1) as u32
        })
    };
    let mut ts = Vec::new();
    for i in 0..60000u32 {
        let mut l = Vec::new();
        for (k, v) in [
            (
                "__name__".to_string(),
                format!("kube_pod_status_phase_{}", i % 40),
            ),
            ("cluster".into(), "demo-shop-dev".into()),
            ("namespace".into(), format!("ns-{}", i % 50)),
            ("pod".into(), format!("pod-{}", i % 4000)),
            ("uid".into(), format!("uid-{}", i % 4000)),
            ("phase".into(), format!("p{}", i % 5)),
            ("job".into(), "unified-agent".into()),
            ("instance".into(), "127.0.0.1:19091".into()),
            ("collector_hub".into(), "artemis-hub".into()),
            ("exported_job".into(), "artemis-sensor".into()),
            ("exported_instance".into(), format!("node-{}", i % 30)),
            ("otel_scope_name".into(), "artemis".into()),
            ("service_name".into(), "artemis-sensor".into()),
            ("node".into(), format!("aks-node-{}", i % 30)),
        ] {
            l.push(r(k, &mut sym));
            l.push(r(v, &mut sym));
        }
        ts.push(T {
            l,
            s: vec![S {
                v: 1.0,
                t: 1793755000000,
            }],
        });
    }
    let body = R { sym, ts }.encode_to_vec();
    eprintln!("uncompressed {} bytes", body.len());
    std::fs::write(
        std::env::args().nth(1).unwrap(),
        snap::raw::Encoder::new().compress_vec(&body).unwrap(),
    )
    .unwrap();
}
