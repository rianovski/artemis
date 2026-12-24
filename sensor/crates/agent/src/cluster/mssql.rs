//! SQL Server, watched the way `postgres.rs` and `mysql.rs` watch theirs
//! (phase 17.3c), after Datadog's SQL Server integration:
//!
//! - **Metrics** (`mssql_*`): performance counters (batch requests,
//!   transactions, lock waits, deadlocks, buffer cache, page life), sessions
//!   by state, user, application and database, active requests by wait,
//!   query statistics by query hash (Query Metrics), table and database
//!   sizes.
//! - **Database monitoring logs** (`source="dbo"`) with the PostgreSQL ops:
//!   query samples (each query's last run from `dm_exec_query_stats`), wait
//!   events (requests' waits, written when they end), blocking snapshots
//!   (`activity`, from `blocking_session_id`), statement texts, the cached
//!   plans (showplan XML; nothing is executed) and health checks. The query
//!   hash (16 hex) is the query id.
//!
//! The monitoring login comes from `docs/dbm/sqlserver-setup.sql`. Every
//! query the agent sends carries the `/* artemis-sensor */` marker and every
//! statistic leaves those statements out: the agent's own work is not the
//! workload.

use super::postgres::{base64_encode, redact_literals, rfc3339, Instance, LogLine};
use super::sessions::Group;
use crate::model::{Labels, Out};
use std::collections::{HashMap, HashSet};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tiberius::{Client, Config, Row};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

const MARK: &str = "/* artemis-sensor */";

/// Statements of the agent itself, left out of every statistic.
const NOT_AGENT: &str = "NOT LIKE '%/* artemis-sensor */%'";

/// A blocking connection: the async driver on a current-thread runtime.
struct Db {
    rt: tokio::runtime::Runtime,
    client: Client<Compat<TcpStream>>,
}

impl Db {
    /// `ca` is the PEM a managed database was given (managed.rs), trusted
    /// besides the system's roots; it is empty unless the DSN verifies.
    fn connect(dsn: &str, ca: &str) -> Result<Db, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let mut config = Config::from_ado_string(dsn).map_err(|e| e.to_string())?;
        if super::dbtls::inline(ca) {
            config.trust_cert_ca_bundle(ca);
        }
        let client = rt.block_on(async {
            let open = |config: Config| async move {
                let tcp = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    TcpStream::connect(config.get_addr()),
                )
                .await
                .map_err(|_| tiberius::error::Error::Io {
                    kind: std::io::ErrorKind::TimedOut,
                    message: "connect timed out".into(),
                })??;
                tcp.set_nodelay(true)?;
                Client::connect(config, tcp.compat_write()).await
            };
            match open(config.clone()).await {
                // Azure SQL redirects to the node that serves the database.
                Err(tiberius::error::Error::Routing { host, port }) => {
                    let mut config = config;
                    config.host(&host);
                    config.port(port);
                    open(config).await
                }
                other => other,
            }
        });
        Ok(Db {
            client: client.map_err(|e| e.to_string())?,
            rt,
        })
    }

    fn query(&mut self, sql: &str) -> Result<Vec<Row>, String> {
        let Db { rt, client } = self;
        let sql = format!("{MARK} {sql}");
        rt.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(20), async {
                client.simple_query(sql).await?.into_first_result().await
            })
            .await
        })
        .map_err(|_| "query timed out".to_string())?
        .map_err(|e| e.to_string())
    }
}

fn s(r: &Row, i: usize) -> String {
    r.try_get::<&str, usize>(i)
        .ok()
        .flatten()
        .unwrap_or_default()
        .to_string()
}

/// A number of whatever type the column has.
fn f(r: &Row, i: usize) -> Option<f64> {
    if let Ok(v) = r.try_get::<f64, usize>(i) {
        return v;
    }
    if let Ok(v) = r.try_get::<i64, usize>(i) {
        return v.map(|v| v as f64);
    }
    if let Ok(v) = r.try_get::<i32, usize>(i) {
        return v.map(|v| v as f64);
    }
    if let Ok(v) = r.try_get::<i16, usize>(i) {
        return v.map(|v| v as f64);
    }
    if let Ok(v) = r.try_get::<u8, usize>(i) {
        return v.map(|v| v as f64);
    }
    r.try_get::<bool, usize>(i)
        .ok()
        .flatten()
        .map(|b| if b { 1.0 } else { 0.0 })
}

fn q(v: &str) -> String {
    format!("{v:?}")
}

/// One ADO key (`server`, `database`, ...), case-insensitive.
fn ado(dsn: &str, keys: &[&str]) -> String {
    dsn.split(';')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| keys.iter().any(|w| k.trim().eq_ignore_ascii_case(w)))
        .map(|(_, v)| v.trim().to_string())
        .unwrap_or_default()
}

/// `sqlserver://host:port/database` of the DSN, without credentials.
pub fn dsn_instance(dsn: &str) -> String {
    let server = ado(dsn, &["server", "data source", "address", "addr"]);
    let server = server.trim_start_matches("tcp:");
    let (host, port) = match server.split_once(',') {
        Some((h, p)) => (h.trim(), p.trim()),
        None => (server, "1433"),
    };
    if host.is_empty() {
        return String::new();
    }
    format!(
        "sqlserver://{host}:{port}/{}",
        ado(dsn, &["database", "initial catalog"])
    )
}

struct Server {
    id: String,
    version: String,
}

