//! MySQL 8, watched the way `postgres.rs` watches PostgreSQL (phase 17.3b):
//!
//! - **Metrics** with mysqld_exporter's names: global status and variables,
//!   the processlist, InnoDB transactions, table sizes, replica lag and the
//!   statement digests of `performance_schema` (Query Metrics).
//! - **Database monitoring logs** (`source="dbo"`) with the PostgreSQL ops, so
//!   the hub's pages read both engines: query samples (finished statements),
//!   wait events, blocking snapshots (`activity`), digest texts, EXPLAIN plans
//!   through `<schema>.explain_statement` and health checks. A digest (64 hex)
//!   is the query id.
//!
//! The monitoring user and procedures come from `docs/dbm/mysql-setup.sql`.
//! Every series and line carries `server_id`, sha256 of the server's
//! `@@server_uuid` and its address.

use super::postgres::{
    base64_encode, redact_literals, rfc3339, trace_fields, traceparent, Instance, LogLine,
};
use super::sessions::Group;
use crate::model::{Labels, Out};
use mysql::prelude::Queryable;
use mysql::{Conn, Opts, OptsBuilder, Row};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn connect(dsn: &str) -> Result<Conn, String> {
    let opts = Opts::from_url(dsn).map_err(|e| e.to_string())?;
    let opts = OptsBuilder::from_opts(opts)
        .tcp_connect_timeout(Some(Duration::from_secs(5)))
        .read_timeout(Some(Duration::from_secs(20)))
        .write_timeout(Some(Duration::from_secs(20)))
        .prefer_socket(false)
        // No default schema: every query here names its schema, and the
        // agent's own statements (schema NULL) stay out of the samples and
        // digests, which skip statements without one.
        .db_name(None::<String>);
    Conn::new(opts).map_err(|e| e.to_string())
}

fn s(r: &Row, i: usize) -> String {
    r.get_opt::<Option<String>, usize>(i)
        .and_then(|v| v.ok())
        .flatten()
        .unwrap_or_default()
}

fn f(r: &Row, i: usize) -> Option<f64> {
    r.get_opt::<Option<f64>, usize>(i)
        .and_then(|v| v.ok())
        .flatten()
}

fn q(v: &str) -> String {
    format!("{v:?}")
}

/// `host:port/schema` of the DSN, without credentials: the `instance` label.
pub fn dsn_instance(dsn: &str) -> String {
    match Opts::from_url(dsn) {
        Ok(o) => format!(
            "mysql://{}:{}/{}",
            o.get_ip_or_hostname(),
            o.get_tcp_port(),
            o.get_db_name().unwrap_or_default()
        ),
        Err(_) => String::new(),
    }
}

/// What identifies the server.
struct Server {
    id: String,
    version: String,
}

fn server(c: &mut Conn, dsn: &str) -> Result<Server, String> {
    let row: Row = c
        .query_first("SELECT @@server_uuid, @@hostname, @@port, @@version")
        .map_err(|e| e.to_string())?
        .ok_or("no server row")?;
    let raw = format!(
        "{}:{}:{}:{}",
        s(&row, 0),
        s(&row, 1),
        s(&row, 2),
        dsn_instance(dsn)
    );
    let digest = ring::digest::digest(&ring::digest::SHA256, raw.as_bytes());
    Ok(Server {
        id: digest.as_ref().iter().map(|b| format!("{b:02x}")).collect(),
        version: s(&row, 3),
    })
}

// --- Metrics ---

struct Emit<'a> {
    out: &'a mut Out,
    base: Labels,
}

