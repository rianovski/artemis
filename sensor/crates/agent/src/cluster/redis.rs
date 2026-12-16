//! Redis with redis_exporter's metrics (v1.x, as embedded in Alloy):
//! INFO ALL, command stats and latency percentiles, LATENCY HISTOGRAM,
//! keyspace, slowlog and a few CONFIG values, over a small RESP2 client.
//! Labels: db_instance, db_system="redis", namespace, component="dbm".

use crate::model::{Hist, Labels, Out, Summ};
use serde::Deserialize;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Deserialize, Clone)]
pub struct Instance {
    pub instance: String,
    pub address: String,
    #[serde(default)]
    pub namespace: String,
    /// Environment variable holding the password, if the server needs one.
    #[serde(default)]
    pub password_env: String,
    /// Connect over TLS, the server's certificate and host name verified
    /// (managed Redis: Azure Cache on 6380, ElastiCache in transit).
    #[serde(default)]
    pub tls: bool,
    /// Environment variable holding the CA bundle (PEM) for `tls`; empty
    /// means the public roots.
    #[serde(default)]
    pub ca_env: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Resp {
    Simple(String),
    Error(String),
    Int(i64),
    Bulk(Option<String>),
    Array(Vec<Resp>),
}

impl Resp {
    fn text(&self) -> String {
        match self {
            Resp::Simple(s) | Resp::Error(s) => s.clone(),
            Resp::Bulk(Some(s)) => s.clone(),
            Resp::Int(i) => i.to_string(),
            _ => String::new(),
        }
    }
}

fn read_resp(r: &mut impl BufRead) -> Result<Resp, String> {
    let mut line = String::new();
    r.read_line(&mut line).map_err(|e| e.to_string())?;
    let line = line.trim_end_matches(['\r', '\n']);
    let (kind, rest) = line.split_at(1.min(line.len()));
    Ok(match kind {
        "+" => Resp::Simple(rest.to_string()),
        "-" => Resp::Error(rest.to_string()),
        ":" => Resp::Int(rest.parse().map_err(|_| "bad integer")?),
        "$" => {
            let n: i64 = rest.parse().map_err(|_| "bad length")?;
            if n < 0 {
                Resp::Bulk(None)
            } else {
                let mut buf = vec![0u8; n as usize + 2];
                std::io::Read::read_exact(r, &mut buf).map_err(|e| e.to_string())?;
                buf.truncate(n as usize);
                Resp::Bulk(Some(String::from_utf8_lossy(&buf).into_owned()))
            }
        }
        "*" => {
            let n: i64 = rest.parse().map_err(|_| "bad length")?;
            let mut items = Vec::new();
            for _ in 0..n.max(0) {
                items.push(read_resp(r)?);
            }
            Resp::Array(items)
        }
        _ => return Err(format!("unexpected reply {line:?}")),
    })
}

trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

struct Client {
    r: BufReader<Box<dyn Stream>>,
}

impl Client {
    fn connect(inst: &Instance) -> Result<Client, String> {
        let addr = inst
            .address
            .to_socket_addrs()
            .map_err(|e| e.to_string())?
            .next()
            .ok_or("no address")?;
        let s =
            TcpStream::connect_timeout(&addr, Duration::from_secs(5)).map_err(|e| e.to_string())?;
        s.set_read_timeout(Some(Duration::from_secs(10))).ok();
        s.set_write_timeout(Some(Duration::from_secs(10))).ok();
        let stream: Box<dyn Stream> = if inst.tls {
            let host = inst
                .address
                .rsplit_once(':')
                .map_or(inst.address.as_str(), |(h, _)| h);
            let name =
                rustls::pki_types::ServerName::try_from(host.trim_matches(['[', ']']).to_string())
                    .map_err(|e| e.to_string())?;
            let config = Arc::new(super::dbtls::client_config(&inst.ca_env)?);
            let conn = rustls::ClientConnection::new(config, name).map_err(|e| e.to_string())?;
            Box::new(rustls::StreamOwned::new(conn, s))
        } else {
            Box::new(s)
        };
        Ok(Client {
            r: BufReader::new(stream),
        })
    }