fn server(c: &mut Db, dsn: &str) -> Result<Server, String> {
    let rows = c.query(
        "SELECT CAST(@@SERVERNAME AS NVARCHAR(256)), CAST(SERVERPROPERTY('MachineName') AS NVARCHAR(256)),
                CAST(SERVERPROPERTY('ProductVersion') AS NVARCHAR(64)), CAST(SERVERPROPERTY('Edition') AS NVARCHAR(128))",
    )?;
    let r = rows.first().ok_or("no server row")?;
    let raw = format!("{}:{}:{}", s(r, 0), s(r, 1), dsn_instance(dsn));
    let digest = ring::digest::digest(&ring::digest::SHA256, raw.as_bytes());
    Ok(Server {
        id: digest.as_ref().iter().map(|b| format!("{b:02x}")).collect(),
        version: format!("{} ({})", s(r, 2), s(r, 3)),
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

/// Performance counters kept, with their metric names. Per-second
/// counters are cumulative (`_total`): rate them.
const COUNTERS: &[(&str, &str)] = &[
    ("Batch Requests/sec", "mssql_batch_requests_total"),
    ("SQL Compilations/sec", "mssql_sql_compilations_total"),
    ("Transactions/sec", "mssql_transactions_total"),
    ("Lock Waits/sec", "mssql_lock_waits_total"),
    ("Number of Deadlocks/sec", "mssql_deadlocks_total"),
    ("User Connections", "mssql_user_connections"),
    ("Processes blocked", "mssql_processes_blocked"),
    ("Page life expectancy", "mssql_page_life_expectancy_seconds"),
];

fn counters(c: &mut Db, e: &mut Emit) -> Result<(), String> {
    let rows = c.query(
        "SELECT RTRIM(counter_name), CAST(cntr_value AS FLOAT) FROM sys.dm_os_performance_counters
         WHERE (instance_name IN ('', '_Total') AND counter_name IN ('Batch Requests/sec', 'SQL Compilations/sec', 'Lock Waits/sec',
                'Number of Deadlocks/sec', 'User Connections', 'Processes blocked', 'Buffer cache hit ratio', 'Buffer cache hit ratio base'))
            OR (counter_name = 'Transactions/sec' AND instance_name = '_Total')
            OR (counter_name = 'Page life expectancy' AND object_name LIKE '%Buffer Manager%')",
    )?;
    let mut hit = (None, None);
    for r in &rows {
        let name = s(r, 0);
        match name.as_str() {
            "Buffer cache hit ratio" => hit.0 = f(r, 1),
            "Buffer cache hit ratio base" => hit.1 = f(r, 1),
            _ => {
                if let Some((_, metric)) = COUNTERS.iter().find(|(n, _)| *n == name) {
                    e.g(metric, &[], f(r, 1));
                }
            }
        }
    }
    if let (Some(h), Some(b)) = hit {
        if b > 0.0 {
            e.g("mssql_buffer_cache_hit_ratio", &[], Some(100.0 * h / b));
        }
    }
    let rows = c.query("SELECT CAST(@@MAX_CONNECTIONS AS FLOAT)")?;
    e.g(
        "mssql_max_connections",
        &[],
        rows.first().and_then(|r| f(r, 0)),
    );
    Ok(())
}

/// SQL Server's session state as PostgreSQL's: a sleeping session inside a
/// transaction is idle in transaction.
const SESSION_STATE: &str =
    "CASE WHEN s.status = 'sleeping' AND s.open_transaction_count > 0 THEN 'idle in transaction'
                                  WHEN s.status = 'sleeping' THEN 'idle' ELSE 'active' END";

/// Open transactions per session, with their start in epoch seconds.
const SESSION_TX: &str = "(SELECT st.session_id,
        DATEDIFF_BIG(MILLISECOND, MIN(at.transaction_begin_time), SYSDATETIME()) / 1000.0 AS tx_seconds
      FROM sys.dm_tran_session_transactions st
      JOIN sys.dm_tran_active_transactions at ON at.transaction_id = st.transaction_id
      GROUP BY st.session_id) tx";

fn sessions(c: &mut Db, e: &mut Emit) -> Result<(), String> {
    let rows = c.query(&format!(
        "SELECT {SESSION_STATE}, s.login_name, COALESCE(s.program_name, ''), COALESCE(DB_NAME(s.database_id), ''),
                CAST(COUNT(*) AS FLOAT), CAST(MAX(tx.tx_seconds) AS FLOAT)
         FROM sys.dm_exec_sessions s LEFT JOIN {SESSION_TX} ON tx.session_id = s.session_id
         WHERE s.is_user_process = 1 AND s.session_id <> @@SPID
         GROUP BY {SESSION_STATE}, s.login_name, s.program_name, DB_NAME(s.database_id)"
    ))?;
    for r in &rows {
        let l = [
            ("state", s(r, 0)),
            ("user", s(r, 1)),
            ("app", s(r, 2)),
            ("database", s(r, 3)),
        ];
        e.g("mssql_sessions", &l, f(r, 4));
        e.g("mssql_sessions_max_tx_seconds", &l, f(r, 5));
    }
    let rows = c.query(
        "SELECT COALESCE(r.wait_type, ''), CAST(COUNT(*) AS FLOAT)
         FROM sys.dm_exec_requests r JOIN sys.dm_exec_sessions s ON s.session_id = r.session_id
         WHERE s.is_user_process = 1 AND r.session_id <> @@SPID
         GROUP BY r.wait_type",
    )?;
    for r in &rows {
        e.g(
            "mssql_active_sessions",
            &[("wait_event", wait_name(&s(r, 0)))],
            f(r, 1),
        );
    }
    Ok(())
}

/// A wait type with its group, as Datadog shows them: `Lock:LCK_M_U`,
/// `Buffer IO:PAGEIOLATCH_SH`; no wait is CPU.
fn wait_name(wait: &str) -> String {
    if wait.is_empty() {
        return "CPU".into();
    }
    let group = match wait {
        w if w.starts_with("LCK_") => "Lock",
        w if w.starts_with("PAGEIOLATCH_") => "Buffer IO",
        w if w.starts_with("PAGELATCH_") => "Buffer Latch",
        w if w.starts_with("LATCH_") => "Latch",
        w if w.starts_with("WRITELOG") || w.starts_with("LOGBUFFER") => "Tran Log IO",
        w if w.starts_with("ASYNC_NETWORK_IO") => "Network IO",
        w if w.starts_with("CX") || w.starts_with("EXCHANGE") => "Parallelism",
        w if w.starts_with("RESOURCE_SEMAPHORE") => "Memory",
        "SOS_SCHEDULER_YIELD" => "CPU",
        "WAITFOR" => "User Wait",
        _ => "Other",
    };
    format!("{group}:{wait}")
}

/// Query statistics by query hash and database, top 100 by elapsed time.
fn query_stats(c: &mut Db, e: &mut Emit) -> Result<(), String> {
    let rows = c.query(&format!(
        "SELECT TOP 100 LOWER(CONVERT(VARCHAR(18), qs.query_hash, 2)), COALESCE(DB_NAME(CONVERT(INT, pa.value)), ''),
                CAST(SUM(qs.execution_count) AS FLOAT), CAST(SUM(qs.total_elapsed_time) AS FLOAT) / 1e6,
                CAST(SUM(qs.total_rows) AS FLOAT), CAST(SUM(qs.total_logical_reads) AS FLOAT), CAST(SUM(qs.total_worker_time) AS FLOAT) / 1e6,
                CAST(SUM(qs.total_physical_reads) AS FLOAT)
         FROM sys.dm_exec_query_stats qs
         CROSS APPLY sys.dm_exec_plan_attributes(qs.plan_handle) pa
         CROSS APPLY sys.dm_exec_sql_text(qs.sql_handle) st
         WHERE pa.attribute = 'dbid' AND CONVERT(INT, pa.value) > 4 AND st.text {NOT_AGENT}
         GROUP BY qs.query_hash, pa.value
         ORDER BY SUM(qs.total_elapsed_time) DESC"
    ))?;
    for r in &rows {
        let l = [("database", s(r, 1)), ("query_hash", s(r, 0))];
        e.g("mssql_query_stats_executions_total", &l, f(r, 2));
        e.g("mssql_query_stats_elapsed_seconds_total", &l, f(r, 3));
        e.g("mssql_query_stats_rows_total", &l, f(r, 4));
        e.g("mssql_query_stats_logical_reads_total", &l, f(r, 5));
        e.g("mssql_query_stats_worker_seconds_total", &l, f(r, 6));
        e.g("mssql_query_stats_physical_reads_total", &l, f(r, 7));
    }
    Ok(())
}

/// User databases online, at most 20.
fn databases(c: &mut Db) -> Result<Vec<String>, String> {
    let rows = c.query(
        "SELECT TOP 20 name FROM sys.databases WHERE database_id > 4 AND state = 0 AND HAS_DBACCESS(name) = 1 ORDER BY name",
    )?;
    Ok(rows.iter().map(|r| s(r, 0)).collect())
}

fn ident(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

/// Database sizes and the largest tables of each (metadata only).
fn tables(c: &mut Db, e: &mut Emit) -> Result<(), String> {
    let rows = c.query(
        "SELECT DB_NAME(database_id), CAST(SUM(CAST(size AS BIGINT)) * 8192 AS FLOAT) FROM sys.master_files
         WHERE database_id > 4 GROUP BY database_id",
    )?;
    for r in &rows {
        e.g(
            "mssql_database_size_bytes",
            &[("database", s(r, 0))],
            f(r, 1),
        );
    }
    for db in databases(c)? {
        let d = ident(&db);
        let rows = match c.query(&format!(
            "SELECT TOP 50 sc.name, t.name,
                    CAST(SUM(CASE WHEN ps.index_id < 2 THEN ps.used_page_count ELSE 0 END) AS FLOAT) * 8192,
                    CAST(SUM(CASE WHEN ps.index_id > 1 THEN ps.used_page_count ELSE 0 END) AS FLOAT) * 8192,
                    CAST(SUM(CASE WHEN ps.index_id < 2 THEN ps.row_count ELSE 0 END) AS FLOAT)
             FROM {d}.sys.dm_db_partition_stats ps
             JOIN {d}.sys.tables t ON t.object_id = ps.object_id
             JOIN {d}.sys.schemas sc ON sc.schema_id = t.schema_id
             WHERE t.is_ms_shipped = 0
             GROUP BY sc.name, t.name ORDER BY SUM(ps.used_page_count) DESC"
        )) {
            Ok(rows) => rows,
            Err(err) => {
                crate::log::warn(
                    "sql server table sizes failed",
                    &[("database", &db), ("err", &err)],
                );
                continue;
            }
        };
        for r in &rows {
            let l = |component: &str| {
                [
                    ("database", db.clone()),
                    ("schema", s(r, 0)),
                    ("table", s(r, 1)),
                    ("component", component.to_string()),
                ]
            };
            e.g("mssql_table_size_bytes", &l("data"), f(r, 2));
            e.g("mssql_table_size_bytes", &l("index"), f(r, 3));
            e.g(
                "mssql_table_rows",
                &[
                    ("database", db.clone()),
                    ("schema", s(r, 0)),
                    ("table", s(r, 1)),
                ],
                f(r, 4),
            );
        }
    }
    Ok(())
}

type Collector = fn(&mut Db, &mut Emit) -> Result<(), String>;

const COLLECTORS: &[(&str, Collector)] = &[
    ("counters", counters),
    ("sessions", sessions),
    ("query_stats", query_stats),
    ("tables", tables),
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
        ("db_system", "mssql".into()),
        ("namespace", inst.namespace.clone()),
    ];
    let dsn = inst.dsn();
    state.scrapes += 1.0;
    let conn =
        Db::connect(&dsn, &inst.ca_env).and_then(|mut c| server(&mut c, &dsn).map(|s| (c, s)));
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
                            "sql server collector failed",
                            &[("collector", name), ("err", &err)],
                        )
                    })
                    .is_ok();
                e.g(
                    "mssql_exporter_collector_duration_seconds",
                    &[("collector", name.to_string())],
                    Some(t.elapsed().as_secs_f64()),
                );
                e.g(
                    "mssql_exporter_collector_success",
                    &[("collector", name.to_string())],
                    Some(if ok { 1.0 } else { 0.0 }),
                );
            }
            e.g(
                "mssql_version_info",
                &[("version", srv.version.clone())],
                Some(1.0),
            );
            1.0
        }
        Err(err) => {
            crate::log::warn(
                "sql server unreachable",
                &[("instance", &inst.instance), ("err", &err)],
            );
            0.0
        }
    };
    let mut e = Emit {
        out: &mut *out,
        base,
    };
    e.g("mssql_up", &[], Some(up));
    e.g(
        "mssql_exporter_last_scrape_duration_seconds",
        &[],
        Some(started.elapsed().as_secs_f64()),
    );
    e.g("mssql_exporter_scrapes_total", &[], Some(state.scrapes));
}