impl Emit<'_> {
    fn g(&mut self, name: &str, extra: &[(&'static str, String)], v: Option<f64>) {
        let Some(v) = v else { return };
        let mut l = self.base.clone();
        l.extend(extra.iter().cloned());
        self.out.sample(name, l, v);
    }
}

/// SHOW GLOBAL STATUS values kept, as `mysql_global_status_<lower name>`.
const STATUS: &[&str] = &[
    "Aborted_clients",
    "Aborted_connects",
    "Bytes_received",
    "Bytes_sent",
    "Com_delete",
    "Com_insert",
    "Com_select",
    "Com_update",
    "Connections",
    "Created_tmp_disk_tables",
    "Innodb_buffer_pool_read_requests",
    "Innodb_buffer_pool_reads",
    "Innodb_row_lock_current_waits",
    "Innodb_row_lock_time",
    "Innodb_row_lock_waits",
    "Max_used_connections",
    "Queries",
    "Questions",
    "Select_full_join",
    "Slow_queries",
    "Sort_merge_passes",
    "Threads_connected",
    "Threads_running",
    "Uptime",
];

const VARIABLES: &[&str] = &[
    "max_connections",
    "innodb_buffer_pool_size",
    "long_query_time",
    "performance_schema_max_digest_length",
];

fn status(c: &mut Conn, e: &mut Emit) -> Result<(), String> {
    let rows: Vec<Row> = c.query("SHOW GLOBAL STATUS").map_err(|x| x.to_string())?;
    let keep: HashSet<&str> = STATUS.iter().copied().collect();
    for r in rows {
        let name = s(&r, 0);
        if keep.contains(name.as_str()) {
            e.g(
                &format!("mysql_global_status_{}", name.to_lowercase()),
                &[],
                f(&r, 1),
            );
        }
    }
    let rows: Vec<Row> = c
        .query("SHOW GLOBAL VARIABLES")
        .map_err(|x| x.to_string())?;
    let keep: HashSet<&str> = VARIABLES.iter().copied().collect();
    for r in rows {
        let name = s(&r, 0);
        if keep.contains(name.as_str()) {
            e.g(&format!("mysql_global_variables_{name}"), &[], f(&r, 1));
        }
    }
    Ok(())
}

/// The processlist by command, state, user and schema, and open InnoDB
/// transactions: the longest, and those whose session sleeps (PostgreSQL's
/// idle in transaction).
fn activity_metrics(c: &mut Conn, e: &mut Emit) -> Result<(), String> {
    let rows: Vec<Row> = c
        .query(
            "SELECT COMMAND, COALESCE(STATE, ''), COALESCE(USER, ''), COALESCE(DB, ''), COUNT(*)
             FROM information_schema.PROCESSLIST WHERE ID != CONNECTION_ID() AND COMMAND NOT IN ('Daemon', 'Binlog Dump')
             GROUP BY 1, 2, 3, 4",
        )
        .map_err(|x| x.to_string())?;
    for r in rows {
        e.g(
            "mysql_info_schema_processlist_threads",
            &[
                ("command", s(&r, 0).to_lowercase()),
                ("state", s(&r, 1).to_lowercase()),
                ("user", s(&r, 2)),
                ("schema", s(&r, 3)),
            ],
            f(&r, 4),
        );
    }
    let r: Option<Row> = c
        .query_first(
            "SELECT COUNT(*), COALESCE(MAX(TIMESTAMPDIFF(MICROSECOND, t.trx_started, NOW(6))) / 1e6, 0),
                    COALESCE(MAX(CASE WHEN p.COMMAND = 'Sleep' THEN TIMESTAMPDIFF(MICROSECOND, t.trx_started, NOW(6)) END) / 1e6, 0),
                    COALESCE(SUM(t.trx_state = 'LOCK WAIT'), 0)
             FROM information_schema.INNODB_TRX t LEFT JOIN information_schema.PROCESSLIST p ON p.ID = t.trx_mysql_thread_id",
        )
        .map_err(|x| x.to_string())?;
    if let Some(r) = r {
        e.g("mysql_innodb_trx_count", &[], f(&r, 0));
        e.g("mysql_innodb_trx_max_seconds", &[], f(&r, 1));
        e.g("mysql_innodb_trx_idle_max_seconds", &[], f(&r, 2));
        e.g("mysql_innodb_trx_lock_wait", &[], f(&r, 3));
    }
    // Active sessions by what they wait on now; no current wait is CPU.
    let rows: Vec<Row> = c
        .query(
            "SELECT COALESCE(w.EVENT_NAME, 'CPU'), COUNT(*)
             FROM performance_schema.threads t
             LEFT JOIN performance_schema.events_waits_current w ON w.THREAD_ID = t.THREAD_ID AND w.END_EVENT_ID IS NULL AND w.EVENT_NAME != 'idle'
             WHERE t.TYPE = 'FOREGROUND' AND t.PROCESSLIST_COMMAND = 'Query' AND t.PROCESSLIST_ID != CONNECTION_ID()
             GROUP BY 1",
        )
        .map_err(|x| x.to_string())?;
    for r in rows {
        e.g(
            "mysql_perf_schema_active_sessions",
            &[("wait_event", wait_name(&s(&r, 0)))],
            f(&r, 1),
        );
    }
    Ok(())
}

/// `wait/io/table/sql/handler` → `io:table`; `wait/lock/table/sql/handler`
/// → `lock:table`; `wait/synch/mutex/innodb/x` → `synch:mutex`, the type and
/// kind Datadog shows for MySQL waits.
fn wait_name(event: &str) -> String {
    let parts: Vec<&str> = event.split('/').collect();
    match parts.as_slice() {
        ["wait", kind, sub, ..] => format!("{kind}:{sub}"),
        _ => event.to_string(),
    }
}

/// Statement digests, top 100 by total time (Query Metrics).
fn digests(c: &mut Conn, e: &mut Emit) -> Result<(), String> {
    let rows: Vec<Row> = c
        .query(
            "SELECT COALESCE(SCHEMA_NAME, ''), DIGEST, COUNT_STAR, SUM_TIMER_WAIT / 1e12, SUM_ROWS_SENT, SUM_ROWS_EXAMINED,
                    SUM_ERRORS, SUM_NO_INDEX_USED, SUM_LOCK_TIME / 1e12
             FROM performance_schema.events_statements_summary_by_digest
             WHERE DIGEST IS NOT NULL AND SCHEMA_NAME NOT IN ('performance_schema', 'information_schema', 'mysql', 'sys', 'artemis')
               AND DIGEST_TEXT NOT LIKE 'EXPLAIN %'
             ORDER BY SUM_TIMER_WAIT DESC LIMIT 100",
        )
        .map_err(|x| x.to_string())?;
    for r in rows {
        let l = [("schema", s(&r, 0)), ("digest", s(&r, 1))];
        e.g("mysql_perf_schema_events_statements_total", &l, f(&r, 2));
        e.g(
            "mysql_perf_schema_events_statements_seconds_total",
            &l,
            f(&r, 3),
        );
        e.g(
            "mysql_perf_schema_events_statements_rows_sent_total",
            &l,
            f(&r, 4),
        );
        e.g(
            "mysql_perf_schema_events_statements_rows_examined_total",
            &l,
            f(&r, 5),
        );
        e.g(
            "mysql_perf_schema_events_statements_errors_total",
            &l,
            f(&r, 6),
        );
        e.g(
            "mysql_perf_schema_events_statements_no_index_used_total",
            &l,
            f(&r, 7),
        );
        e.g(
            "mysql_perf_schema_events_statements_lock_time_seconds_total",
            &l,
            f(&r, 8),
        );
    }
    Ok(())
}

/// Table sizes and rows (information_schema estimates), largest 200.
fn tables(c: &mut Conn, e: &mut Emit) -> Result<(), String> {
    // The monitoring user sees no application table in information_schema;
    // artemis.table_sizes (setup step 2) reads it as its definer. Without
    // it, what this user can see.
    let rows: Vec<Row> = match c.query("CALL artemis.table_sizes()") {
        Ok(rows) => rows,
        Err(_) => c.query(
            "SELECT TABLE_SCHEMA, TABLE_NAME, COALESCE(DATA_LENGTH, 0), COALESCE(INDEX_LENGTH, 0), COALESCE(TABLE_ROWS, 0), COALESCE(DATA_FREE, 0)
             FROM information_schema.TABLES
             WHERE TABLE_TYPE = 'BASE TABLE' AND TABLE_SCHEMA NOT IN ('performance_schema', 'information_schema', 'mysql', 'sys', 'artemis')
             ORDER BY DATA_LENGTH + INDEX_LENGTH DESC LIMIT 200",
        )
        .map_err(|x| x.to_string())?,
    };
    for r in rows {
        let l = |component: &str| {
            [
                ("schema", s(&r, 0)),
                ("table", s(&r, 1)),
                ("component", component.to_string()),
            ]
        };
        e.g("mysql_info_schema_table_size", &l("data_length"), f(&r, 2));
        e.g("mysql_info_schema_table_size", &l("index_length"), f(&r, 3));
        e.g("mysql_info_schema_table_size", &l("data_free"), f(&r, 5));
        e.g(
            "mysql_info_schema_table_rows",
            &[("schema", s(&r, 0)), ("table", s(&r, 1))],
            f(&r, 4),
        );
    }
    Ok(())
}

fn replica(c: &mut Conn, e: &mut Emit) -> Result<(), String> {
    let rows: Vec<Row> = c.query("SHOW REPLICA STATUS").map_err(|x| x.to_string())?;
    e.g(
        "mysql_slave_status_slave_io_running",
        &[],
        Some(if rows.is_empty() { 0.0 } else { 1.0 }),
    );
    if let Some(r) = rows.first() {
        let lag = r
            .get_opt::<Option<f64>, &str>("Seconds_Behind_Source")
            .and_then(|v| v.ok())
            .flatten();
        e.g("mysql_slave_status_seconds_behind_master", &[], lag);
    }
    Ok(())
}

type Collector = fn(&mut Conn, &mut Emit) -> Result<(), String>;

const COLLECTORS: &[(&str, Collector)] = &[
    ("global_status", status),
    ("activity", activity_metrics),
    ("perf_schema.eventsstatements", digests),
    ("info_schema.tables", tables),
    ("slave_status", replica),
];

#[derive(Default)]
pub struct State {
    scrapes: f64,
}

pub fn collect(inst: &Instance, project: &str, state: &mut State, out: &mut Out) {
    let started = Instant::now();
    let mut base: Labels = vec![
        ("component", "dbm".into()),
        ("project", project.to_string()),
        ("db_instance", inst.instance.clone()),
        ("db_system", "mysql".into()),
        ("namespace", inst.namespace.clone()),
    ];
    let dsn = inst.dsn();
    state.scrapes += 1.0;
    let conn = connect(&dsn).and_then(|mut c| server(&mut c, &dsn).map(|s| (c, s)));
    let up = match conn {
        Ok((mut c, srv)) => {
            base.push(("server_id", srv.id.clone()));
            let mut e = Emit {
                out: &mut *out,
                base: base.clone(),
            };
            for (name, collector) in COLLECTORS {
                let t = Instant::now();
                let ok = collector(&mut c, &mut e)
                    .map_err(|err| {
                        crate::log::warn(
                            "mysql collector failed",
                            &[("collector", name), ("err", &err)],
                        )
                    })
                    .is_ok();
                e.g(
                    "mysql_exporter_collector_duration_seconds",
                    &[("collector", name.to_string())],
                    Some(t.elapsed().as_secs_f64()),
                );
                e.g(
                    "mysql_exporter_collector_success",
                    &[("collector", name.to_string())],
                    Some(if ok { 1.0 } else { 0.0 }),
                );
            }
            e.g(
                "mysql_version_info",
                &[("version", srv.version.clone())],
                Some(1.0),
            );
            1.0
        }
        Err(err) => {
            crate::log::warn(
                "mysql unreachable",
                &[("instance", &inst.instance), ("err", &err)],
            );
            0.0
        }
    };
    let mut e = Emit {
        out: &mut *out,
        base,
    };
    e.g("mysql_up", &[], Some(up));
    e.g(
        "mysql_exporter_last_scrape_duration_seconds",
        &[],
        Some(started.elapsed().as_secs_f64()),
    );
    e.g("mysql_exporter_scrapes_total", &[], Some(state.scrapes));
}

// --- Database monitoring logs ---

/// Timers in performance_schema are picoseconds since the server started.
const PS: f64 = 1e12;

const DETAILS_EVERY: f64 = 60.0;
const EXPLAIN_EVERY: f64 = 60.0;
const HEALTH_EVERY: f64 = 3600.0;
const ACTIVITY_EVERY: f64 = 10.0;
const MAX_SAMPLES: usize = 200;
const MAX_EXPLAINS: usize = 10;

/// A wait in progress, written when it ends.
struct Wait {
    pid: String,
    user: String,
    schema: String,
    digest: String,
    event: String,
    started_ps: f64,
    last_ps: f64,
}

/// The MySQL DBM loop's memory between passes.
#[derive(Default)]
pub struct Dbm {
    /// The newest statement end (TIMER_END, ps) already sampled per thread.
    seen_end: HashMap<u64, f64>,
    waits: HashMap<(u64, u64), Wait>,
    last_details: f64,
    last_explain: f64,
    last_health: f64,
    last_activity: f64,
    associated: HashMap<String, f64>,
    explained: HashMap<String, f64>,
    no_explain: HashMap<String, f64>,
    sessions: super::sessions::Log,
}

fn go_ms(ms: f64) -> String {
    if ms < 1.0 {
        format!("{:.3}µs", ms * 1000.0)
    } else if ms < 1000.0 {
        format!("{ms:.3}ms")
    } else {
        format!("{:.3}s", ms / 1000.0)
    }
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// The server's clock against performance_schema's timer: wall seconds of a
/// timer value are `boot + ps / 1e12`.
fn boot_secs(c: &mut Conn) -> Result<(f64, f64), String> {
    let r: Row = c
        .query_first(
            "SELECT UNIX_TIMESTAMP(NOW(6)) - (SELECT VARIABLE_VALUE FROM performance_schema.global_status WHERE VARIABLE_NAME = 'Uptime'),
                    (SELECT MAX(TIMER_END) FROM performance_schema.events_statements_current)",
        )
        .map_err(|e| e.to_string())?
        .ok_or("no clock row")?;
    Ok((f(&r, 0).unwrap_or(0.0), f(&r, 1).unwrap_or(0.0)))
}

/// Finished statements since the last pass (events_statements_history_long),
/// as query samples: the slowest first, up to MAX_SAMPLES a pass.
fn samples(c: &mut Conn, d: &mut Dbm, boot: f64, lines: &mut Vec<LogLine>) -> Result<(), String> {
    let rows: Vec<Row> = c
        .query(
            "SELECT h.THREAD_ID, h.TIMER_START, h.TIMER_END, h.TIMER_WAIT, h.LOCK_TIME, COALESCE(h.CURRENT_SCHEMA, ''), h.DIGEST,
                    COALESCE(t.PROCESSLIST_ID, ''), COALESCE(t.PROCESSLIST_USER, ''), COALESCE(t.PROCESSLIST_HOST, ''),
                    h.ROWS_SENT, h.ROWS_EXAMINED, COALESCE(h.MYSQL_ERRNO, 0), COALESCE(h.SQL_TEXT, '')
             FROM performance_schema.events_statements_history_long h
             LEFT JOIN performance_schema.threads t ON t.THREAD_ID = h.THREAD_ID
             WHERE h.DIGEST IS NOT NULL AND h.TIMER_END IS NOT NULL AND COALESCE(t.PROCESSLIST_ID, 0) != CONNECTION_ID()
               AND h.CURRENT_SCHEMA NOT IN ('performance_schema', 'information_schema', 'mysql', 'sys', 'artemis')
               AND h.DIGEST_TEXT NOT LIKE 'EXPLAIN %'
             ORDER BY h.TIMER_WAIT DESC LIMIT 2000",
        )
        .map_err(|e| e.to_string())?;
    let mut newest: HashMap<u64, f64> = HashMap::new();
    let mut kept = 0;
    for r in rows {
        let thread = r.get_opt::<u64, usize>(0).and_then(|v| v.ok()).unwrap_or(0);
        let end = f(&r, 2).unwrap_or(0.0);
        let seen = d.seen_end.get(&thread).copied().unwrap_or(0.0);
        let n = newest.entry(thread).or_insert(seen);
        if end > *n {
            *n = end;
        }
        if end <= seen || kept >= MAX_SAMPLES {
            continue;
        }
        kept += 1;
        let start = f(&r, 1).unwrap_or(0.0);
        let ms = f(&r, 3).unwrap_or(0.0) / 1e9;
        let lock_ms = f(&r, 4).unwrap_or(0.0) / 1e9;
        lines.push(LogLine {
            op: "query_sample",
            time_ns: ((boot + start / PS) * 1e9) as u64,
            line: format!(
                "datname={} pid={} user={} app=\"\" client={} backend_type=\"client backend\" state=\"active\" query_time={} lock_time={} rows_sent=\"{}\" rows_examined=\"{}\" error=\"{}\" queryid={}",
                q(&s(&r, 5)),
                q(&s(&r, 7)),
                q(&s(&r, 8)),
                q(&s(&r, 9)),
                q(&go_ms(ms)),
                q(&go_ms(lock_ms)),
                f(&r, 10).unwrap_or(0.0),
                f(&r, 11).unwrap_or(0.0),
                f(&r, 12).unwrap_or(0.0),
                q(&s(&r, 6)),
            ) + &trace_fields(&traceparent(&s(&r, 13))),
        });
    }
    // Threads not seen this pass keep their mark until the table forgets
    // them; a bounded map either way.
    d.seen_end.extend(newest);
    if d.seen_end.len() > 10_000 {
        d.seen_end.clear();
    }
    Ok(())
}

/// Who is connected, from where and with what: the host of a thread has no
/// port, and `program_name` is what the client says it is (mysqldump does).
fn connected(c: &mut Conn, d: &mut Dbm, now: f64, lines: &mut Vec<LogLine>) -> Result<(), String> {
    let rows: Vec<Row> = c
        .query(
            "SELECT MAX(COALESCE(t.PROCESSLIST_DB, '')), t.PROCESSLIST_USER, COALESCE(a.ATTR_VALUE, ''), COALESCE(t.PROCESSLIST_HOST, ''), COUNT(*)
             FROM performance_schema.threads t
             LEFT JOIN performance_schema.session_connect_attrs a ON a.PROCESSLIST_ID = t.PROCESSLIST_ID AND a.ATTR_NAME = 'program_name'
             WHERE t.TYPE = 'FOREGROUND' AND t.PROCESSLIST_ID != CONNECTION_ID() AND t.PROCESSLIST_USER IS NOT NULL
               AND t.PROCESSLIST_USER NOT IN ('event_scheduler', 'unauthenticated user')
             GROUP BY 2, 3, 4 LIMIT 2000",
        )
        .map_err(|e| e.to_string())?;
    let groups: Vec<Group> = rows
        .iter()
        .map(|r| Group {
            database: s(r, 0),
            user: s(r, 1),
            app: s(r, 2),
            client: s(r, 3),
            client_host: String::new(),
            count: f(r, 4).unwrap_or(0.0),
        })
        .collect();
    d.sessions.write(&groups, now, lines);
    Ok(())
}

/// Current waits of foreground threads; a wait that ended since the last
/// pass is written once with its whole duration.
fn waits(c: &mut Conn, d: &mut Dbm, boot: f64, lines: &mut Vec<LogLine>) -> Result<(), String> {
    let rows: Vec<Row> = c
        .query(
            "SELECT w.THREAD_ID, w.EVENT_ID, w.EVENT_NAME, w.TIMER_START, COALESCE(w.TIMER_END, s.TIMER_END, w.TIMER_START),
                    COALESCE(t.PROCESSLIST_ID, ''), COALESCE(t.PROCESSLIST_USER, ''), COALESCE(t.PROCESSLIST_DB, ''), COALESCE(s.DIGEST, '')
             FROM performance_schema.events_waits_current w
             JOIN performance_schema.threads t ON t.THREAD_ID = w.THREAD_ID AND t.TYPE = 'FOREGROUND' AND t.PROCESSLIST_COMMAND = 'Query'
             LEFT JOIN performance_schema.events_statements_current s ON s.THREAD_ID = w.THREAD_ID
             WHERE w.EVENT_NAME != 'idle' AND t.PROCESSLIST_ID != CONNECTION_ID() AND w.TIMER_START IS NOT NULL",
        )
        .map_err(|e| e.to_string())?;
    let mut current = HashSet::new();
    for r in rows {
        let key = (
            r.get_opt::<u64, usize>(0).and_then(|v| v.ok()).unwrap_or(0),
            r.get_opt::<u64, usize>(1).and_then(|v| v.ok()).unwrap_or(0),
        );
        current.insert(key);
        let last = f(&r, 4).unwrap_or(0.0);
        let w = d.waits.entry(key).or_insert_with(|| Wait {
            pid: s(&r, 5),
            user: s(&r, 6),
            schema: s(&r, 7),
            digest: s(&r, 8),
            event: s(&r, 2),
            started_ps: f(&r, 3).unwrap_or(0.0),
            last_ps: last,
        });
        w.last_ps = w.last_ps.max(last);
    }
    let ended: Vec<_> = d
        .waits
        .keys()
        .filter(|k| !current.contains(*k))
        .copied()
        .collect();
    for k in ended {
        if let Some(w) = d.waits.remove(&k) {
            if w.digest.is_empty() {
                continue;
            }
            let ms = (w.last_ps - w.started_ps).max(0.0) / 1e9;
            let name = wait_name(&w.event);
            let (kind, event) = name.split_once(':').unwrap_or((name.as_str(), ""));
            lines.push(LogLine {
                op: "wait_event",
                time_ns: ((boot + w.started_ps / PS) * 1e9) as u64,
                line: format!(
                    "datname={} pid={} user={} backend_type=\"client backend\" state=\"active\" wait_time={} wait_event_type={} wait_event={} wait_event_name={} blocked_by_pids=\"[]\" queryid={}",
                    q(&w.schema),
                    q(&w.pid),
                    q(&w.user),
                    q(&go_ms(ms)),
                    q(kind),
                    q(event),
                    q(&name),
                    q(&w.digest),
                ),
            });
        }
    }
    if d.waits.len() > 5000 {
        d.waits.clear();
    }
    Ok(())
}

/// A blocking snapshot (InnoDB row locks), as `postgres.rs` writes them: the
/// waiting sessions and those holding the locks, every line at one time. A
/// holder whose session sleeps inside its transaction reads "idle in
/// transaction", as on PostgreSQL.
fn blocking(c: &mut Conn, d: &mut Dbm, now: f64, lines: &mut Vec<LogLine>) -> Result<(), String> {
    if now - d.last_activity < ACTIVITY_EVERY {
        return Ok(());
    }
    let rows: Vec<Row> = c
        .query(
            "SELECT rt.PROCESSLIST_ID, bt.PROCESSLIST_ID
             FROM performance_schema.data_lock_waits w
             JOIN performance_schema.threads rt ON rt.THREAD_ID = w.REQUESTING_THREAD_ID
             JOIN performance_schema.threads bt ON bt.THREAD_ID = w.BLOCKING_THREAD_ID",
        )
        .map_err(|e| e.to_string())?;
    if rows.is_empty() {
        return Ok(());
    }
    d.last_activity = now;
    let mut blockers: HashMap<String, Vec<String>> = HashMap::new();
    for r in &rows {
        blockers.entry(s(r, 0)).or_default().push(s(r, 1));
    }
    let mut ids: HashSet<String> = blockers.keys().cloned().collect();
    ids.extend(blockers.values().flatten().cloned());
    let list: Vec<String> = ids
        .iter()
        .filter(|id| id.chars().all(|ch| ch.is_ascii_digit()) && !id.is_empty())
        .cloned()
        .collect();
    if list.is_empty() {
        return Ok(());
    }
    let sessions: Vec<Row> = c
        .query(format!(
            "SELECT t.PROCESSLIST_ID, COALESCE(t.PROCESSLIST_USER, ''), COALESCE(t.PROCESSLIST_DB, ''), COALESCE(t.PROCESSLIST_COMMAND, ''),
                    COALESCE(s.DIGEST, h.DIGEST, ''), COALESCE(t.PROCESSLIST_TIME, 0),
                    COALESCE(TIMESTAMPDIFF(MICROSECOND, x.trx_started, NOW(6)) / 1e3, 0), COALESCE(w.EVENT_NAME, ''),
                    COALESCE((w.TIMER_END - w.TIMER_START) / 1e9, 0)
             FROM performance_schema.threads t
             LEFT JOIN performance_schema.events_statements_current s ON s.THREAD_ID = t.THREAD_ID
             LEFT JOIN (SELECT THREAD_ID, DIGEST FROM performance_schema.events_statements_history h1
                        WHERE EVENT_ID = (SELECT MAX(EVENT_ID) FROM performance_schema.events_statements_history h2 WHERE h2.THREAD_ID = h1.THREAD_ID AND h2.DIGEST IS NOT NULL)) h
                    ON h.THREAD_ID = t.THREAD_ID
             LEFT JOIN information_schema.INNODB_TRX x ON x.trx_mysql_thread_id = t.PROCESSLIST_ID
             LEFT JOIN performance_schema.events_waits_current w ON w.THREAD_ID = t.THREAD_ID AND w.EVENT_NAME != 'idle'
             WHERE t.PROCESSLIST_ID IN ({})",
            list.join(",")
        ))
        .map_err(|e| e.to_string())?;
    let t = (now * 1e9) as u64;
    for r in sessions {
        let id = s(&r, 0);
        let state = match (s(&r, 3).as_str(), f(&r, 6).unwrap_or(0.0) > 0.0) {
            ("Sleep", true) => "idle in transaction",
            ("Sleep", false) => "idle",
            _ => "active",
        };
        let by = blockers.get(&id).cloned().unwrap_or_default();
        let wait = if by.is_empty() {
            String::new()
        } else {
            wait_name(&s(&r, 7))
        };
        lines.push(LogLine {
            op: "activity",
            time_ns: t,
            line: format!(
                "datname={} pid={} user={} app=\"\" backend_type=\"client backend\" state={} xact_time={} wait_time={} wait_event_name={} blocked_by_pids=\"[{}]\" queryid={}",
                q(&s(&r, 2)),
                q(&id),
                q(&s(&r, 1)),
                q(state),
                q(&go_ms(f(&r, 6).unwrap_or(0.0))),
                q(&go_ms(f(&r, 8).unwrap_or(0.0))),
                q(&wait),
                by.join(","),
                q(&s(&r, 4)),
            ),
        });
    }
    Ok(())
}

/// Digest texts (normalized, `?` for values) for the hub's query names.
fn details(c: &mut Conn, d: &mut Dbm, now: f64, lines: &mut Vec<LogLine>) -> Result<(), String> {
    let rows: Vec<Row> = c
        .query(
            "SELECT DIGEST, DIGEST_TEXT, COALESCE(SCHEMA_NAME, '') FROM performance_schema.events_statements_summary_by_digest
             WHERE DIGEST IS NOT NULL AND DIGEST_TEXT IS NOT NULL
               AND SCHEMA_NAME NOT IN ('performance_schema', 'information_schema', 'mysql', 'sys', 'artemis')
               AND DIGEST_TEXT NOT LIKE 'EXPLAIN %'
             ORDER BY SUM_TIMER_WAIT DESC LIMIT 100",
        )
        .map_err(|e| e.to_string())?;
    let t = (now * 1e9) as u64;
    for r in rows {
        let id = s(&r, 0);
        if d.associated.get(&id).is_some_and(|at| now - at < 300.0) {
            continue;
        }
        d.associated.insert(id.clone(), now);
        lines.push(LogLine {
            op: "query_association",
            time_ns: t,
            line: format!(
                "queryid={} querytext={} datname={}",
                q(&id),
                q(s(&r, 1).trim()),
                q(&s(&r, 2))
            ),
        });
    }
    Ok(())
}

/// A MySQL EXPLAIN FORMAT=JSON tree in the hub's plan format: each node's
/// own cost (read + eval), rows, table, key and condition (literals
/// redacted).
fn plan_node(key: &str, v: &serde_json::Value) -> Option<serde_json::Value> {
    let mut children = Vec::new();
    if key == "nested_loop" {
        // An array of {"table": …} items, joined in order.
        for item in v.as_array()? {
            for (k, child) in item.as_object()? {
                if let Some(n) = plan_node(k, child) {
                    children.push(n);
                }
            }
        }
        return Some(
            serde_json::json!({ "operation": "Nested Loop", "details": {}, "children": children }),
        );
    }
    let obj = v.as_object()?;
    let mut details = serde_json::Map::new();
    let op: &str = match key {
        "table" => {
            let access = obj
                .get("access_type")
                .and_then(|a| a.as_str())
                .unwrap_or("");
            if let Some(t) = obj.get("table_name").and_then(|t| t.as_str()) {
                details.insert("alias".into(), t.into());
            }
            if let Some(k) = obj.get("key").and_then(|k| k.as_str()) {
                details.insert("keyUsed".into(), k.into());
            }
            if let Some(r) = obj.get("rows_produced_per_join") {
                details.insert("estimatedRows".into(), r.clone());
            }
            if let Some(cost) = obj.get("cost_info") {
                let n = |k: &str| {
                    cost.get(k)
                        .and_then(|x| {
                            x.as_str()
                                .and_then(|t| t.parse::<f64>().ok())
                                .or(x.as_f64())
                        })
                        .unwrap_or(0.0)
                };
                details.insert(
                    "estimatedCost".into(),
                    serde_json::json!(((n("read_cost") + n("eval_cost")) * 100.0).round() / 100.0),
                );
            }
            if let Some(cond) = obj.get("attached_condition").and_then(|c| c.as_str()) {
                details.insert("condition".into(), redact_literals(cond).into());
            }
            match access {
                "ALL" => "Table Scan",
                "index" => "Index Scan",
                "range" => "Index Range Scan",
                "ref" | "eq_ref" | "ref_or_null" => "Index Lookup",
                "const" | "system" => "Constant Lookup",
                "fulltext" => "Fulltext Search",
                _ => "Table Access",
            }
        }
        "query_block" => "Query",
        "ordering_operation" => {
            if obj.get("using_filesort").and_then(|b| b.as_bool()) == Some(true) {
                "Sort"
            } else {
                "Ordered"
            }
        }
        "grouping_operation" => {
            if obj.get("using_temporary_table").and_then(|b| b.as_bool()) == Some(true) {
                "Group (temporary table)"
            } else {
                "Group"
            }
        }
        "duplicates_removal" => "Distinct",
        "union_result" => "Union",
        "materialized_from_subquery" => "Materialize",
        _ => return None,
    };
    if key != "table" {
        for (k, child) in obj {
            if let Some(n) = plan_node(k, child) {
                children.push(n);
            }
        }
    } else if let Some(m) = obj.get("materialized_from_subquery") {
        if let Some(n) = plan_node("materialized_from_subquery", m) {
            children.push(n);
        }
    }
    if key == "query_block" {
        // The query block itself has no cost of its own beyond its children.
        details.insert("estimatedCost".into(), serde_json::json!(0.0));
    }
    let mut out = serde_json::json!({ "operation": op, "details": details });
    if !children.is_empty() {
        out["children"] = serde_json::Value::Array(children);
    }
    Some(out)
}

/// Plans of the busiest SELECT digests, from the newest statement text of
/// each (performance_schema keeps it with its values), through the
/// schema's own explain_statement procedure (as Datadog's).
fn explain(
    c: &mut Conn,
    d: &mut Dbm,
    version: &str,
    now: f64,
    lines: &mut Vec<LogLine>,
) -> Result<(), String> {
    let rows: Vec<Row> = c
        .query(
            "SELECT h.DIGEST, h.CURRENT_SCHEMA, h.SQL_TEXT, CHAR_LENGTH(h.SQL_TEXT) >= @@performance_schema_max_sql_text_length FROM performance_schema.events_statements_history_long h
             JOIN (SELECT DIGEST, MAX(EVENT_ID) id FROM performance_schema.events_statements_history_long
                   WHERE DIGEST IS NOT NULL AND CURRENT_SCHEMA IS NOT NULL AND CURRENT_SCHEMA NOT IN ('performance_schema', 'information_schema', 'mysql', 'sys', 'artemis')
                     AND (SQL_TEXT LIKE 'select%' OR SQL_TEXT LIKE 'SELECT%' OR SQL_TEXT LIKE 'with%' OR SQL_TEXT LIKE 'WITH%')
                   GROUP BY DIGEST) last ON last.DIGEST = h.DIGEST AND last.id = h.EVENT_ID
             JOIN performance_schema.events_statements_summary_by_digest g ON g.DIGEST = h.DIGEST AND g.SCHEMA_NAME = h.CURRENT_SCHEMA
             ORDER BY g.SUM_TIMER_WAIT DESC LIMIT 50",
        )
        .map_err(|e| e.to_string())?;
    let mut done = 0;
    for r in rows {
        if done >= MAX_EXPLAINS {
            break;
        }
        let (digest, schema, sql) = (s(&r, 0), s(&r, 1), s(&r, 2));
        let truncated = f(&r, 3).unwrap_or(0.0) > 0.0;
        // A schema without the procedure (setup step 3) is asked again
        // an hour later.
        if d.no_explain.get(&schema).is_some_and(|t| now - t < 3600.0) {
            continue;
        }
        // One plan per digest per 10 minutes, like the PostgreSQL loop.
        if d.explained.get(&digest).is_some_and(|t| now - t < 600.0) {
            continue;
        }
        d.explained.insert(digest.clone(), now);
        done += 1;
        let ident = schema.replace('`', "``");
        // A text cut at performance_schema_max_sql_text_length is not SQL.
        let result = if truncated {
            Ok(None)
        } else {
            c.exec_first::<String, _, _>(
                format!("CALL `{ident}`.explain_statement(?)"),
                (sql.as_str(),),
            )
        };
        // 1305: no such procedure; 1370/1044/1142: not granted.
        if let Err(mysql::Error::MySqlError(e)) = &result {
            if matches!(e.code, 1305 | 1370 | 1044 | 1142) {
                d.no_explain.insert(schema.clone(), now);
                d.explained.remove(&digest);
                done -= 1;
                continue;
            }
        }
        let (status, reason, plan) = match result {
            Ok(Some(json)) => match serde_json::from_str::<serde_json::Value>(&json) {
                Ok(v) => match v
                    .as_object()
                    .and_then(|o| o.iter().find_map(|(k, x)| plan_node(k, x)))
                {
                    Some(p) => ("success", String::new(), Some(p)),
                    None => ("error", "unreadable plan".to_string(), None),
                },
                Err(e) => ("error", e.to_string(), None),
            },
            Ok(None) if truncated => ("error", "query text truncated".to_string(), None),
            Ok(None) => ("error", "no plan".to_string(), None),
            Err(e) => ("error", e.to_string(), None),
        };
        let mut doc = serde_json::json!({
            "metadata": {
                "databaseEngine": "MySQL",
                "databaseVersion": version,
                "generatedAt": rfc3339(SystemTime::now()),
                "processingResult": status,
                "processingResultReason": reason.chars().take(200).collect::<String>(),
                "queryIdentifier": digest,
            }
        });
        if let Some(p) = plan {
            doc["plan"] = p;
        }
        lines.push(LogLine {
            op: "explain_plan_output",
            time_ns: (now * 1e9) as u64,
            line: format!(
                "schema={} digest={} explain_plan_output=\"{}\"",
                q(&schema),
                q(&digest),
                base64_encode(doc.to_string().as_bytes())
            ),
        });
    }
    d.explained.retain(|_, t| now - *t < 3600.0);
    Ok(())
}

fn health(c: &mut Conn, lines: &mut Vec<LogLine>) {
    let t = (now_secs() * 1e9) as u64;
    let mut check = |name: &str, ok: bool, value: String| {
        lines.push(LogLine {
            op: "health_status",
            time_ns: t,
            line: format!("check={} result=\"{ok}\" value={}", q(name), q(&value)),
        });
    };
    let var = |c: &mut Conn, name: &str| -> String {
        c.query_first::<Row, _>(format!("SELECT @@{name}"))
            .ok()
            .flatten()
            .map(|r| s(&r, 0))
            .unwrap_or_default()
    };
    let ps = var(c, "performance_schema");
    check("PerformanceSchemaEnabled", ps == "1" || ps == "ON", ps);
    let consumers: HashMap<String, String> = c
        .query::<Row, _>("SELECT NAME, ENABLED FROM performance_schema.setup_consumers")
        .map(|rows| rows.iter().map(|r| (s(r, 0), s(r, 1))).collect())
        .unwrap_or_default();
    let on = |n: &str| consumers.get(n).map(|v| v == "YES").unwrap_or(false);
    check(
        "StatementsConsumers",
        on("events_statements_current") && on("events_statements_history_long"),
        String::new(),
    );
    check("WaitsConsumer", on("events_waits_current"), String::new());
    let digest = var(c, "performance_schema_max_digest_length");
    check(
        "DigestLength",
        digest.parse::<i64>().map(|v| v >= 4096).unwrap_or(false),
        digest,
    );
    let grants: String = c
        .query::<String, _>("SHOW GRANTS")
        .map(|g| g.join(" "))
        .unwrap_or_default()
        .to_uppercase();
    check(
        "MonitoringUserPrivileges",
        grants.contains("PROCESS")
            && (grants.contains("PERFORMANCE_SCHEMA")
                || grants.contains("ON *.*") && grants.contains("SELECT")),
        String::new(),
    );
    // The schemas whose explain_statement this user may call.
    let schemas: Vec<String> = c
        .query::<String, _>(
            "SELECT ROUTINE_SCHEMA FROM information_schema.ROUTINES WHERE ROUTINE_NAME = 'explain_statement' ORDER BY 1",
        )
        .unwrap_or_default();
    check("ExplainFunction", !schemas.is_empty(), schemas.join(","));
    let sizes = c.query_drop("CALL artemis.table_sizes()").is_ok();
    check("TableSizes", sizes, String::new());
    check(
        "AlloyVersion",
        true,
        format!("artemis-sensor v{}", env!("CARGO_PKG_VERSION")),
    );
}

pub fn dbm_pass(inst: &Instance, d: &mut Dbm) -> Result<(String, Vec<LogLine>), String> {
    let dsn = inst.dsn();
    let mut c = connect(&dsn)?;
    let srv = server(&mut c, &dsn)?;
    let now = now_secs();
    let (boot, _) = boot_secs(&mut c)?;
    let mut lines = Vec::new();
    samples(&mut c, d, boot, &mut lines)?;
    connected(&mut c, d, now, &mut lines)
        .map_err(|e| crate::log::warn("mysql sessions failed", &[("err", &e)]))
        .ok();
    waits(&mut c, d, boot, &mut lines)
        .map_err(|e| crate::log::warn("mysql waits failed", &[("err", &e)]))
        .ok();
    blocking(&mut c, d, now, &mut lines)
        .map_err(|e| crate::log::warn("mysql blocking failed", &[("err", &e)]))
        .ok();
    if now - d.last_details >= DETAILS_EVERY {
        d.last_details = now;
        details(&mut c, d, now, &mut lines)
            .map_err(|e| crate::log::warn("mysql query details failed", &[("err", &e)]))
            .ok();
    }
    if now - d.last_explain >= EXPLAIN_EVERY {
        d.last_explain = now;
        explain(&mut c, d, &srv.version, now, &mut lines)
            .map_err(|e| crate::log::warn("mysql explain failed", &[("err", &e)]))
            .ok();
    }
    if now - d.last_health >= HEALTH_EVERY {
        d.last_health = now;
        health(&mut c, &mut lines);
    }
    Ok((srv.id, lines))
}

/// Connects as the instance and names the server (managed databases' check).
pub fn probe(inst: &Instance) -> Result<String, String> {
    let mut conn = connect(&inst.dsn())?;
    let version: Option<String> = conn
        .query_first("SELECT VERSION()")
        .map_err(|e| e.to_string())?;
    Ok(format!("MySQL {}", version.unwrap_or_default()))
}

/// Runs setup statements, one by one, as the administrator of `admin_dsn`.
pub fn run_setup(admin_dsn: &str, statements: &[String]) -> Result<(), String> {
    let mut conn = connect(admin_dsn)?;
    for statement in statements {
        conn.query_drop(statement).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against a server set up with `docs/dbm/mysql-setup.sql`, with another
    /// session open: ARTEMIS_TEST_MYSQL_DSN.
    #[test]
    #[ignore]
    fn sessions_name_their_program_and_address() {
        let inst: Instance = serde_json::from_value(serde_json::json!({
            "instance": "mysql://test/", "dsn_env": "ARTEMIS_TEST_MYSQL_DSN"
        }))
        .unwrap();
        let mut d = Dbm::default();
        let (_, lines) = dbm_pass(&inst, &mut d).unwrap();
        for l in lines
            .iter()
            .filter(|l| l.op == "session" || l.op == "query_sample")
        {
            println!("{} {}", l.op, l.line);
        }
        assert!(lines
            .iter()
            .any(|l| l.op == "session" && l.line.contains("app=\"mysql\"")));
        let (_, again) = dbm_pass(&inst, &mut d).unwrap();
        assert!(!again.iter().any(|l| l.op == "session"));
    }

    #[test]
    fn waits_read_as_type_and_kind() {
        assert_eq!(wait_name("wait/io/table/sql/handler"), "io:table");
        assert_eq!(wait_name("wait/lock/table/sql/handler"), "lock:table");
        assert_eq!(wait_name("CPU"), "CPU");
    }

    #[test]
    fn a_mysql_plan_becomes_the_hub_tree() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"query_block": {"select_id": 1, "cost_info": {"query_cost": "20.5"},
                "ordering_operation": {"using_filesort": true,
                  "nested_loop": [
                    {"table": {"table_name": "o", "access_type": "ALL", "rows_produced_per_join": 66,
                               "cost_info": {"read_cost": "10.00", "eval_cost": "6.60"}, "attached_condition": "(`shop`.`o`.`status` = 'paid')"}},
                    {"table": {"table_name": "c", "access_type": "eq_ref", "key": "PRIMARY", "rows_produced_per_join": 66,
                               "cost_info": {"read_cost": "2.00", "eval_cost": "1.90"}}}]}}}"#,
        )
        .unwrap();
        let p = plan_node("query_block", &v["query_block"]).unwrap();
        assert_eq!(p["operation"], "Query");
        let sort = &p["children"][0];
        assert_eq!(sort["operation"], "Sort");
        let lp = &sort["children"][0];
        assert_eq!(lp["operation"], "Nested Loop");
        assert_eq!(lp["children"][0]["operation"], "Table Scan");
        assert_eq!(lp["children"][0]["details"]["estimatedCost"], 16.6);
        assert_eq!(
            lp["children"][0]["details"]["condition"],
            "(`shop`.`o`.`status` = ?)"
        );
        assert_eq!(lp["children"][1]["details"]["keyUsed"], "PRIMARY");
    }

    #[test]
    fn the_instance_label_has_no_credentials() {
        assert_eq!(
            dsn_instance("mysql://mon:secret@db.example:3307/shop"),
            "mysql://db.example:3307/shop"
        );
    }
}