    fn call(&mut self, args: &[&str]) -> Result<Resp, String> {
        let mut msg = format!("*{}\r\n", args.len());
        for a in args {
            msg.push_str(&format!("${}\r\n{a}\r\n", a.len()));
        }
        let w = self.r.get_mut();
        w.write_all(msg.as_bytes()).map_err(|e| e.to_string())?;
        w.flush().map_err(|e| e.to_string())?;
        read_resp(&mut self.r)
    }
}

/// INFO field → (metric, scale). Counters keep redis_exporter's `_total` names.
const INFO: &[(&str, &str, f64)] = &[
    (
        "acl_access_denied_auth",
        "acl_access_denied_auth_total",
        1.0,
    ),
    (
        "acl_access_denied_channel",
        "acl_access_denied_channel_total",
        1.0,
    ),
    ("acl_access_denied_cmd", "acl_access_denied_cmd_total", 1.0),
    ("acl_access_denied_key", "acl_access_denied_key_total", 1.0),
    ("active_defrag_running", "active_defrag_running", 1.0),
    ("allocator_active", "allocator_active_bytes", 1.0),
    ("allocator_allocated", "allocator_allocated_bytes", 1.0),
    ("allocator_frag_bytes", "allocator_frag_bytes", 1.0),
    ("allocator_frag_ratio", "allocator_frag_ratio", 1.0),
    ("allocator_muzzy", "allocator_muzzy_bytes", 1.0),
    ("allocator_resident", "allocator_resident_bytes", 1.0),
    ("allocator_rss_bytes", "allocator_rss_bytes", 1.0),
    ("allocator_rss_ratio", "allocator_rss_ratio", 1.0),
    (
        "aof_current_rewrite_time_sec",
        "aof_current_rewrite_duration_sec",
        1.0,
    ),
    ("aof_enabled", "aof_enabled", 1.0),
    ("aof_last_cow_size", "aof_last_cow_size_bytes", 1.0),
    (
        "aof_last_rewrite_time_sec",
        "aof_last_rewrite_duration_sec",
        1.0,
    ),
    ("aof_rewrite_in_progress", "aof_rewrite_in_progress", 1.0),
    ("aof_rewrite_scheduled", "aof_rewrite_scheduled", 1.0),
    ("async_loading", "async_loading", 1.0),
    ("blocked_clients", "blocked_clients", 1.0),
    (
        "client_output_buffer_limit_disconnections",
        "client_output_buffer_limit_disconnections_total",
        1.0,
    ),
    (
        "client_query_buffer_limit_disconnections",
        "client_query_buffer_limit_disconnections_total",
        1.0,
    ),
    (
        "client_recent_max_input_buffer",
        "client_recent_max_input_buffer_bytes",
        1.0,
    ),
    (
        "client_recent_max_output_buffer",
        "client_recent_max_output_buffer_bytes",
        1.0,
    ),
    ("clients_in_timeout_table", "clients_in_timeout_table", 1.0),
    ("cluster_connections", "cluster_connections", 1.0),
    ("cluster_enabled", "cluster_enabled", 1.0),
    ("total_commands_processed", "commands_processed_total", 1.0),
    ("configured_hz", "configured_hz", 1.0),
    ("connected_clients", "connected_clients", 1.0),
    ("connected_slaves", "connected_slaves", 1.0),
    (
        "total_connections_received",
        "connections_received_total",
        1.0,
    ),
    (
        "used_cpu_sys_children",
        "cpu_sys_children_seconds_total",
        1.0,
    ),
    (
        "used_cpu_sys_main_thread",
        "cpu_sys_main_thread_seconds_total",
        1.0,
    ),
    ("used_cpu_sys", "cpu_sys_seconds_total", 1.0),
    (
        "used_cpu_user_children",
        "cpu_user_children_seconds_total",
        1.0,
    ),
    (
        "used_cpu_user_main_thread",
        "cpu_user_main_thread_seconds_total",
        1.0,
    ),
    ("used_cpu_user", "cpu_user_seconds_total", 1.0),
    (
        "current_eviction_exceeded_time",
        "current_eviction_exceeded_time_ms",
        1.0,
    ),
    ("active_defrag_hits", "defrag_hits", 1.0),
    ("active_defrag_key_hits", "defrag_key_hits", 1.0),
    ("active_defrag_key_misses", "defrag_key_misses", 1.0),
    ("active_defrag_misses", "defrag_misses", 1.0),
    (
        "dump_payload_sanitizations",
        "dump_payload_sanitizations",
        1.0,
    ),
    ("eventloop_cycles", "eventloop_cycles_total", 1.0),
    (
        "eventloop_duration_cmd_sum",
        "eventloop_duration_cmd_sum_usec_total",
        1.0,
    ),
    (
        "eventloop_duration_sum",
        "eventloop_duration_sum_usec_total",
        1.0,
    ),
    ("evicted_clients", "evicted_clients_total", 1.0),
    ("evicted_keys", "evicted_keys_total", 1.0),
    ("evicted_scripts", "evicted_scripts_total", 1.0),
    (
        "total_eviction_exceeded_time",
        "eviction_exceeded_time_ms_total",
        1.0,
    ),
    (
        "expire_cycle_cpu_milliseconds",
        "expire_cycle_cpu_time_ms_total",
        1.0,
    ),
    ("expired_keys", "expired_keys_total", 1.0),
    ("expired_stale_perc", "expired_stale_percentage", 1.0),
    ("expired_subkeys", "expired_subkeys_total", 1.0),
    (
        "expired_time_cap_reached_count",
        "expired_time_cap_reached_total",
        1.0,
    ),
    ("hz", "hz", 1.0),
    (
        "instantaneous_eventloop_cycles_per_sec",
        "instantaneous_eventloop_cycles_per_sec",
        1.0,
    ),
    (
        "instantaneous_eventloop_duration_usec",
        "instantaneous_eventloop_duration_usec",
        1.0,
    ),
    (
        "io_threaded_reads_processed",
        "io_threaded_reads_processed",
        1.0,
    ),
    (
        "io_threaded_writes_processed",
        "io_threaded_writes_processed",
        1.0,
    ),
    ("io_threads_active", "io_threads_active", 1.0),
    ("keyspace_hits", "keyspace_hits_total", 1.0),
    ("keyspace_misses", "keyspace_misses_total", 1.0),
    ("latest_fork_usec", "latest_fork_seconds", 1e-6),
    ("lazyfree_pending_objects", "lazyfree_pending_objects", 1.0),
    ("lazyfreed_objects", "lazyfreed_objects", 1.0),
    ("loading", "loading_dump_file", 1.0),
    ("master_repl_offset", "master_repl_offset", 1.0),
    ("maxclients", "max_clients", 1.0),
    ("mem_aof_buffer", "mem_aof_buffer_bytes", 1.0),
    ("mem_clients_normal", "mem_clients_normal", 1.0),
    ("mem_clients_slaves", "mem_clients_slaves", 1.0),
    ("mem_cluster_links", "mem_cluster_links_bytes", 1.0),
    ("mem_fragmentation_bytes", "mem_fragmentation_bytes", 1.0),
    ("mem_fragmentation_ratio", "mem_fragmentation_ratio", 1.0),
    (
        "mem_not_counted_for_evict",
        "mem_not_counted_for_eviction_bytes",
        1.0,
    ),
    (
        "mem_overhead_db_hashtable_rehashing",
        "mem_overhead_db_hashtable_rehashing_bytes",
        1.0,
    ),
    (
        "mem_replication_backlog",
        "mem_replication_backlog_bytes",
        1.0,
    ),
    (
        "mem_total_replication_buffers",
        "mem_total_replication_buffers_bytes",
        1.0,
    ),
    ("maxmemory", "memory_max_bytes", 1.0),
    ("used_memory", "memory_used_bytes", 1.0),
    ("used_memory_dataset", "memory_used_dataset_bytes", 1.0),
    ("used_memory_functions", "memory_used_functions_bytes", 1.0),
    ("used_memory_lua", "memory_used_lua_bytes", 1.0),
    ("used_memory_overhead", "memory_used_overhead_bytes", 1.0),
    ("used_memory_peak", "memory_used_peak_bytes", 1.0),
    ("used_memory_rss", "memory_used_rss_bytes", 1.0),
    ("used_memory_scripts", "memory_used_scripts_bytes", 1.0),
    (
        "used_memory_scripts_eval",
        "memory_used_scripts_eval_bytes",
        1.0,
    ),
    ("used_memory_startup", "memory_used_startup_bytes", 1.0),
    ("used_memory_vm_eval", "memory_used_vm_eval_bytes", 1.0),
    (
        "used_memory_vm_functions",
        "memory_used_vm_functions_bytes",
        1.0,
    ),
    ("used_memory_vm_total", "memory_used_vm_total", 1.0),
    (
        "migrate_cached_sockets",
        "migrate_cached_sockets_total",
        1.0,
    ),
    ("module_fork_in_progress", "module_fork_in_progress", 1.0),
    (
        "module_fork_last_cow_size",
        "module_fork_last_cow_size",
        1.0,
    ),
    ("total_net_input_bytes", "net_input_bytes_total", 1.0),
    ("total_net_output_bytes", "net_output_bytes_total", 1.0),
    (
        "total_net_repl_input_bytes",
        "net_repl_input_bytes_total",
        1.0,
    ),
    (
        "total_net_repl_output_bytes",
        "net_repl_output_bytes_total",
        1.0,
    ),
    ("number_of_cached_scripts", "number_of_cached_scripts", 1.0),
    ("number_of_functions", "number_of_functions", 1.0),
    ("number_of_libraries", "number_of_libraries", 1.0),
    ("process_id", "process_id", 1.0),
    ("pubsub_channels", "pubsub_channels", 1.0),
    ("pubsub_clients", "pubsub_clients", 1.0),
    ("pubsub_patterns", "pubsub_patterns", 1.0),
    ("pubsubshard_channels", "pubsubshard_channels", 1.0),
    ("rdb_bgsave_in_progress", "rdb_bgsave_in_progress", 1.0),
    (
        "rdb_changes_since_last_save",
        "rdb_changes_since_last_save",
        1.0,
    ),
    (
        "rdb_current_bgsave_time_sec",
        "rdb_current_bgsave_duration_sec",
        1.0,
    ),
    (
        "rdb_last_bgsave_time_sec",
        "rdb_last_bgsave_duration_sec",
        1.0,
    ),
    ("rdb_last_cow_size", "rdb_last_cow_size_bytes", 1.0),
    (
        "rdb_last_load_keys_expired",
        "rdb_last_load_expired_keys",
        1.0,
    ),
    (
        "rdb_last_load_keys_loaded",
        "rdb_last_load_loaded_keys",
        1.0,
    ),
    ("rdb_last_save_time", "rdb_last_save_timestamp_seconds", 1.0),
    ("rdb_saves", "rdb_saves_total", 1.0),
    ("rejected_connections", "rejected_connections_total", 1.0),
    (
        "repl_backlog_first_byte_offset",
        "repl_backlog_first_byte_offset",
        1.0,
    ),
    ("repl_backlog_histlen", "repl_backlog_history_bytes", 1.0),
    ("repl_backlog_active", "repl_backlog_is_active", 1.0),
    ("sync_partial_ok", "replica_partial_resync_accepted", 1.0),
    ("sync_partial_err", "replica_partial_resync_denied", 1.0),
    ("sync_full", "replica_resyncs_full", 1.0),
    ("repl_backlog_size", "replication_backlog_bytes", 1.0),
    ("reply_buffer_expands", "reply_buffer_expands_total", 1.0),
    ("reply_buffer_shrinks", "reply_buffer_shrinks_total", 1.0),
    ("second_repl_offset", "second_repl_offset", 1.0),
    (
        "slave_expires_tracked_keys",
        "slave_expires_tracked_keys",
        1.0,
    ),
    ("total_blocking_keys", "total_blocking_keys", 1.0),
    (
        "total_blocking_keys_on_nokey",
        "total_blocking_keys_on_nokey",
        1.0,
    ),
    ("total_error_replies", "total_error_replies", 1.0),
    ("total_reads_processed", "total_reads_processed", 1.0),
    ("total_watched_keys", "total_watched_keys", 1.0),
    ("total_writes_processed", "total_writes_processed", 1.0),
    ("tracking_clients", "tracking_clients", 1.0),
    ("tracking_total_items", "tracking_total_items", 1.0),
    ("tracking_total_keys", "tracking_total_keys", 1.0),
    ("tracking_total_prefixes", "tracking_total_prefixes", 1.0),
    ("unexpected_error_replies", "unexpected_error_replies", 1.0),
    ("uptime_in_seconds", "uptime_in_seconds", 1.0),
    ("watching_clients", "watching_clients", 1.0),
];

const STATUS: &[(&str, &str)] = &[
    ("aof_last_bgrewrite_status", "aof_last_bgrewrite_status"),
    ("aof_last_write_status", "aof_last_write_status"),
    ("rdb_last_bgsave_status", "rdb_last_bgsave_status"),
];

const INSTANCE_INFO: [&str; 10] = [
    "master_replid",
    "maxmemory_policy",
    "os",
    "process_id",
    "redis_build_id",
    "redis_mode",
    "redis_version",
    "role",
    "run_id",
    "tcp_port",
];

fn fields(s: &str) -> Vec<(&str, &str)> {
    s.split(',').filter_map(|kv| kv.split_once('=')).collect()
}

/// Emits everything one INFO ALL text gives.
pub fn emit_info(info: &str, base: &Labels, out: &mut Out) {
    let map: std::collections::HashMap<&str, &str> = info
        .lines()
        .filter_map(|l| l.trim_end().split_once(':'))
        .collect();
    let g = |out: &mut Out, name: &str, extra: Labels, v: f64| {
        let mut l = base.clone();
        l.extend(extra);
        out.sample(format!("redis_{name}"), l, v);
    };
    for (field, metric, scale) in INFO {
        if let Some(v) = map.get(field).and_then(|v| v.parse::<f64>().ok()) {
            g(out, metric, Vec::new(), v * scale);
        }
    }
    for (field, metric) in STATUS {
        if let Some(v) = map.get(field) {
            g(out, metric, Vec::new(), if *v == "ok" { 1.0 } else { 0.0 });
        }
    }
    let (Some(now), Some(up)) = (
        map.get("server_time_usec")
            .and_then(|v| v.parse::<f64>().ok()),
        map.get("uptime_in_seconds")
            .and_then(|v| v.parse::<f64>().ok()),
    ) else {
        return;
    };
    g(
        out,
        "start_time_seconds",
        Vec::new(),
        (now / 1e6 - up).round(),
    );
    let info_labels: Labels = INSTANCE_INFO
        .iter()
        .map(|k| (*k, map.get(k).copied().unwrap_or_default().to_string()))
        .collect();
    g(out, "instance_info", info_labels, 1.0);
    for (key, value) in &map {
        if let Some(db) = key
            .strip_prefix("db")
            .filter(|d| d.bytes().all(|b| b.is_ascii_digit()))
        {
            let f = fields(value);
            let get = |k: &str| {
                f.iter()
                    .find(|(a, _)| *a == k)
                    .and_then(|(_, v)| v.parse::<f64>().ok())
            };
            let l = || vec![("db", format!("db{db}"))];
            g(out, "db_keys", l(), get("keys").unwrap_or(0.0));
            g(out, "db_keys_expiring", l(), get("expires").unwrap_or(0.0));
            g(
                out,
                "db_avg_ttl_seconds",
                l(),
                get("avg_ttl").unwrap_or(0.0) / 1000.0,
            );
            g(
                out,
                "db_keys_cached",
                l(),
                get("keys_cached").unwrap_or(0.0),
            );
        }
        if let Some(cmd) = key.strip_prefix("cmdstat_") {
            let f = fields(value);
            let get = |k: &str| {
                f.iter()
                    .find(|(a, _)| *a == k)
                    .and_then(|(_, v)| v.parse::<f64>().ok())
                    .unwrap_or(0.0)
            };
            let l = || vec![("cmd", cmd.to_string())];
            g(out, "commands_total", l(), get("calls"));
            g(
                out,
                "commands_duration_seconds_total",
                l(),
                get("usec") / 1e6,
            );
            g(
                out,
                "commands_rejected_calls_total",
                l(),
                get("rejected_calls"),
            );
            g(out, "commands_failed_calls_total", l(), get("failed_calls"));
        }
        if let Some(cmd) = key.strip_prefix("latency_percentiles_usec_") {
            let stat = map
                .get(format!("cmdstat_{cmd}").as_str())
                .map(|s| fields(s))
                .unwrap_or_default();
            let get = |k: &str| {
                stat.iter()
                    .find(|(a, _)| *a == k)
                    .and_then(|(_, v)| v.parse::<f64>().ok())
                    .unwrap_or(0.0)
            };
            // redis_exporter keeps the percentile itself as the quantile (50, 99, 99.9).
            let quantiles = fields(value)
                .iter()
                .filter_map(|(p, v)| {
                    Some((
                        p.strip_prefix('p')?.parse::<f64>().ok()?,
                        v.parse::<f64>().ok()?,
                    ))
                })
                .collect();
            let mut l = base.clone();
            l.push(("cmd", cmd.to_string()));
            out.summary(
                "redis_latency_percentiles_usec",
                l,
                Summ {
                    count: get("calls"),
                    sum: get("usec"),
                    quantiles,
                },
            );
        }
    }
}

/// `LATENCY HISTOGRAM`: per command, cumulative counts by power-of-two
/// microsecond bounds.
pub fn emit_histogram(reply: &Resp, base: &Labels, out: &mut Out) {
    let Resp::Array(items) = reply else { return };
    for pair in items.chunks(2) {
        let [cmd, Resp::Array(detail)] = pair else {
            continue;
        };
        let mut calls = 0.0;
        let mut buckets = Vec::new();
        for kv in detail.chunks(2) {
            match (kv[0].text().as_str(), kv.get(1)) {
                ("calls", Some(v)) => calls = v.text().parse().unwrap_or(0.0),
                ("histogram_usec", Some(Resp::Array(b))) => {
                    for bc in b.chunks(2) {
                        if let [le, n] = bc {
                            if let (Ok(le), Ok(n)) =
                                (le.text().parse::<f64>(), n.text().parse::<f64>())
                            {
                                buckets.push((le, n));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        let mut l = base.clone();
        l.push(("cmd", cmd.text()));
        out.histogram(
            "redis_commands_latencies_usec",
            l,
            Hist {
                count: calls,
                sum: 0.0,
                buckets,
            },
        );
    }
}

pub fn collect(inst: &Instance, project: &str, out: &mut Out) {
    let base: Labels = vec![
        ("component", "dbm".to_string()),
        ("project", project.to_string()),
        ("db_instance", inst.instance.clone()),
        ("db_system", "redis".to_string()),
        ("namespace", inst.namespace.clone()),
    ];
    let started = Instant::now();
    let g = |out: &mut Out, name: &str, extra: Labels, v: f64| {
        let mut l = base.clone();
        l.extend(extra);
        out.gauge(name.to_string(), l, v);
    };
    let before = out.series();
    let result = (|| -> Result<f64, String> {
        let t = Instant::now();
        let mut c = Client::connect(inst)?;
        let connect = t.elapsed().as_secs_f64();
        if !inst.password_env.is_empty() {
            let pw = std::env::var(&inst.password_env).unwrap_or_default();
            if let Resp::Error(e) = c.call(&["AUTH", &pw])? {
                return Err(e);
            }
        }
        let info = c.call(&["INFO", "ALL"])?.text();
        emit_info(&info, &base, out);
        if let Ok(h) = c.call(&["LATENCY", "HISTOGRAM"]) {
            emit_histogram(&h, &base, out);
        }
        for (key, metric) in [
            ("maxmemory", "redis_config_maxmemory"),
            ("maxclients", "redis_config_maxclients"),
            ("io-threads", "redis_config_io_threads"),
            ("repl-backlog-size", "redis_config_repl_backlog_size"),
        ] {
            if let Ok(Resp::Array(kv)) = c.call(&["CONFIG", "GET", key]) {
                if let Some(v) = kv.get(1).and_then(|v| v.text().parse::<f64>().ok()) {
                    g(out, metric, Vec::new(), v);
                }
            }
        }
        if let Ok(Resp::Array(kv)) = c.call(&["CONFIG", "GET", "client-output-buffer-limit"]) {
            let spec = kv.get(1).map(Resp::text).unwrap_or_default();
            let parts: Vec<&str> = spec.split_whitespace().collect();
            for chunk in parts.chunks(4) {
                if let [class, hard, soft, secs] = chunk {
                    g(
                        out,
                        "redis_config_client_output_buffer_limit_bytes",
                        vec![("class", class.to_string()), ("limit", "hard".into())],
                        hard.parse().unwrap_or(0.0),
                    );
                    g(
                        out,
                        "redis_config_client_output_buffer_limit_bytes",
                        vec![("class", class.to_string()), ("limit", "soft".into())],
                        soft.parse().unwrap_or(0.0),
                    );
                    g(
                        out,
                        "redis_config_client_output_buffer_limit_overcome_seconds",
                        vec![("class", class.to_string()), ("limit", "soft".into())],
                        secs.parse().unwrap_or(0.0),
                    );
                }
            }
        }
        if let Ok(Resp::Int(n)) = c.call(&["SLOWLOG", "LEN"]) {
            g(out, "redis_slowlog_length", Vec::new(), n as f64);
        }
        if let Ok(Resp::Array(entries)) = c.call(&["SLOWLOG", "GET", "1"]) {
            if let Some(Resp::Array(e)) = entries.first() {
                if let (Some(Resp::Int(id)), Some(Resp::Int(usec))) = (e.first(), e.get(2)) {
                    g(out, "redis_slowlog_last_id", Vec::new(), *id as f64);
                    g(
                        out,
                        "redis_last_slow_execution_duration_seconds",
                        Vec::new(),
                        *usec as f64 / 1e6,
                    );
                }
            } else {
                g(out, "redis_slowlog_last_id", Vec::new(), 0.0);
                g(
                    out,
                    "redis_last_slow_execution_duration_seconds",
                    Vec::new(),
                    0.0,
                );
            }
        }
        Ok(connect)
    })();
    let took = started.elapsed().as_secs_f64();
    match result {
        Ok(connect) => {
            g(out, "redis_up", Vec::new(), 1.0);
            g(out, "redis_exporter_last_scrape_error", Vec::new(), 0.0);
            g(
                out,
                "redis_exporter_last_scrape_connect_time_seconds",
                Vec::new(),
                connect,
            );
        }
        Err(e) => {
            crate::log::warn("redis failed", &[("instance", &inst.instance), ("err", &e)]);
            g(out, "redis_up", Vec::new(), 0.0);
            g(out, "redis_exporter_last_scrape_error", Vec::new(), 1.0);
        }
    }
    g(
        out,
        "redis_exporter_last_scrape_duration_seconds",
        Vec::new(),
        took,
    );
    g(
        out,
        "redis_target_scrape_request_errors_total",
        Vec::new(),
        0.0,
    );
    g(
        out,
        "redis_last_key_groups_scrape_duration_milliseconds",
        Vec::new(),
        0.0,
    );
    // redis_exporter's own scrape counters, kept per instance across runs.
    static SCRAPES: std::sync::Mutex<Vec<(String, u64, f64)>> = std::sync::Mutex::new(Vec::new());
    let (count, sum) = SCRAPES
        .lock()
        .map(|mut all| {
            let i = match all.iter().position(|(a, ..)| *a == inst.address) {
                Some(i) => i,
                None => {
                    all.push((inst.address.clone(), 0, 0.0));
                    all.len() - 1
                }
            };
            all[i].1 += 1;
            all[i].2 += took;
            (all[i].1, all[i].2)
        })
        .unwrap_or((1, took));
    g(
        out,
        "redis_exporter_scrapes_total",
        Vec::new(),
        count as f64,
    );
    g(
        out,
        "redis_exporter_scrape_duration_seconds_count",
        Vec::new(),
        count as f64,
    );
    g(
        out,
        "redis_exporter_scrape_duration_seconds_sum",
        Vec::new(),
        sum,
    );
    g(
        out,
        "redis_exporter_build_info",
        vec![
            ("version", env!("CARGO_PKG_VERSION").to_string()),
            ("goos", std::env::consts::OS.to_string()),
            ("goarch", std::env::consts::ARCH.replace("x86_64", "amd64")),
        ],
        1.0,
    );
    let samples = (out.series() - before) as f64;
    g(out, "up", Vec::new(), 1.0);
    g(out, "scrape_duration_seconds", Vec::new(), took);
    for name in [
        "scrape_samples_scraped",
        "scrape_samples_post_metric_relabeling",
    ] {
        g(out, name, Vec::new(), samples);
    }
    g(out, "scrape_series_added", Vec::new(), 0.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against a TLS server at ARTEMIS_TEST_REDIS_TLS_ADDR (host:port), its CA
    /// in ARTEMIS_TEST_REDIS_TLS_CA.
    #[test]
    #[ignore]
    fn connects_over_verified_tls() {
        let inst = |ca: &str| Instance {
            instance: "t".into(),
            address: std::env::var("ARTEMIS_TEST_REDIS_TLS_ADDR").unwrap(),
            namespace: String::new(),
            password_env: String::new(),
            tls: true,
            ca_env: ca.into(),
        };
        let mut c = Client::connect(&inst("ARTEMIS_TEST_REDIS_TLS_CA")).unwrap();
        assert_eq!(c.call(&["PING"]).unwrap(), Resp::Simple("PONG".into()));
        let untrusted = Client::connect(&inst("")).and_then(|mut c| c.call(&["PING"]));
        assert!(untrusted.is_err(), "public roots trusted a private CA");
    }

    #[test]
    fn resp_replies_parse() {
        let mut r = std::io::Cursor::new(b"*2\r\n$3\r\nget\r\n*2\r\n:5\r\n$-1\r\n".to_vec());
        let v = read_resp(&mut r).unwrap();
        assert_eq!(
            v,
            Resp::Array(vec![
                Resp::Bulk(Some("get".into())),
                Resp::Array(vec![Resp::Int(5), Resp::Bulk(None)])
            ])
        );
    }

    #[test]
    fn info_maps_to_redis_exporter_names() {
        let info = "# Server\r\nredis_version:7.4.6\r\nuptime_in_seconds:100\r\nserver_time_usec:1000000000\r\nused_memory:1238888\r\nlatest_fork_usec:2000\r\n\
            rdb_last_bgsave_status:ok\r\ntotal_commands_processed:5\r\ndb0:keys=1,expires=1,avg_ttl=29660,subexpiry=0\r\n\
            cmdstat_get:calls=10,usec=57,usec_per_call=5.7,rejected_calls=0,failed_calls=1\r\nlatency_percentiles_usec_get:p50=7.007,p99=34.047,p99.9=162.815\r\n";
        let mut out = Out::default();
        emit_info(info, &vec![("db_instance", "demo".into())], &mut out);
        let v = |n: &str| out.families[n].points[0].1;
        assert_eq!(v("redis_memory_used_bytes"), 1238888.0);
        assert_eq!(v("redis_latest_fork_seconds"), 0.002);
        assert_eq!(v("redis_rdb_last_bgsave_status"), 1.0);
        assert_eq!(v("redis_start_time_seconds"), 900.0);
        assert_eq!(v("redis_db_avg_ttl_seconds"), 29.66);
        assert_eq!(v("redis_commands_failed_calls_total"), 1.0);
        let s = &out.families["redis_latency_percentiles_usec"].summaries[0].1;
        assert_eq!((s.count, s.sum, s.quantiles.len()), (10.0, 57.0, 3));
        assert_eq!(s.quantiles[2].0, 99.9);
    }
}