// --- Database monitoring logs ---

const DETAILS_EVERY: f64 = 60.0;
const EXPLAIN_EVERY: f64 = 60.0;
const HEALTH_EVERY: f64 = 3600.0;
const ACTIVITY_EVERY: f64 = 10.0;
const MAX_SAMPLES: usize = 200;
const MAX_EXPLAINS: usize = 10;

/// A request's wait in progress, written when it ends.
struct Wait {
    pid: String,
    user: String,
    database: String,
    query: String,
    wait: String,
    started: f64,
    ms: f64,
}

#[derive(Default)]
pub struct Dbm {
    /// The last run (epoch ms) already sampled per query hash and plan.
    seen_run: HashMap<String, f64>,
    waits: HashMap<(String, String, String), Wait>,
    last_details: f64,
    last_explain: f64,
    last_health: f64,
    last_activity: f64,
    associated: HashMap<String, f64>,
    explained: HashMap<String, f64>,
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

/// A server-local datetime expression as epoch milliseconds (SQL).
fn epoch_ms(expr: &str) -> String {
    format!("CAST(DATEDIFF_BIG(MILLISECOND, '1970-01-01', DATEADD(MINUTE, DATEDIFF(MINUTE, SYSDATETIME(), SYSUTCDATETIME()), {expr})) AS FLOAT)")
}

/// Each query's newest run since the last pass, as a query sample.
fn samples(c: &mut Db, d: &mut Dbm, lines: &mut Vec<LogLine>) -> Result<(), String> {
    let rows = c.query(&format!(
        "SELECT TOP 500 LOWER(CONVERT(VARCHAR(18), qs.query_hash, 2)), LOWER(CONVERT(VARCHAR(130), qs.plan_handle, 2)),
                COALESCE(DB_NAME(CONVERT(INT, pa.value)), ''), {}, CAST(qs.last_elapsed_time AS FLOAT) / 1000,
                CAST(qs.last_rows AS FLOAT), CAST(qs.last_logical_reads AS FLOAT)
         FROM sys.dm_exec_query_stats qs
         CROSS APPLY sys.dm_exec_plan_attributes(qs.plan_handle) pa
         CROSS APPLY sys.dm_exec_sql_text(qs.sql_handle) st
         WHERE pa.attribute = 'dbid' AND CONVERT(INT, pa.value) > 4 AND st.text {NOT_AGENT}
           AND qs.last_execution_time > DATEADD(MINUTE, -5, SYSDATETIME())
         ORDER BY qs.last_elapsed_time DESC",
        epoch_ms("qs.last_execution_time")
    ))?;
    let mut kept = 0;
    let mut current = HashSet::new();
    for r in &rows {
        let key = format!("{}/{}", s(r, 0), s(r, 1));
        let run = f(r, 3).unwrap_or(0.0);
        current.insert(key.clone());
        let seen = d.seen_run.insert(key, run);
        // The first pass only learns where each query is.
        if seen.is_none_or(|s| run <= s) || kept >= MAX_SAMPLES {
            continue;
        }
        kept += 1;
        lines.push(LogLine {
            op: "query_sample",
            time_ns: (run * 1e6) as u64,
            line: format!(
                "datname={} pid=\"\" user=\"\" app=\"\" backend_type=\"client backend\" state=\"active\" query_time={} rows=\"{}\" logical_reads=\"{}\" queryid={}",
                q(&s(r, 2)),
                q(&go_ms(f(r, 4).unwrap_or(0.0))),
                f(r, 5).unwrap_or(0.0),
                f(r, 6).unwrap_or(0.0),
                q(&s(r, 0)),
            ),
        });
    }
    d.seen_run.retain(|k, _| current.contains(k));
    Ok(())
}

/// One running request or blocking session.
struct Session {
    pid: String,
    user: String,
    app: String,
    database: String,
    state: String,
    wait: String,
    wait_ms: f64,
    tx_ms: f64,
    blocked_by: String,
    query: String,
    text: String,
    started: f64,
}

/// The query id of a statement text with no query hash (a session that
/// sleeps keeps only its last batch): sha256 of the redacted text.
fn text_id(text: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, redact_literals(text).as_bytes());
    digest.as_ref()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn session_rows(c: &mut Db, only: Option<&[String]>) -> Result<Vec<Session>, String> {
    let filter = match only {
        Some(ids) => format!("s.session_id IN ({})", ids.join(",")),
        None => "r.session_id IS NOT NULL".into(),
    };
    let rows = c.query(&format!(
        "SELECT CAST(s.session_id AS NVARCHAR(10)), s.login_name, COALESCE(s.program_name, ''),
                COALESCE(DB_NAME(COALESCE(r.database_id, s.database_id)), ''),
                CASE WHEN r.session_id IS NOT NULL THEN 'active' ELSE {SESSION_STATE} END,
                COALESCE(r.wait_type, ''), CAST(COALESCE(r.wait_time, 0) AS FLOAT),
                CAST(COALESCE(tx.tx_seconds, 0) AS FLOAT) * 1000, CAST(COALESCE(r.blocking_session_id, 0) AS NVARCHAR(10)),
                COALESCE(LOWER(CONVERT(VARCHAR(18), r.query_hash, 2)), ''),
                COALESCE(SUBSTRING(t.text, COALESCE(r.statement_start_offset, 0) / 2 + 1,
                    CASE WHEN COALESCE(r.statement_end_offset, -1) = -1 THEN 4000 ELSE (r.statement_end_offset - r.statement_start_offset) / 2 + 1 END), ''),
                {}
         FROM sys.dm_exec_sessions s
         LEFT JOIN sys.dm_exec_requests r ON r.session_id = s.session_id
         LEFT JOIN sys.dm_exec_connections cn ON cn.session_id = s.session_id
         LEFT JOIN {SESSION_TX} ON tx.session_id = s.session_id
         OUTER APPLY sys.dm_exec_sql_text(COALESCE(r.sql_handle, cn.most_recent_sql_handle)) t
         WHERE s.is_user_process = 1 AND s.session_id <> @@SPID AND {filter} AND COALESCE(t.text, '') {NOT_AGENT}",
        epoch_ms("COALESCE(r.start_time, s.last_request_start_time)")
    ))?;
    Ok(rows
        .iter()
        .map(|r| {
            let text = s(r, 10);
            let mut query = s(r, 9);
            if query.is_empty() || query == "0000000000000000" {
                query = if text.is_empty() {
                    String::new()
                } else {
                    text_id(&text)
                };
            }
            Session {
                pid: s(r, 0),
                user: s(r, 1),
                app: s(r, 2),
                database: s(r, 3),
                state: s(r, 4),
                wait: s(r, 5),
                wait_ms: f(r, 6).unwrap_or(0.0),
                tx_ms: f(r, 7).unwrap_or(0.0),
                blocked_by: s(r, 8),
                query,
                text,
                started: f(r, 11).unwrap_or(0.0) / 1000.0,
            }
        })
        .collect())
}

/// Who is connected, from where and with what. The query samples come from
/// `dm_exec_query_stats`, which knows none of it. A session with several
/// active result sets has a connection for each, hence the DISTINCT.
fn connected(c: &mut Db, d: &mut Dbm, now: f64, lines: &mut Vec<LogLine>) -> Result<(), String> {
    let rows = c.query(
        "SELECT TOP 2000 MAX(COALESCE(DB_NAME(s.database_id), '')), s.login_name, COALESCE(s.program_name, ''),
                COALESCE(cn.client_net_address, ''), COALESCE(s.host_name, ''), CAST(COUNT(DISTINCT s.session_id) AS FLOAT)
         FROM sys.dm_exec_sessions s
         LEFT JOIN sys.dm_exec_connections cn ON cn.session_id = s.session_id
         WHERE s.is_user_process = 1 AND s.session_id <> @@SPID
         GROUP BY s.login_name, s.program_name, cn.client_net_address, s.host_name",
    )?;
    let groups: Vec<Group> = rows
        .iter()
        .map(|r| Group {
            database: s(r, 0),
            user: s(r, 1),
            app: s(r, 2),
            client: s(r, 3),
            client_host: s(r, 4),
            count: f(r, 5).unwrap_or(0.0),
        })
        .collect();
    d.sessions.write(&groups, now, lines);
    Ok(())
}

/// Waits of running requests; a wait that ended since the last pass is
/// written once, with the longest time it was seen waiting.
fn waits(running: &[Session], d: &mut Dbm, lines: &mut Vec<LogLine>) {
    let mut current = HashSet::new();
    for r in running.iter().filter(|r| !r.wait.is_empty()) {
        let key = (r.pid.clone(), format!("{}", r.started), r.wait.clone());
        current.insert(key.clone());
        let w = d.waits.entry(key).or_insert_with(|| Wait {
            pid: r.pid.clone(),
            user: r.user.clone(),
            database: r.database.clone(),
            query: r.query.clone(),
            wait: r.wait.clone(),
            started: r.started,
            ms: 0.0,
        });
        w.ms = w.ms.max(r.wait_ms);
    }
    let ended: Vec<_> = d
        .waits
        .keys()
        .filter(|k| !current.contains(*k))
        .cloned()
        .collect();
    for k in ended {
        let Some(w) = d.waits.remove(&k) else {
            continue;
        };
        if w.query.is_empty() {
            continue;
        }
        let name = wait_name(&w.wait);
        let (kind, event) = name.split_once(':').unwrap_or((name.as_str(), ""));
        lines.push(LogLine {
            op: "wait_event",
            time_ns: (w.started * 1e9) as u64,
            line: format!(
                "datname={} pid={} user={} backend_type=\"client backend\" state=\"active\" wait_time={} wait_event_type={} wait_event={} wait_event_name={} blocked_by_pids=\"[]\" queryid={}",
                q(&w.database),
                q(&w.pid),
                q(&w.user),
                q(&go_ms(w.ms)),
                q(kind),
                q(event),
                q(&name),
                q(&w.query),
            ),
        });
    }
    if d.waits.len() > 5000 {
        d.waits.clear();
    }
}

/// A blocking snapshot: the blocked requests and the sessions blocking
/// them (a holder may sleep inside its transaction), all at one time.
fn blocking(
    c: &mut Db,
    running: &[Session],
    d: &mut Dbm,
    now: f64,
    lines: &mut Vec<LogLine>,
) -> Result<(), String> {
    let blocked: Vec<&Session> = running
        .iter()
        .filter(|r| !r.blocked_by.is_empty() && r.blocked_by != "0")
        .collect();
    if blocked.is_empty() || now - d.last_activity < ACTIVITY_EVERY {
        return Ok(());
    }
    d.last_activity = now;
    let mut ids: Vec<String> = blocked.iter().map(|r| r.blocked_by.clone()).collect();
    ids.extend(blocked.iter().map(|r| r.pid.clone()));
    ids.retain(|id| !id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit()));
    ids.sort();
    ids.dedup();
    let sessions = session_rows(c, Some(&ids))?;
    let t = (now * 1e9) as u64;
    let mut texts = Vec::new();
    for r in &sessions {
        let by = if r.blocked_by == "0" {
            String::new()
        } else {
            r.blocked_by.clone()
        };
        let wait = if by.is_empty() {
            String::new()
        } else {
            wait_name(&r.wait)
        };
        if !r.query.is_empty() && !r.text.is_empty() {
            texts.push((r.query.clone(), r.text.clone(), r.database.clone()));
        }
        lines.push(LogLine {
            op: "activity",
            time_ns: t,
            line: format!(
                "datname={} pid={} user={} app={} backend_type=\"client backend\" state={} xact_time={} wait_time={} wait_event_name={} blocked_by_pids=\"[{}]\" queryid={}",
                q(&r.database),
                q(&r.pid),
                q(&r.user),
                q(&r.app),
                q(&r.state),
                q(&go_ms(r.tx_ms)),
                q(&go_ms(r.wait_ms)),
                q(&wait),
                by,
                q(&r.query),
            ),
        });
    }
    // The statements in the tree get their text at once.
    for (id, text, database) in texts {
        associate(d, &id, &text, &database, now, lines);
    }
    Ok(())
}

fn associate(
    d: &mut Dbm,
    id: &str,
    text: &str,
    database: &str,
    now: f64,
    lines: &mut Vec<LogLine>,
) {
    if d.associated.get(id).is_some_and(|at| now - at < 300.0) {
        return;
    }
    d.associated.insert(id.to_string(), now);
    lines.push(LogLine {
        op: "query_association",
        time_ns: (now * 1e9) as u64,
        line: format!(
            "queryid={} querytext={} datname={}",
            q(id),
            q(redact_literals(text.trim()).as_str()),
            q(database)
        ),
    });
}

/// The statement of each busy query hash, literals redacted.
fn details(c: &mut Db, d: &mut Dbm, now: f64, lines: &mut Vec<LogLine>) -> Result<(), String> {
    let rows = c.query(&format!(
        "SELECT TOP 100 LOWER(CONVERT(VARCHAR(18), x.query_hash, 2)), x.stmt, x.db FROM (
           SELECT qs.query_hash, COALESCE(DB_NAME(CONVERT(INT, pa.value)), '') db, qs.total_elapsed_time,
                  SUBSTRING(st.text, qs.statement_start_offset / 2 + 1,
                    CASE WHEN qs.statement_end_offset = -1 THEN 4000 ELSE (qs.statement_end_offset - qs.statement_start_offset) / 2 + 1 END) stmt,
                  ROW_NUMBER() OVER (PARTITION BY qs.query_hash ORDER BY qs.total_elapsed_time DESC) n
           FROM sys.dm_exec_query_stats qs
           CROSS APPLY sys.dm_exec_plan_attributes(qs.plan_handle) pa
           CROSS APPLY sys.dm_exec_sql_text(qs.sql_handle) st
           WHERE pa.attribute = 'dbid' AND CONVERT(INT, pa.value) > 4 AND st.text {NOT_AGENT}) x
         WHERE x.n = 1 ORDER BY x.total_elapsed_time DESC"
    ))?;
    for r in &rows {
        associate(d, &s(r, 0), &s(r, 1), &s(r, 2), now, lines);
    }
    Ok(())
}

/// A showplan RelOp in the hub's plan format: its own cost (its subtree's
/// less its children's), estimated rows, table, index and predicate.
fn rel_op(node: roxmltree::Node) -> serde_json::Value {
    let num = |n: roxmltree::Node, a: &str| n.attribute(a).and_then(|v| v.parse::<f64>().ok());
    // The RelOps directly below this one (inside its operator element).
    let mut children_nodes = Vec::new();
    let mut stack: Vec<roxmltree::Node> = node.children().filter(|c| c.is_element()).collect();
    while let Some(n) = stack.pop() {
        if n.tag_name().name() == "RelOp" {
            children_nodes.push(n);
        } else {
            stack.extend(n.children().filter(|c| c.is_element()));
        }
    }
    children_nodes.sort_by_key(|n| {
        n.attribute("NodeId")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0)
    });
    let subtree = num(node, "EstimatedTotalSubtreeCost").unwrap_or(0.0);
    let below: f64 = children_nodes
        .iter()
        .map(|n| num(*n, "EstimatedTotalSubtreeCost").unwrap_or(0.0))
        .sum();
    let mut details = serde_json::Map::new();
    details.insert(
        "estimatedCost".into(),
        serde_json::json!(((subtree - below).max(0.0) * 10000.0).round() / 10000.0),
    );
    if let Some(rows) = num(node, "EstimateRows") {
        details.insert("estimatedRows".into(), serde_json::json!(rows));
    }
    // This operator's own object and predicate, not its children's.
    let own = |name: &str| {
        let mut stack: Vec<roxmltree::Node> = node.children().filter(|c| c.is_element()).collect();
        while let Some(n) = stack.pop() {
            if n.tag_name().name() == name {
                return Some(n);
            }
            if n.tag_name().name() != "RelOp" {
                stack.extend(n.children().filter(|c| c.is_element()));
            }
        }
        None
    };
    if let Some(obj) = own("Object") {
        let clean = |a: &str| {
            obj.attribute(a)
                .map(|v| v.trim_matches(|c| c == '[' || c == ']').to_string())
        };
        if let Some(t) = clean("Table") {
            details.insert("alias".into(), t.into());
        }
        if let Some(i) = clean("Index") {
            details.insert("keyUsed".into(), i.into());
        }
    }
    if let Some(p) = own("Predicate").or_else(|| own("SeekPredicates")) {
        if let Some(text) = p
            .descendants()
            .find(|n| n.tag_name().name() == "ScalarOperator")
            .and_then(|n| n.attribute("ScalarString"))
        {
            details.insert("condition".into(), redact_literals(text).into());
        }
    }
    let mut out = serde_json::json!({
        "operation": node.attribute("PhysicalOp").unwrap_or("Operator"),
        "details": details,
    });
    let children: Vec<serde_json::Value> = children_nodes.into_iter().map(rel_op).collect();
    if !children.is_empty() {
        out["children"] = serde_json::Value::Array(children);
    }
    out
}

/// The first statement's plan tree of a showplan document.
fn showplan(xml: &str) -> Result<serde_json::Value, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| e.to_string())?;
    let stmt = doc
        .descendants()
        .find(|n| n.tag_name().name() == "StmtSimple")
        .ok_or("no statement in the plan")?;
    let root = stmt
        .descendants()
        .find(|n| n.tag_name().name() == "RelOp")
        .ok_or("no operator in the plan")?;
    Ok(rel_op(root))
}

/// The cached plans of the busiest query hashes (no execution).
fn explain(
    c: &mut Db,
    d: &mut Dbm,
    version: &str,
    now: f64,
    lines: &mut Vec<LogLine>,
) -> Result<(), String> {
    let rows = c.query(&format!(
        "SELECT TOP 50 LOWER(CONVERT(VARCHAR(18), x.query_hash, 2)), x.db, CAST(tp.query_plan AS NVARCHAR(MAX)) FROM (
           SELECT qs.query_hash, qs.plan_handle, qs.statement_start_offset, qs.statement_end_offset, qs.total_elapsed_time,
                  COALESCE(DB_NAME(CONVERT(INT, pa.value)), '') db,
                  ROW_NUMBER() OVER (PARTITION BY qs.query_hash ORDER BY qs.last_execution_time DESC) n
           FROM sys.dm_exec_query_stats qs
           CROSS APPLY sys.dm_exec_plan_attributes(qs.plan_handle) pa
           CROSS APPLY sys.dm_exec_sql_text(qs.sql_handle) st
           WHERE pa.attribute = 'dbid' AND CONVERT(INT, pa.value) > 4 AND st.text {NOT_AGENT}) x
         CROSS APPLY sys.dm_exec_text_query_plan(x.plan_handle, x.statement_start_offset, x.statement_end_offset) tp
         WHERE x.n = 1 AND tp.query_plan IS NOT NULL
         ORDER BY x.total_elapsed_time DESC"
    ))?;
    let mut done = 0;
    for r in &rows {
        if done >= MAX_EXPLAINS {
            break;
        }
        let (hash, db, xml) = (s(r, 0), s(r, 1), s(r, 2));
        if d.explained.get(&hash).is_some_and(|t| now - t < 600.0) {
            continue;
        }
        d.explained.insert(hash.clone(), now);
        done += 1;
        let (status, reason, plan) = match showplan(&xml) {
            Ok(p) => ("success", String::new(), Some(p)),
            Err(e) => ("error", e, None),
        };
        let mut doc = serde_json::json!({
            "metadata": {
                "databaseEngine": "SQL Server",
                "databaseVersion": version,
                "generatedAt": rfc3339(SystemTime::now()),
                "processingResult": status,
                "processingResultReason": reason.chars().take(200).collect::<String>(),
                "queryIdentifier": hash,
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
                q(&db),
                q(&hash),
                base64_encode(doc.to_string().as_bytes())
            ),
        });
    }
    d.explained.retain(|_, t| now - *t < 3600.0);
    Ok(())
}

fn health(c: &mut Db, lines: &mut Vec<LogLine>) {
    let t = (now_secs() * 1e9) as u64;
    let mut check = |name: &str, ok: bool, value: String| {
        lines.push(LogLine {
            op: "health_status",
            time_ns: t,
            line: format!("check={} result=\"{ok}\" value={}", q(name), q(&value)),
        });
    };
    let perms = c
        .query(
            "SELECT CAST(HAS_PERMS_BY_NAME(NULL, NULL, 'VIEW SERVER STATE') AS FLOAT),
                    CAST(HAS_PERMS_BY_NAME(NULL, NULL, 'VIEW ANY DEFINITION') AS FLOAT),
                    CAST(HAS_PERMS_BY_NAME(NULL, NULL, 'CONNECT ANY DATABASE') AS FLOAT)",
        )
        .ok()
        .and_then(|rows| {
            rows.first().map(|r| {
                (
                    f(r, 0) == Some(1.0),
                    f(r, 1) == Some(1.0),
                    f(r, 2) == Some(1.0),
                )
            })
        })
        .unwrap_or_default();
    check("ViewServerState", perms.0, String::new());
    check("ViewAnyDefinition", perms.1, String::new());
    check("ConnectAnyDatabase", perms.2, String::new());
    let stats = c
        .query("SELECT CAST(COUNT(*) AS FLOAT) FROM sys.dm_exec_query_stats")
        .ok()
        .and_then(|rows| rows.first().and_then(|r| f(r, 0)))
        .unwrap_or(0.0);
    check("QueryStatsHasRows", stats > 0.0, format!("{stats}"));
    check(
        "AlloyVersion",
        true,
        format!("artemis-sensor v{}", env!("CARGO_PKG_VERSION")),
    );
}

pub fn dbm_pass(inst: &Instance, d: &mut Dbm) -> Result<(String, Vec<LogLine>), String> {
    let dsn = inst.dsn();
    let mut c = Db::connect(&dsn, &inst.ca_env)?;
    let srv = server(&mut c, &dsn)?;
    let now = now_secs();
    let mut lines = Vec::new();
    samples(&mut c, d, &mut lines)?;
    connected(&mut c, d, now, &mut lines)
        .map_err(|e| crate::log::warn("sql server sessions failed", &[("err", &e)]))
        .ok();
    match session_rows(&mut c, None) {
        Ok(running) => {
            waits(&running, d, &mut lines);
            blocking(&mut c, &running, d, now, &mut lines)
                .map_err(|e| crate::log::warn("sql server blocking failed", &[("err", &e)]))
                .ok();
        }
        Err(e) => crate::log::warn("sql server requests failed", &[("err", &e)]),
    }
    if now - d.last_details >= DETAILS_EVERY {
        d.last_details = now;
        details(&mut c, d, now, &mut lines)
            .map_err(|e| crate::log::warn("sql server query details failed", &[("err", &e)]))
            .ok();
    }
    if now - d.last_explain >= EXPLAIN_EVERY {
        d.last_explain = now;
        explain(&mut c, d, &srv.version, now, &mut lines)
            .map_err(|e| crate::log::warn("sql server plans failed", &[("err", &e)]))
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
    let mut db = Db::connect(&inst.dsn(), &inst.ca_env)?;
    let rows = db.query("SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(64))")?;
    Ok(format!(
        "SQL Server {}",
        rows.first().map(|r| s(r, 0)).unwrap_or_default()
    ))
}

/// Runs setup statements, one by one, as the administrator of `admin_dsn`.
pub fn run_setup(admin_dsn: &str, ca: &str, statements: &[String]) -> Result<(), String> {
    let mut db = Db::connect(admin_dsn, ca)?;
    for statement in statements {
        db.query(statement)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against a local server: ARTEMIS_TEST_MSSQL_DSN trusts its certificate,
    /// which is self-signed.
    #[test]
    #[ignore]
    fn connects_over_tls() {
        let dsn = std::env::var("ARTEMIS_TEST_MSSQL_DSN").unwrap();
        let mut db = Db::connect(&dsn, "").unwrap();
        let rows = db
            .query("SELECT encrypt_option FROM sys.dm_exec_connections WHERE session_id = @@SPID")
            .unwrap();
        assert_eq!(s(&rows[0], 0), "TRUE");
        let checked = dsn.replace(
            "TrustServerCertificate=true",
            "TrustServerCertificate=false",
        );
        assert_ne!(checked, dsn);
        assert!(
            Db::connect(&checked, "").is_err(),
            "trusted a self-signed certificate"
        );
        // With the server's certificate signed by a private CA, that CA is enough.
        if let Ok(pem) = std::env::var("ARTEMIS_TEST_MSSQL_CA") {
            Db::connect(&checked, &pem).unwrap();
        }
    }

    #[test]
    fn waits_read_with_their_group() {
        assert_eq!(wait_name("LCK_M_U"), "Lock:LCK_M_U");
        assert_eq!(wait_name("PAGEIOLATCH_SH"), "Buffer IO:PAGEIOLATCH_SH");
        assert_eq!(wait_name(""), "CPU");
    }

    #[test]
    fn the_instance_label_has_no_credentials() {
        assert_eq!(
            dsn_instance(
                "server=tcp:db.example,1444;user=mon;password=secret;database=shop;encrypt=true"
            ),
            "sqlserver://db.example:1444/shop"
        );
        assert_eq!(
            dsn_instance("Data Source=db;Initial Catalog=x;User ID=mon;Password=p"),
            "sqlserver://db:1433/x"
        );
    }

    #[test]
    fn a_showplan_becomes_the_hub_tree() {
        let xml = r#"<ShowPlanXML xmlns="http://schemas.microsoft.com/sqlserver/2004/07/showplan"><BatchSequence><Batch><Statements>
          <StmtSimple StatementText="select ..."><QueryPlan>
            <RelOp NodeId="0" PhysicalOp="Sort" LogicalOp="Sort" EstimateRows="3" EstimatedTotalSubtreeCost="5.5">
              <Sort><RelOp NodeId="1" PhysicalOp="Hash Match" LogicalOp="Inner Join" EstimateRows="66000" EstimatedTotalSubtreeCost="5.0">
                <Hash>
                  <RelOp NodeId="2" PhysicalOp="Clustered Index Scan" LogicalOp="Clustered Index Scan" EstimateRows="66000" EstimatedTotalSubtreeCost="3.25">
                    <IndexScan><Object Database="[shop]" Schema="[dbo]" Table="[orders]" Index="[PK_orders]" />
                      <Predicate><ScalarOperator ScalarString="[shop].[dbo].[orders].[status]=N'paid'" /></Predicate></IndexScan>
                  </RelOp>
                  <RelOp NodeId="3" PhysicalOp="Clustered Index Scan" LogicalOp="Clustered Index Scan" EstimateRows="5000" EstimatedTotalSubtreeCost="0.25">
                    <IndexScan><Object Database="[shop]" Schema="[dbo]" Table="[customers]" Index="[PK_customers]" /></IndexScan>
                  </RelOp>
                </Hash></RelOp></Sort>
            </RelOp></QueryPlan></StmtSimple></Statements></Batch></BatchSequence></ShowPlanXML>"#;
        let p = showplan(xml).unwrap();
        assert_eq!(p["operation"], "Sort");
        assert_eq!(p["details"]["estimatedCost"], 0.5);
        let join = &p["children"][0];
        assert_eq!(join["operation"], "Hash Match");
        assert_eq!(join["details"]["estimatedCost"], 1.5);
        let scan = &join["children"][0];
        assert_eq!(scan["details"]["alias"], "orders");
        assert_eq!(scan["details"]["keyUsed"], "PK_orders");
        assert_eq!(
            scan["details"]["condition"],
            "[shop].[dbo].[orders].[status]=N?"
        );
        assert!(join["children"][1]["details"].get("condition").is_none());
    }
}
