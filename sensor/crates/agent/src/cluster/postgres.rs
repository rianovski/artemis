//! PostgreSQL, two ways today's agent watches it:
//!
//! - **Metrics** with postgres_exporter's names (Alloy's
//!   `prometheus.exporter.postgres` collectors database, locks, replication,
//!   stat_bgwriter, stat_database, stat_user_tables, statio_user_tables,
//!   stat_statements and long_running_transactions, plus its default
//!   settings, activity, archiver and conflict queries), and Alloy's
//!   `database_observability` table and index stats.
//! - **Database monitoring logs** (`source="dbo"`) with the same `op` values
//!   and logfmt lines as Alloy's `database_observability.postgres`: query
//!   samples and wait events, query text associations, schema details,
//!   EXPLAIN plans and health checks. Artemis Insight' DBM pages read these.
//!
//! Every series and log line carries `server_id`, Alloy's
//! sha256("<system_identifier>:<inet_server_addr>:<inet_server_port>").

use crate::model::{Labels, Out};
use postgres::{Client, NoTls, Row};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Deserialize, Clone)]
pub struct Instance {
    pub instance: String,
    /// Environment variable holding the DSN (`postgresql://user@host:5432/db?...`).
    pub dsn_env: String,
    #[serde(default)]
    pub namespace: String,
    /// Environment variable holding the CA bundle (PEM) a TLS server's
    /// certificate is verified against, or the PEM itself (managed.rs);
    /// empty means the public roots.
    #[serde(default)]
    pub ca_env: String,
    /// The DSN itself, for a database added in Artemis Insight (managed.rs):
    /// held in memory only, never in the environment or on disk.
    #[serde(skip)]
    pub dsn: Option<String>,
}

impl Instance {
    /// The DSN: the managed one, or the environment variable's.
    pub fn dsn(&self) -> String {
        match &self.dsn {
            Some(dsn) => dsn.clone(),
            None => std::env::var(&self.dsn_env).unwrap_or_default(),
        }
    }
}

/// How a DSN's `sslmode` connects, as libpq reads it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Tls {
    /// `disable`, `allow`, `prefer` or none: a plain connection, as before.
    Plain,
    /// `require`: encrypted, the server's certificate not verified (AlloyDB,
    /// Cloud SQL and other servers with a self-signed certificate).
    EncryptOnly,
    /// `verify-ca` and `verify-full`: encrypted, the certificate and host name
    /// verified against `ca_env` or the public roots.
    Verified,
}

/// The DSN's TLS mode, from its last `sslmode=` (URL or key=value form).
fn tls_mode(dsn: &str) -> Tls {
    let mode = dsn
        .split(|c: char| c == '?' || c == '&' || c.is_whitespace())
        .filter_map(|p| p.strip_prefix("sslmode="))
        .next_back()
        .unwrap_or("");
    match mode.trim_matches(['\'', '"']) {
        "require" => Tls::EncryptOnly,
        "verify-ca" | "verify-full" => Tls::Verified,
        _ => Tls::Plain,
    }
}

/// The DSN as a config. The postgres crate knows no `verify-ca` or
/// `verify-full`, so they read as `require`; `tls_mode` keeps the difference.
pub(super) fn parse(dsn: &str) -> Result<postgres::Config, String> {
    let dsn = dsn
        .replace("sslmode=verify-full", "sslmode=require")
        .replace("sslmode=verify-ca", "sslmode=require");
    dsn.parse().map_err(|e: postgres::Error| e.to_string())
}

fn connect(dsn: &str, ca_env: &str) -> Result<Client, String> {
    let mut cfg = parse(dsn)?;
    cfg.connect_timeout(Duration::from_secs(5));
    if cfg.get_application_name().is_none() {
        cfg.application_name("artemis-dbm");
    }
    open(&cfg, tls_mode(dsn), ca_env)
}

/// Connects as the DSN's `sslmode` asks (see `Tls`).
fn open(cfg: &postgres::Config, tls: Tls, ca_env: &str) -> Result<Client, String> {
    let config = match tls {
        Tls::Plain => return cfg.connect(NoTls).map_err(|e| describe(&e)),
        Tls::EncryptOnly => super::dbtls::encrypt_only_config()?,
        Tls::Verified => super::dbtls::client_config(ca_env)?,
    };
    let tls = tokio_postgres_rustls::MakeRustlsConnect::new(config);
    cfg.connect(tls).map_err(|e| describe(&e))
}

/// The error with its cause (the driver's own message is only "error
/// connecting to server").
fn describe(e: &postgres::Error) -> String {
    match std::error::Error::source(e) {
        Some(cause) => format!("{e}: {cause}"),
        None => e.to_string(),
    }
}

fn text(r: &Row, i: usize) -> String {
    r.try_get::<_, Option<String>>(i)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn num(r: &Row, i: usize) -> Option<f64> {
    r.try_get::<_, Option<f64>>(i).ok().flatten()
}

/// What identifies one server: the labels every series carries.
pub struct Server {
    pub id: String,
    pub host_port: String,
    pub version: String,
    pub short_version: String,
}

fn server(c: &mut Client, dsn: &str) -> Result<Server, String> {
    let r = c
        .query_one(
            "SELECT (pg_control_system()).system_identifier::text, host(inet_server_addr()), inet_server_port()::text, version(), current_setting('server_version')",
            &[],
        )
        .map_err(|e| e.to_string())?;
    let raw = format!("{}:{}:{}", text(&r, 0), text(&r, 1), text(&r, 2));
    let digest = ring::digest::digest(&ring::digest::SHA256, raw.as_bytes());
    let cfg = parse(dsn)?;
    let host = match cfg.get_hosts().first() {
        Some(postgres::config::Host::Tcp(h)) => h.clone(),
        _ => String::new(),
    };
    let port = cfg.get_ports().first().copied().unwrap_or(5432);
    let short = text(&r, 4)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();
    let parts: Vec<&str> = short.split('.').collect();
    let short_version = match parts.as_slice() {
        [a, b] => format!("{a}.{b}.0"),
        [a, b, c, ..] => format!("{a}.{b}.{c}"),
        _ => short.clone(),
    };
    Ok(Server {
        id: digest.as_ref().iter().map(|b| format!("{b:02x}")).collect(),
        host_port: format!("{host}:{port}"),
        version: text(&r, 3),
        short_version,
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

const LOCK_MODES: [&str; 9] = [
    "accessexclusivelock",
    "accesssharelock",
    "exclusivelock",
    "rowexclusivelock",
    "rowsharelock",
    "sharelock",
    "sharerowexclusivelock",
    "shareupdateexclusivelock",
    "sireadlock",
];

/// pg_settings units → (suffix, factor to seconds or bytes).
fn setting_unit(unit: &str) -> Option<(&'static str, f64)> {
    Some(match unit {
        "" => ("", 1.0),
        "ms" => ("_seconds", 0.001),
        "s" => ("_seconds", 1.0),
        "min" => ("_seconds", 60.0),
        "h" => ("_seconds", 3600.0),
        "d" => ("_seconds", 86400.0),
        "B" => ("_bytes", 1.0),
        "kB" => ("_bytes", 1024.0),
        "MB" => ("_bytes", 1024.0 * 1024.0),
        "GB" => ("_bytes", 1024.0 * 1024.0 * 1024.0),
        "TB" => ("_bytes", 1024f64.powi(4)),
        u => {
            // "8kB", "16MB" and the like.
            let digits: String = u.chars().take_while(|c| c.is_ascii_digit()).collect();
            let n: f64 = digits.parse().ok()?;
            let (_, f) = setting_unit(&u[digits.len()..])?;
            ("_bytes", n * f)
        }
    })
}

type Collector = fn(&mut Client, &mut Emit, &Server) -> Result<(), String>;

fn database(c: &mut Client, e: &mut Emit, _: &Server) -> Result<(), String> {
    for r in c
        .query("SELECT datname::text, pg_database_size(datname)::float8, datconnlimit::float8 FROM pg_database", &[])
        .map_err(|x| x.to_string())?
    {
        let l = [("datname", text(&r, 0))];
        e.g("pg_database_size_bytes", &l, num(&r, 1));
        e.g("pg_database_connection_limit", &l, num(&r, 2));
    }
    Ok(())
}

fn locks(c: &mut Client, e: &mut Emit, _: &Server) -> Result<(), String> {
    let rows = c
        .query(
            "SELECT d.datname::text, lower(m.mode), count(l.*)::float8 FROM pg_database d
             CROSS JOIN (VALUES ('AccessExclusiveLock'),('AccessShareLock'),('ExclusiveLock'),('RowExclusiveLock'),('RowShareLock'),
                 ('ShareLock'),('ShareRowExclusiveLock'),('ShareUpdateExclusiveLock'),('SIReadLock')) AS m(mode)
             LEFT JOIN pg_locks l ON l.database = d.oid AND l.mode = m.mode
             GROUP BY d.datname, m.mode",
            &[],
        )
        .map_err(|x| x.to_string())?;
    for r in rows {
        e.g(
            "pg_locks_count",
            &[("datname", text(&r, 0)), ("mode", text(&r, 1))],
            num(&r, 2),
        );
    }
    let _ = LOCK_MODES;
    Ok(())
}

fn replication(c: &mut Client, e: &mut Emit, _: &Server) -> Result<(), String> {
    let r = c
        .query_one(
            "SELECT pg_is_in_recovery()::int::float8,
                CASE WHEN NOT pg_is_in_recovery() OR pg_last_wal_receive_lsn() = pg_last_wal_replay_lsn() THEN 0
                     ELSE GREATEST(0, EXTRACT(EPOCH FROM (now() - pg_last_xact_replay_timestamp()))) END::float8,
                COALESCE(EXTRACT(EPOCH FROM (now() - pg_last_xact_replay_timestamp())), 0)::float8",
            &[],
        )
        .map_err(|x| x.to_string())?;
    e.g("pg_replication_is_replica", &[], num(&r, 0));
    e.g("pg_replication_lag_seconds", &[], num(&r, 1));
    e.g(
        "pg_replication_last_replay_seconds",
        &[],
        if num(&r, 0) == Some(1.0) {
            num(&r, 2)
        } else {
            Some(0.0)
        },
    );
    Ok(())
}

fn stat_bgwriter(c: &mut Client, e: &mut Emit, _: &Server) -> Result<(), String> {
    // PostgreSQL 17 moved the checkpoint columns to pg_stat_checkpointer.
    let v17 = c
        .query_one(
            "SELECT current_setting('server_version_num')::int >= 170000",
            &[],
        )
        .map(|r| r.get::<_, bool>(0))
        .unwrap_or(false);
    let sql = if v17 {
        "SELECT c.num_timed::float8, c.num_requested::float8, c.write_time::float8, c.sync_time::float8, c.buffers_written::float8,
                b.buffers_clean::float8, b.maxwritten_clean::float8, 0::float8, 0::float8, b.buffers_alloc::float8, EXTRACT(EPOCH FROM b.stats_reset)::float8
         FROM pg_stat_bgwriter b, pg_stat_checkpointer c"
    } else {
        "SELECT checkpoints_timed::float8, checkpoints_req::float8, checkpoint_write_time::float8, checkpoint_sync_time::float8,
                buffers_checkpoint::float8, buffers_clean::float8, maxwritten_clean::float8, buffers_backend::float8,
                buffers_backend_fsync::float8, buffers_alloc::float8, EXTRACT(EPOCH FROM stats_reset)::float8 FROM pg_stat_bgwriter"
    };
    let r = c.query_one(sql, &[]).map_err(|x| x.to_string())?;
    for (i, name) in [
        "checkpoints_timed_total",
        "checkpoints_req_total",
        "checkpoint_write_time_total",
        "checkpoint_sync_time_total",
        "buffers_checkpoint_total",
        "buffers_clean_total",
        "maxwritten_clean_total",
        "buffers_backend_total",
        "buffers_backend_fsync_total",
        "buffers_alloc_total",
        "stats_reset_total",
    ]
    .iter()
    .enumerate()
    {
        e.g(&format!("pg_stat_bgwriter_{name}"), &[], num(&r, i));
    }
    Ok(())
}

const STAT_DATABASE: [&str; 16] = [
    "numbackends",
    "xact_commit",
    "xact_rollback",
    "blks_read",
    "blks_hit",
    "tup_returned",
    "tup_fetched",
    "tup_inserted",
    "tup_updated",
    "tup_deleted",
    "conflicts",
    "temp_files",
    "temp_bytes",
    "deadlocks",
    "blk_read_time",
    "blk_write_time",
];

fn stat_database(c: &mut Client, e: &mut Emit, _: &Server) -> Result<(), String> {
    let cols: Vec<String> = STAT_DATABASE
        .iter()
        .map(|c| format!("{c}::float8"))
        .collect();
    let sql = format!(
        "SELECT datid::text, datname::text, {}, EXTRACT(EPOCH FROM stats_reset)::float8, (active_time / 1000)::float8 FROM pg_stat_database WHERE datname IS NOT NULL",
        cols.join(", ")
    );
    for r in c.query(sql.as_str(), &[]).map_err(|x| x.to_string())? {
        let l = [("datid", text(&r, 0)), ("datname", text(&r, 1))];
        for (i, col) in STAT_DATABASE.iter().enumerate() {
            e.g(&format!("pg_stat_database_{col}"), &l, num(&r, 2 + i));
        }
        e.g(
            "pg_stat_database_stats_reset",
            &l,
            Some(num(&r, 2 + STAT_DATABASE.len()).unwrap_or(0.0)),
        );
        e.g(
            "pg_stat_database_active_time_seconds_total",
            &l,
            num(&r, 3 + STAT_DATABASE.len()),
        );
    }
    Ok(())
}

const USER_TABLES: [&str; 14] = [
    "seq_scan",
    "seq_tup_read",
    "idx_scan",
    "idx_tup_fetch",
    "n_tup_ins",
    "n_tup_upd",
    "n_tup_del",
    "n_tup_hot_upd",
    "n_live_tup",
    "n_dead_tup",
    "n_mod_since_analyze",
    "vacuum_count",
    "autovacuum_count",
    "analyze_count",
];

fn stat_user_tables(c: &mut Client, e: &mut Emit, _: &Server) -> Result<(), String> {
    let cols: Vec<String> = USER_TABLES
        .iter()
        .map(|c| format!("COALESCE({c}, 0)::float8"))
        .collect();
    let sql = format!(
        "SELECT current_database()::text, schemaname::text, relname::text, {},
            COALESCE(autoanalyze_count, 0)::float8,
            COALESCE(EXTRACT(EPOCH FROM last_vacuum), 0)::float8, COALESCE(EXTRACT(EPOCH FROM last_autovacuum), 0)::float8,
            COALESCE(EXTRACT(EPOCH FROM last_analyze), 0)::float8, COALESCE(EXTRACT(EPOCH FROM last_autoanalyze), 0)::float8,
            pg_indexes_size(relid)::float8, pg_table_size(relid)::float8
         FROM pg_stat_user_tables",
        cols.join(", ")
    );
    for r in c.query(sql.as_str(), &[]).map_err(|x| x.to_string())? {
        let l = [
            ("datname", text(&r, 0)),
            ("schemaname", text(&r, 1)),
            ("relname", text(&r, 2)),
        ];
        for (i, col) in USER_TABLES.iter().enumerate() {
            e.g(&format!("pg_stat_user_tables_{col}"), &l, num(&r, 3 + i));
        }
        let n = 3 + USER_TABLES.len();
        for (i, name) in [
            "autoanalyze_count",
            "last_vacuum",
            "last_autovacuum",
            "last_analyze",
            "last_autoanalyze",
            "index_size_bytes",
            "table_size_bytes",
        ]
        .iter()
        .enumerate()
        {
            e.g(&format!("pg_stat_user_tables_{name}"), &l, num(&r, n + i));
        }
    }
    Ok(())
}

fn statio_user_tables(c: &mut Client, e: &mut Emit, _: &Server) -> Result<(), String> {
    let cols = [
        "heap_blks_read",
        "heap_blks_hit",
        "idx_blks_read",
        "idx_blks_hit",
        "toast_blks_read",
        "toast_blks_hit",
        "tidx_blks_read",
        "tidx_blks_hit",
    ];
    let names = [
        "heap_blocks_read",
        "heap_blocks_hit",
        "idx_blocks_read",
        "idx_blocks_hit",
        "toast_blocks_read",
        "toast_blocks_hit",
        "tidx_blocks_read",
        "tidx_blocks_hit",
    ];
    let sel: Vec<String> = cols
        .iter()
        .map(|c| format!("COALESCE({c}, 0)::float8"))
        .collect();
    let sql = format!("SELECT current_database()::text, schemaname::text, relname::text, {} FROM pg_statio_user_tables", sel.join(", "));
    for r in c.query(sql.as_str(), &[]).map_err(|x| x.to_string())? {
        let l = [
            ("datname", text(&r, 0)),
            ("schemaname", text(&r, 1)),
            ("relname", text(&r, 2)),
        ];
        for (i, name) in names.iter().enumerate() {
            e.g(&format!("pg_statio_user_tables_{name}"), &l, num(&r, 3 + i));
        }
    }
    Ok(())
}

/// How many statements each database always sends, by total time. Ranked per
/// database: one busy database would otherwise take every place and the
/// others' statements never show.
const STATEMENTS_PER_DB: usize = 50;
/// What an instance sends at most, with every statement that ran lately: the
/// hub matches a trace's query against these, and a request's query is mostly
/// a cheap one that total time never ranks (2026-12-23: one database's
/// 100 heaviest statements were 127 of the 1530 calls it answered).
const STATEMENTS_MAX: usize = 2000;
/// How long a statement is sent after it last ran: the hub looks back a day.
const STATEMENT_KEPT: f64 = 86400.0;
/// The same for the statements explained each round (each is an EXPLAIN).
const EXPLAINS_PER_DB: u32 = 10;
const EXPLAINS_MAX: u32 = 50;

/// Users whose statements are not an application's: our own monitoring user
/// (the hub hides it too) and the ones a cloud provider runs its service as.
const INTERNAL_USERS: &[&str] = &[
    "artemis_monitor",
    "alloydbadmin",
    "azuresu",
    "cloudsqladmin",
    "cloudsqlagent",
    "rdsadmin",
];

/// pg_stat_statements with each statement's rank in its database (`rank`),
/// those matching `filter` (a condition on `s`) only, without the internal
/// users' statements.
fn ranked_statements(filter: &str) -> String {
    let internal = INTERNAL_USERS
        .iter()
        .map(|u| format!("'{u}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "(SELECT s.*, ROW_NUMBER() OVER (PARTITION BY s.dbid ORDER BY s.total_exec_time DESC) AS rank
          FROM pg_stat_statements s
          WHERE {filter} AND s.userid NOT IN (SELECT oid FROM pg_roles WHERE rolname IN ({internal})))"
    )
}

/// A statement: (user, database, query id).
type StatementKey = (String, String, String);

/// What pg_stat_statements counts of one statement.
#[derive(Clone, Copy, Default)]
struct Counts {
    calls: f64,
    secs: f64,
    rows: f64,
    read_secs: f64,
    write_secs: f64,
}

/// Every statement's counts. Without the texts (`showtext` false): those are
/// read from a file, which is the slow part of the view. A statement run both
/// at top level and in a function has a row for each, added up here.
fn read_statements(c: &mut Client) -> Result<HashMap<StatementKey, Counts>, String> {
    let sql = |read: &str, write: &str| {
        format!(
            "SELECT pg_get_userbyid(s.userid)::text, d.datname::text, s.queryid::text, s.calls::float8, (s.total_exec_time / 1000)::float8, s.rows::float8,
                (s.{read} / 1000)::float8, (s.{write} / 1000)::float8
             FROM pg_stat_statements(false) s JOIN pg_database d ON d.oid = s.dbid WHERE s.queryid IS NOT NULL"
        )
    };
    let rows = c
        .query(
            sql("shared_blk_read_time", "shared_blk_write_time").as_str(),
            &[],
        )
        // Before PostgreSQL 17 the block times are blk_read_time/blk_write_time.
        .or_else(|_| c.query(sql("blk_read_time", "blk_write_time").as_str(), &[]))
        .map_err(|x| x.to_string())?;
    let mut out: HashMap<StatementKey, Counts> = HashMap::with_capacity(rows.len());
    for r in rows {
        let n = |i| num(&r, i).unwrap_or(0.0);
        let t = out
            .entry((text(&r, 0), text(&r, 1), text(&r, 2)))
            .or_default();
        t.calls += n(3);
        t.secs += n(4);
        t.rows += n(5);
        t.read_secs += n(6);
        t.write_secs += n(7);
    }
    Ok(out)
}

/// Which statements ran lately, learned from one pass to the next.
#[derive(Default)]
struct Recent {
    calls: HashMap<StatementKey, f64>,
    /// When a statement was last seen to have run (epoch seconds).
    ran: HashMap<StatementKey, f64>,
}

impl Recent {
    /// The statements to send: each database's heaviest, then those that ran
    /// in the last day, the latest first.
    fn choose(&mut self, all: &HashMap<StatementKey, Counts>, now: f64) -> HashSet<StatementKey> {
        let first = self.calls.is_empty();
        self.ran
            .retain(|k, t| now - *t < STATEMENT_KEPT && all.contains_key(k));
        let mut by_db: HashMap<&str, Vec<(&StatementKey, f64)>> = HashMap::new();
        for (key, n) in all {
            if INTERNAL_USERS.contains(&key.0.as_str()) {
                continue;
            }
            let ran = match self.calls.get(key) {
                Some(before) => *before != n.calls,
                None => !first,
            };
            if ran {
                self.ran.insert(key.clone(), now);
            }
            by_db.entry(&key.1).or_default().push((key, n.secs));
        }
        self.calls = all.iter().map(|(k, n)| (k.clone(), n.calls)).collect();
        // (rank in its database, statement): every database gets its share first.
        let mut heaviest: Vec<(usize, &StatementKey)> = Vec::new();
        for list in by_db.values_mut() {
            list.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
            heaviest.extend(
                list.iter()
                    .take(STATEMENTS_PER_DB)
                    .enumerate()
                    .map(|(i, (k, _))| (i, *k)),
            );
        }
        heaviest.sort();
        let mut out: HashSet<StatementKey> = heaviest
            .into_iter()
            .take(STATEMENTS_MAX)
            .map(|(_, k)| k.clone())
            .collect();
        let mut ran: Vec<(&StatementKey, f64)> = self.ran.iter().map(|(k, t)| (k, *t)).collect();
        ran.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        for (key, _) in ran {
            if out.len() >= STATEMENTS_MAX {
                break;
            }
            out.insert(key.clone());
        }
        out
    }
}

/// The chosen statements' numbers, and every statement's calls and time per
/// user and database, so Queries/s and average latency cover the whole server.
fn statements(c: &mut Client, e: &mut Emit, state: &mut State, now: f64) -> Result<(), String> {
    let all = read_statements(c)?;
    let mut chosen: Vec<StatementKey> = state.recent.choose(&all, now).into_iter().collect();
    chosen.sort();
    for key in chosen {
        let n = all[&key];
        let l = [("user", key.0), ("datname", key.1), ("queryid", key.2)];
        e.g("pg_stat_statements_calls_total", &l, Some(n.calls));
        e.g("pg_stat_statements_seconds_total", &l, Some(n.secs));
        e.g("pg_stat_statements_rows_total", &l, Some(n.rows));
        e.g(
            "pg_stat_statements_block_read_seconds_total",
            &l,
            Some(n.read_secs),
        );
        e.g(
            "pg_stat_statements_block_write_seconds_total",
            &l,
            Some(n.write_secs),
        );
    }
    add_statements(
        state,
        all.into_iter()
            .map(|(k, n)| (k, (n.calls, n.secs)))
            .collect(),
    );
    for ((user, db), (calls, secs)) in &state.all {
        let l = [("user", user.clone()), ("datname", db.clone())];
        e.g("pg_stat_statements_all_calls_total", &l, Some(*calls));
        e.g("pg_stat_statements_all_seconds_total", &l, Some(*secs));
    }
    Ok(())
}

fn long_running(c: &mut Client, e: &mut Emit, _: &Server) -> Result<(), String> {
    let r = c
        .query_one(
            "SELECT count(*)::float8, COALESCE(MAX(EXTRACT(EPOCH FROM clock_timestamp() - xact_start)), 0)::float8
             FROM pg_stat_activity WHERE state IS DISTINCT FROM 'idle' AND query NOT LIKE 'autovacuum:%' AND pg_stat_activity.xact_start IS NOT NULL",
            &[],
        )
        .map_err(|x| x.to_string())?;
    e.g("pg_long_running_transactions", &[], num(&r, 0));
    e.g(
        "pg_long_running_transactions_oldest_timestamp_seconds",
        &[],
        num(&r, 1),
    );
    Ok(())
}

const COLLECTORS: &[(&str, Collector)] = &[
    ("database", database),
    ("locks", locks),
    ("long_running_transactions", long_running),
    ("replication", replication),
    ("stat_bgwriter", stat_bgwriter),
    ("stat_database", stat_database),
    ("stat_user_tables", stat_user_tables),
    ("statio_user_tables", statio_user_tables),
];

/// postgres_exporter's always-on queries, labelled with `server`.
fn defaults(c: &mut Client, e: &mut Emit, s: &Server) {
    let server = || ("server", s.host_port.clone());
    if let Ok(rows) = c.query("SELECT name, setting, COALESCE(unit, ''), vartype FROM pg_settings WHERE vartype IN ('bool', 'integer', 'real')", &[]) {
        for r in rows {
            let (name, setting, unit, vartype) = (text(&r, 0), text(&r, 1), text(&r, 2), text(&r, 3));
            let value = if vartype == "bool" {
                Some(if setting == "on" { 1.0 } else { 0.0 })
            } else {
                setting.parse::<f64>().ok()
            };
            let Some((suffix, factor)) = setting_unit(&unit) else { continue };
            let v = value.map(|v| if v == -1.0 { v } else { v * factor });
            e.g(&format!("pg_settings_{}{suffix}", name.replace('.', "_")), &[server()], v);
        }
    }
    // postgres_exporter's own stat_activity collector: every database and
    // state, zero when nothing is in it.
    if let Ok(rows) = c.query(
        "SELECT d.datname::text, s.state, count(a.pid)::float8,
            COALESCE(MAX(EXTRACT(EPOCH FROM now() - a.xact_start)), 0)::float8
         FROM (VALUES ('active'),('idle'),('idle in transaction'),('idle in transaction (aborted)'),
             ('fastpath function call'),('disabled')) AS s(state)
         CROSS JOIN pg_database d
         LEFT JOIN pg_stat_activity a ON a.datname = d.datname AND a.state = s.state
         GROUP BY 1, 2",
        &[],
    ) {
        for r in rows {
            let l = [("datname", text(&r, 0)), ("state", text(&r, 1)), server()];
            e.g("pg_stat_activity_count", &l, num(&r, 2));
            e.g("pg_stat_activity_max_tx_duration", &l, num(&r, 3));
        }
    }
    if let Ok(rows) = c.query(
        "SELECT d.datname::text, COALESCE(a.state, ''), COALESCE(a.usename::text, ''), COALESCE(a.application_name, ''), COALESCE(a.backend_type, ''),
            COALESCE(a.wait_event_type, ''), COALESCE(a.wait_event, ''), count(a.pid)::float8,
            COALESCE(MAX(EXTRACT(EPOCH FROM now() - a.xact_start)), 0)::float8
         FROM pg_database d JOIN pg_stat_activity a ON a.datname = d.datname
         GROUP BY 1, 2, 3, 4, 5, 6, 7",
        &[],
    ) {
        for r in rows {
            let l = [
                ("datname", text(&r, 0)),
                ("state", text(&r, 1)),
                ("usename", text(&r, 2)),
                ("application_name", text(&r, 3)),
                ("backend_type", text(&r, 4)),
                ("wait_event_type", text(&r, 5)),
                ("wait_event", text(&r, 6)),
                server(),
            ];
            e.g("pg_stat_activity_count", &l, num(&r, 7));
            e.g("pg_stat_activity_max_tx_duration", &l, num(&r, 8));
        }
    }
    if let Ok(r) = c.query_one(
        "SELECT archived_count::float8, failed_count::float8,
            COALESCE(EXTRACT(EPOCH FROM now() - last_archived_time), 0)::float8 FROM pg_stat_archiver",
        &[],
    ) {
        e.g("pg_stat_archiver_archived_count", &[server()], num(&r, 0));
        e.g("pg_stat_archiver_failed_count", &[server()], num(&r, 1));
        e.g("pg_stat_archiver_last_archive_age", &[server()], num(&r, 2));
    }
    if let Ok(rows) = c.query(
        "SELECT datid::text, datname::text, confl_tablespace::float8, confl_lock::float8, confl_snapshot::float8, confl_bufferpin::float8,
            confl_deadlock::float8, COALESCE((to_jsonb(c) ->> 'confl_active_logicalslot')::float8, 0)
         FROM pg_stat_database_conflicts c",
        &[],
    ) {
        for r in rows {
            let l = [("datid", text(&r, 0)), ("datname", text(&r, 1)), server()];
            for (i, name) in ["confl_tablespace", "confl_lock", "confl_snapshot", "confl_bufferpin", "confl_deadlock", "confl_active_logicalslot"].iter().enumerate() {
                e.g(&format!("pg_stat_database_conflicts_{name}"), &l, num(&r, 2 + i));
            }
        }
    }
    e.g(
        "pg_static",
        &[
            ("short_version", s.short_version.clone()),
            ("version", s.version.clone()),
            server(),
        ],
        Some(1.0),
    );
}

/// Most databases one server holds, read for table and index stats each pass.
const TABLE_DATABASES_MAX: usize = 20;

/// pg_stat_user_tables and pg_statio_user_tables only show the database a
/// session is connected to. The DSN names one database, so every other
/// database on the server is visited for its tables and indexes, as `explain`
/// does for plans. A database the monitoring user may not connect to is
/// skipped.
fn other_databases(dsn: &str, ca_env: &str, c: &mut Client, e: &mut Emit, s: &Server) {
    let Ok(rows) = c.query(
        "SELECT datname::text FROM pg_database
         WHERE NOT datistemplate AND datallowconn AND datname <> current_database()
           AND has_database_privilege(datname, 'CONNECT')
         ORDER BY datname",
        &[],
    ) else {
        return;
    };
    let Ok(base) = parse(dsn) else { return };
    for r in rows.iter().take(TABLE_DATABASES_MAX) {
        let db = text(r, 0);
        let mut cfg = base.clone();
        cfg.dbname(&db);
        cfg.connect_timeout(Duration::from_secs(5));
        let Ok(mut dc) = open(&cfg, tls_mode(dsn), ca_env) else {
            crate::log::warn("postgres database skipped", &[("database", &db)]);
            continue;
        };
        if let Err(err) = stat_user_tables(&mut dc, e, s) {
            crate::log::warn(
                "postgres tables failed",
                &[("database", &db), ("err", &err)],
            );
        }
        let _ = statio_user_tables(&mut dc, e, s);
        dbo_stats(&mut dc, e);
    }
}

/// Alloy's database_observability table and index stats.
fn dbo_stats(c: &mut Client, e: &mut Emit) {
    if let Ok(rows) = c.query(
        "SELECT current_database()::text, schemaname::text, relname::text, COALESCE(n_live_tup, 0)::float8, COALESCE(seq_scan, 0)::float8, COALESCE(idx_scan, 0)::float8
         FROM pg_stat_user_tables",
        &[],
    ) {
        for r in rows {
            let l = [("datname", text(&r, 0)), ("schemaname", text(&r, 1)), ("relname", text(&r, 2))];
            e.g("database_observability_pg_table_stats_row_count", &l, num(&r, 3));
            e.g("database_observability_pg_table_stats_seq_scan_total", &l, num(&r, 4));
            e.g("database_observability_pg_table_stats_idx_scan_total", &l, num(&r, 5));
        }
    }
    if let Ok(rows) = c.query(
        "SELECT current_database()::text, s.schemaname::text, s.relname::text, s.indexrelname::text, COALESCE(s.idx_scan, 0)::float8,
            pg_relation_size(s.indexrelid)::float8, i.indisunique::text, i.indisprimary::text, (i.indpred IS NOT NULL)::text
         FROM pg_stat_user_indexes s JOIN pg_index i ON i.indexrelid = s.indexrelid",
        &[],
    ) {
        for r in rows {
            let l = [("datname", text(&r, 0)), ("schemaname", text(&r, 1)), ("relname", text(&r, 2)), ("indexrelname", text(&r, 3))];
            e.g("database_observability_pg_index_stats_idx_scan_total", &l, num(&r, 4));
            let mut sl = l.to_vec();
            sl.extend([("is_unique", text(&r, 6)), ("is_primary", text(&r, 7)), ("is_partial", text(&r, 8))]);
            e.g("database_observability_pg_index_stats_size_bytes", &sl, num(&r, 5));
        }
    }
}

pub struct State {
    scrapes: f64,
    /// Every statement's calls and seconds at the last pass, by (user, database, queryid).
    statements: HashMap<(String, String, String), (f64, f64)>,
    /// Calls and seconds of every statement since the agent started, by (user, database).
    all: BTreeMap<(String, String), (f64, f64)>,
    recent: Recent,
}

impl Default for State {
    fn default() -> Self {
        State {
            scrapes: 0.0,
            statements: HashMap::new(),
            all: BTreeMap::new(),
            recent: Recent::default(),
        }
    }
}

/// Adds one pass of pg_stat_statements rows to the running totals. A statement's
/// growth since the last pass counts; one first seen after the first pass counts
/// whole (it ran since then); one whose counters went back (reset, or evicted and
/// seen again) counts what it shows now. The totals never go down, unlike a sum
/// of pg_stat_statements, which drops when an entry is evicted.
/// A statement (database, user, query id) and its (calls, seconds).
type StatementRow = ((String, String, String), (f64, f64));

fn add_statements(state: &mut State, rows: Vec<StatementRow>) {
    let first = state.statements.is_empty();
    let mut seen = HashMap::with_capacity(rows.len());
    for (key, (calls, secs)) in rows {
        let (dc, ds) = match state.statements.get(&key) {
            Some(&(pc, ps)) if calls >= pc => (calls - pc, (secs - ps).max(0.0)),
            Some(_) => (calls, secs),
            None if first => (0.0, 0.0),
            None => (calls, secs),
        };
        let t = state
            .all
            .entry((key.0.clone(), key.1.clone()))
            .or_insert((0.0, 0.0));
        t.0 += dc;
        t.1 += ds;
        seen.insert(key, (calls, secs));
    }
    state.statements = seen;
}

fn epoch_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|x| x.as_secs_f64())
        .unwrap_or(0.0)
}

/// How long a collector took and whether it worked.
fn collected(e: &mut Emit, name: &str, t: Instant, result: Result<(), String>) {
    if let Err(err) = &result {
        crate::log::warn(
            "postgres collector failed",
            &[("collector", name), ("err", err)],
        );
    }
    let l = [("collector", name.to_string())];
    e.g(
        "pg_scrape_collector_duration_seconds",
        &l,
        Some(t.elapsed().as_secs_f64()),
    );
    e.g(
        "pg_scrape_collector_success",
        &l,
        Some(if result.is_ok() { 1.0 } else { 0.0 }),
    );
}

pub fn collect(inst: &Instance, project: &str, state: &mut State, out: &mut Out) {
    let started = Instant::now();
    let mut base: Labels = vec![
        ("component", "dbm".into()),
        ("project", project.to_string()),
        ("db_instance", inst.instance.clone()),
        ("db_system", "postgresql".into()),
        ("namespace", inst.namespace.clone()),
    ];
    let dsn = inst.dsn();
    let before = out.series();
    state.scrapes += 1.0;
    let conn = connect(&dsn, &inst.ca_env).and_then(|mut c| server(&mut c, &dsn).map(|s| (c, s)));
    let up = match conn {
        Ok((mut c, s)) => {
            base.push(("server_id", s.id.clone()));
            let mut e = Emit {
                out: &mut *out,
                base: base.clone(),
            };
            for (name, collector) in COLLECTORS {
                let t = Instant::now();
                let result = collector(&mut c, &mut e, &s);
                collected(&mut e, name, t, result);
            }
            let t = Instant::now();
            let result = statements(&mut c, &mut e, state, epoch_seconds());
            collected(&mut e, "stat_statements", t, result);
            defaults(&mut c, &mut e, &s);
            dbo_stats(&mut c, &mut e);
            other_databases(&dsn, &inst.ca_env, &mut c, &mut e, &s);
            e.g(
                "database_observability_connection_info",
                &[
                    // Today's database_observability says "unknown" when the
                    // host is not a cloud database, and reads the version as a
                    // number ("16.10" → "16.1").
                    ("db_instance_identifier", "unknown".into()),
                    ("engine", "postgres".into()),
                    ("engine_version", engine_version(&s.short_version)),
                    ("provider_account", "unknown".into()),
                    ("provider_name", "unknown".into()),
                    ("provider_region", "unknown".into()),
                ],
                Some(1.0),
            );
            e.g(
                "database_observability_logs_processing_enabled",
                &[],
                Some(0.0),
            );
            e.g(
                "database_observability_pg_error_log_parse_failures_total",
                &[],
                Some(0.0),
            );
            1.0
        }
        Err(err) => {
            crate::log::warn(
                "postgres unreachable",
                &[("instance", &inst.instance), ("err", &err)],
            );
            0.0
        }
    };
    let mut e = Emit {
        out: &mut *out,
        base: base.clone(),
    };
    e.g("pg_up", &[], Some(up));
    e.g(
        "pg_exporter_last_scrape_duration_seconds",
        &[],
        Some(started.elapsed().as_secs_f64()),
    );
    e.g("pg_exporter_last_scrape_error", &[], Some(1.0 - up));
    e.g("pg_exporter_scrapes_total", &[], Some(state.scrapes));
    let samples = (out.series() - before) as f64;
    let mut e = Emit {
        out: &mut *out,
        base,
    };
    e.g("up", &[], Some(1.0));
    e.g(
        "scrape_duration_seconds",
        &[],
        Some(started.elapsed().as_secs_f64()),
    );
    e.g("scrape_samples_scraped", &[], Some(samples));
    e.g("scrape_samples_post_metric_relabeling", &[], Some(samples));
    e.g("scrape_series_added", &[], Some(0.0));
}

// --- Database monitoring logs ---

/// One log line for the hub: its `op`, the time and the logfmt text.
pub struct LogLine {
    pub op: &'static str,
    pub time_ns: u64,
    pub line: String,
}

fn q(s: &str) -> String {
    format!("{s:?}")
}

fn go_duration(d: Duration) -> String {
    // Go's Duration.String(): "538µs", "1.5s", "2m3s".
    let ns = d.as_nanos();
    if ns == 0 {
        return "0s".into();
    }
    if ns < 1_000 {
        return format!("{ns}ns");
    }
    if ns < 1_000_000 {
        return trim(format!("{:.3}", ns as f64 / 1e3)) + "µs";
    }
    if ns < 1_000_000_000 {
        return trim(format!("{:.6}", ns as f64 / 1e6)) + "ms";
    }
    let secs = d.as_secs_f64();
    let h = (secs / 3600.0).floor();
    let m = ((secs - h * 3600.0) / 60.0).floor();
    let s = secs - h * 3600.0 - m * 60.0;
    let sec = trim(format!("{s:.9}")) + "s";
    match (h as u64, m as u64) {
        (0, 0) => sec,
        (0, m) => format!("{m}m{sec}"),
        (h, m) => format!("{h}h{m}m{sec}"),
    }
}

fn trim(s: String) -> String {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

#[derive(Clone)]
struct Sample {
    datname: String,
    pid: i32,
    leader_pid: String,
    user: String,
    app: String,
    client: String,
    backend_type: String,
    state: String,
    xid: i64,
    xmin: i64,
    xact_start: Option<f64>,
    query_start: Option<f64>,
    queryid: i64,
    last_seen: f64,
    ended: bool,
    waits: Vec<Wait>,
    /// The trace that ran the statement, from its sqlcommenter comment.
    trace: Option<(String, String)>,
}

#[derive(Clone)]
struct Wait {
    kind: String,
    event: String,
    blocked_by: Vec<i32>,
    started: f64,
    last: f64,
}

/// The DBM loop's memory between cycles.
#[derive(Default)]
pub struct Dbm {
    active: HashMap<(i32, i64, i64), Sample>,
    idle_emitted: HashMap<(i32, i64, i64), f64>,
    last_details: f64,
    last_schema: HashMap<String, f64>,
    last_explain: f64,
    /// Per explained statement: its calls then, and when (epoch seconds).
    explain_calls: HashMap<i64, (f64, f64)>,
    last_health: f64,
    associated: HashMap<String, f64>,
    recent: Recent,
    last_activity: f64,
}

const DETAILS_EVERY: f64 = 60.0;
const SCHEMA_EVERY: f64 = 600.0;
const EXPLAIN_EVERY: f64 = 60.0;
const HEALTH_EVERY: f64 = 3600.0;
/// Under the 20 minutes the hub looks back first for a text.
const ASSOCIATE_EVERY: f64 = 900.0;
/// How often a blocking snapshot may be written while sessions are blocked
/// (Datadog takes activity snapshots every 10 s).
const ACTIVITY_EVERY: f64 = 10.0;

fn sample_line(s: &Sample, end: f64) -> String {
    let dur = |start: Option<f64>| {
        start
            .map(|st| go_duration(Duration::from_secs_f64((end - st).max(0.0))))
            .unwrap_or_default()
    };
    format!(
        "datname={} pid=\"{}\" leader_pid={} user={} app={} client={} backend_type={} state={} xid=\"{}\" xmin=\"{}\" xact_time={} query_time={} queryid=\"{}\"",
        q(&s.datname),
        s.pid,
        q(&s.leader_pid),
        q(&s.user),
        q(&s.app),
        q(&s.client),
        q(&s.backend_type),
        q(&s.state),
        s.xid,
        s.xmin,
        q(&dur(s.xact_start)),
        q(&dur(s.query_start)),
        s.queryid
    ) + &trace_fields(&s.trace)
}

fn wait_line(s: &Sample, w: &Wait) -> String {
    let blocked: Vec<String> = w.blocked_by.iter().map(|p| p.to_string()).collect();
    format!(
        "datname={} pid=\"{}\" leader_pid={} user={} backend_type={} state={} xid=\"{}\" xmin=\"{}\" wait_time={} wait_event_type={} wait_event={} wait_event_name={} blocked_by_pids=\"[{}]\" queryid=\"{}\"",
        q(&s.datname),
        s.pid,
        q(&s.leader_pid),
        q(&s.user),
        q(&s.backend_type),
        q(&s.state),
        s.xid,
        s.xmin,
        q(&go_duration(Duration::from_secs_f64((w.last - w.started).max(0.0)))),
        q(&w.kind),
        q(&w.event),
        q(&format!("{}:{}", w.kind, w.event)),
        blocked.join(" "),
        s.queryid
    )
}

/// One session of a blocking snapshot: every line of a snapshot carries the
/// snapshot's time, so the hub can rebuild who blocked whom at that moment.
fn activity_line(s: &Sample, kind: &str, event: &str, blocked_by: &[i32], now: f64) -> String {
    let blocked: Vec<String> = blocked_by.iter().map(|p| p.to_string()).collect();
    let wait = if kind.is_empty() {
        String::new()
    } else {
        format!("{kind}:{event}")
    };
    format!(
        "{} wait_event_name={} blocked_by_pids=\"[{}]\"",
        sample_line(s, now),
        q(&wait),
        blocked.join(",")
    )
}

/// The sessions of a blocking snapshot: those blocked and those blocking
/// them. Empty when nobody is blocked.
fn blocking_snapshot(
    rows: &[(Sample, String, String, Vec<i32>)],
) -> Vec<&(Sample, String, String, Vec<i32>)> {
    let blockers: std::collections::HashSet<i32> =
        rows.iter().flat_map(|r| r.3.iter().copied()).collect();
    if blockers.is_empty() {
        return Vec::new();
    }
    rows.iter()
        .filter(|r| !r.3.is_empty() || blockers.contains(&r.0.pid))
        .collect()
}

fn emit_sample(s: &Sample, lines: &mut Vec<LogLine>) {
    let end = s.last_seen;
    let t = (s.query_start.unwrap_or(end) * 1e9) as u64;
    lines.push(LogLine {
        op: "query_sample",
        time_ns: t,
        line: sample_line(s, end),
    });
    for w in &s.waits {
        lines.push(LogLine {
            op: "wait_event",
            time_ns: t,
            line: wait_line(s, w),
        });
    }
}

fn samples(c: &mut Client, d: &mut Dbm, lines: &mut Vec<LogLine>) -> Result<(), String> {
    let rows = c
        .query(
            "SELECT EXTRACT(EPOCH FROM clock_timestamp())::float8, d.datname::text, s.pid, s.leader_pid::text, COALESCE(s.usename::text, ''),
                COALESCE(s.application_name, ''), COALESCE(host(s.client_addr) || ':' || s.client_port::text, ''), COALESCE(s.backend_type, ''),
                COALESCE(s.backend_xid::text::bigint, 0), COALESCE(s.backend_xmin::text::bigint, 0), EXTRACT(EPOCH FROM s.xact_start)::float8,
                COALESCE(s.state, ''), COALESCE(s.wait_event_type, ''), COALESCE(s.wait_event, ''), pg_blocking_pids(s.pid),
                EXTRACT(EPOCH FROM s.query_start)::float8, COALESCE(s.query_id, 0), COALESCE(s.query, '')
             FROM pg_stat_activity s JOIN pg_database d ON s.datid = d.oid AND NOT d.datistemplate AND d.datallowconn
             WHERE s.pid != pg_backend_pid() AND (s.backend_type != 'client backend' OR (coalesce(TRIM(s.query), '') != '' AND s.query_id != 0))",
            &[],
        )
        .map_err(|e| e.to_string())?;
    let mut seen = std::collections::HashSet::new();
    let mut now = 0.0;
    let mut activity: Vec<(Sample, String, String, Vec<i32>)> = Vec::new();
    for r in rows {
        if text(&r, 17) == "<insufficient privilege>" {
            continue;
        }
        now = num(&r, 0).unwrap_or(now);
        let pid: i32 = r.try_get(2).unwrap_or(0);
        let queryid: i64 = r.try_get(16).unwrap_or(0);
        let query_start = num(&r, 15);
        let key = (
            pid,
            queryid,
            query_start.map(|t| (t * 1e9) as i64).unwrap_or(0),
        );
        let state = text(&r, 11);
        let (kind, event) = (text(&r, 12), text(&r, 13));
        let mut blocked: Vec<i32> = r.try_get::<_, Vec<i32>>(14).unwrap_or_default();
        blocked.sort();
        blocked.dedup();
        let base = Sample {
            datname: text(&r, 1),
            pid,
            leader_pid: text(&r, 3),
            user: text(&r, 4),
            app: text(&r, 5),
            client: text(&r, 6),
            backend_type: text(&r, 7),
            state: state.clone(),
            xid: r.try_get(8).unwrap_or(0),
            xmin: r.try_get(9).unwrap_or(0),
            xact_start: num(&r, 10),
            query_start,
            queryid,
            last_seen: now,
            ended: false,
            waits: Vec::new(),
            trace: traceparent(&text(&r, 17)),
        };
        if base.backend_type == "client backend" {
            activity.push((base.clone(), kind.clone(), event.clone(), blocked.clone()));
        }
        if state == "idle" || state == "idle in transaction (aborted)" {
            if let Some(s) = d.active.get_mut(&key) {
                s.ended = true;
                s.state = state;
                s.last_seen = now;
            } else if let std::collections::hash_map::Entry::Vacant(v) = d.idle_emitted.entry(key) {
                v.insert(now);
                emit_sample(&base, lines);
            }
            continue;
        }
        seen.insert(key);
        let s = d.active.entry(key).or_insert(base.clone());
        s.state = base.state;
        s.last_seen = now;
        s.xid = base.xid;
        s.xmin = base.xmin;
        if kind.is_empty() || event.is_empty() {
            continue;
        }
        match s.waits.last_mut() {
            Some(w) if w.kind == kind && w.event == event && w.blocked_by == blocked => {
                w.last = now
            }
            _ => s.waits.push(Wait {
                kind,
                event,
                blocked_by: blocked,
                started: now,
                last: now,
            }),
        }
    }
    let snapshot = blocking_snapshot(&activity);
    if !snapshot.is_empty() && now - d.last_activity >= ACTIVITY_EVERY {
        d.last_activity = now;
        for (s, kind, event, blocked) in snapshot {
            lines.push(LogLine {
                op: "activity",
                time_ns: (now * 1e9) as u64,
                line: activity_line(s, kind, event, blocked, now),
            });
        }
    }
    let done: Vec<_> = d
        .active
        .iter()
        .filter(|(k, s)| s.ended || !seen.contains(*k))
        .map(|(k, _)| *k)
        .collect();
    for k in done {
        if let Some(s) = d.active.remove(&k) {
            emit_sample(&s, lines);
        }
    }
    d.idle_emitted.retain(|_, t| now - *t < 600.0);
    if d.idle_emitted.len() > 1000 {
        d.idle_emitted.clear();
    }
    Ok(())
}

/// Table names in a statement: the identifiers after FROM, JOIN, UPDATE and
/// INTO (a lighter take on Alloy's SQL lexer).
pub fn tables(sql: &str) -> Vec<String> {
    let sql = sql.trim_end_matches("...");
    let words: Vec<&str> = sql
        .split(|c: char| c.is_whitespace() || c == ',' || c == '(' || c == ')' || c == ';')
        .filter(|w| !w.is_empty())
        .collect();
    let mut out = Vec::new();
    for pair in words.windows(2) {
        let kw = pair[0].to_ascii_uppercase();
        if matches!(kw.as_str(), "FROM" | "JOIN" | "UPDATE" | "INTO") {
            let t = pair[1].trim_matches('"');
            if t.chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && !matches!(
                    t.to_ascii_uppercase().as_str(),
                    "SELECT" | "LATERAL" | "ONLY"
                )
                && !out.iter().any(|x| x == t)
            {
                out.push(t.to_string());
            }
        }
    }
    out
}

fn details(c: &mut Client, d: &mut Dbm, now: f64, lines: &mut Vec<LogLine>) -> Result<(), String> {
    // The statements whose numbers `statements` sends, by the same rule. Once
    // per query per ASSOCIATE_EVERY: the text rarely changes.
    let all = read_statements(c)?;
    d.associated.retain(|_, t| now - *t < ASSOCIATE_EVERY);
    let due: HashSet<i64> = d
        .recent
        .choose(&all, now)
        .into_iter()
        .filter(|k| !d.associated.contains_key(&k.2))
        .filter_map(|k| k.2.parse().ok())
        .collect();
    if due.is_empty() {
        return Ok(());
    }
    let rows = c
        .query(
            "SELECT DISTINCT ON (s.queryid, s.dbid) s.queryid::text, s.query, d.datname::text
             FROM pg_stat_statements s JOIN pg_database d ON d.oid = s.dbid
             WHERE s.queryid = ANY($1) AND s.query IS NOT NULL",
            &[&due.into_iter().collect::<Vec<i64>>()],
        )
        .map_err(|e| e.to_string())?;
    let t = now_ns();
    for r in rows {
        let (id, text_q, db) = (text(&r, 0), text(&r, 1), text(&r, 2));
        d.associated.insert(id.clone(), now);
        lines.push(LogLine {
            op: "query_association",
            time_ns: t,
            line: format!(
                "queryid={} querytext={} datname={}",
                q(&id),
                q(text_q.trim()),
                q(&db)
            ),
        });
        for table in tables(&text_q) {
            lines.push(LogLine {
                op: "query_parsed_table_name",
                time_ns: t,
                line: format!(
                    "queryid={} datname={} table={} validated=\"false\"",
                    q(&id),
                    q(&db),
                    q(&table)
                ),
            });
        }
    }
    Ok(())
}

fn schema(c: &mut Client, d: &mut Dbm, now: f64, lines: &mut Vec<LogLine>) -> Result<(), String> {
    let db: String = c
        .query_one("SELECT current_database()::text", &[])
        .map_err(|e| e.to_string())?
        .get(0);
    let tables = c
        .query(
            "SELECT n.nspname::text, c.relname::text, c.oid FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE c.relkind IN ('r','v','m','f','p') AND c.relname NOT LIKE 'pg\\_%'
               AND n.nspname NOT IN ('information_schema','pg_catalog','pg_toast') AND n.nspname NOT LIKE 'pg\\_temp\\_%' AND n.nspname NOT LIKE 'pg\\_toast\\_%'",
            &[],
        )
        .map_err(|e| e.to_string())?;
    let t = now_ns();
    for r in tables {
        let (sch, table, oid): (String, String, u32) = (text(&r, 0), text(&r, 1), r.get(2));
        lines.push(LogLine {
            op: "table_detection",
            time_ns: t,
            line: format!("datname={} schema={} table={}", q(&db), q(&sch), q(&table)),
        });
        let key = format!("{db}.{sch}.{table}");
        if d.last_schema
            .get(&key)
            .is_some_and(|last| now - last < SCHEMA_EVERY)
        {
            continue;
        }
        d.last_schema.insert(key, now);
        let mut columns = Vec::new();
        for col in c
            .query(
                "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), a.attnotnull, pg_get_expr(ad.adbin, ad.adrelid), a.attidentity::text,
                    EXISTS (SELECT 1 FROM pg_constraint p WHERE p.conrelid = a.attrelid AND p.contype = 'p' AND a.attnum = ANY(p.conkey))
                 FROM pg_attribute a LEFT JOIN pg_attrdef ad ON ad.adrelid = a.attrelid AND ad.adnum = a.attnum
                 WHERE a.attrelid = $1 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
                &[&oid],
            )
            .map_err(|e| e.to_string())?
        {
            let mut m = serde_json::Map::new();
            m.insert("name".into(), text(&col, 0).into());
            m.insert("type".into(), text(&col, 1).into());
            if col.get::<_, bool>(2) {
                m.insert("not_null".into(), true.into());
            }
            let default = col.try_get::<_, Option<String>>(3).ok().flatten().unwrap_or_default();
            if default.starts_with("nextval(") || !text(&col, 4).is_empty() {
                m.insert("auto_increment".into(), true.into());
            }
            if col.get::<_, bool>(5) {
                m.insert("primary_key".into(), true.into());
            }
            if !default.is_empty() {
                m.insert("default_value".into(), default.into());
            }
            columns.push(serde_json::Value::Object(m));
        }
        let mut indexes = Vec::new();
        for ix in c
            .query(
                "SELECT ic.relname::text, am.amname::text, i.indisunique,
                    COALESCE(array_agg(a.attname::text ORDER BY k.n) FILTER (WHERE a.attname IS NOT NULL), '{}'),
                    bool_or(NOT a.attnotnull)
                 FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid JOIN pg_am am ON am.oid = ic.relam
                 CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k(attnum, n)
                 LEFT JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
                 WHERE i.indrelid = $1 GROUP BY ic.relname, am.amname, i.indisunique ORDER BY ic.relname",
                &[&oid],
            )
            .map_err(|e| e.to_string())?
        {
            indexes.push(serde_json::json!({
                "name": text(&ix, 0), "type": text(&ix, 1), "columns": ix.try_get::<_, Vec<String>>(3).unwrap_or_default(),
                "unique": ix.get::<_, bool>(2), "nullable": ix.try_get::<_, Option<bool>>(4).ok().flatten().unwrap_or(false),
            }));
        }
        let mut spec = serde_json::json!({ "columns": columns });
        if !indexes.is_empty() {
            spec["indexes"] = serde_json::Value::Array(indexes);
        }
        use base64_encode as b64;
        let encoded = b64(serde_json::to_vec(&spec).unwrap_or_default().as_slice());
        lines.push(LogLine {
            op: "create_statement",
            time_ns: t,
            line: format!(
                "datname={} schema={} table={} table_spec={}",
                q(&db),
                q(&sch),
                q(&table),
                q(&encoded)
            ),
        });
    }
    Ok(())
}

pub fn base64_encode(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
    for chunk in b.chunks(3) {
        let n = (chunk[0] as u32) << 16
            | (*chunk.get(1).unwrap_or(&0) as u32) << 8
            | *chunk.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// A plan node in Alloy's explain format.
fn plan_node(n: &serde_json::Value) -> serde_json::Value {
    let total = n["Total Cost"].as_f64().unwrap_or(0.0);
    let children: Vec<&serde_json::Value> = n["Plans"]
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let child_cost: f64 = children
        .iter()
        .map(|c| c["Total Cost"].as_f64().unwrap_or(0.0))
        .sum();
    let mut op = String::new();
    if let Some(p) = n["Partial Mode"].as_str() {
        op.push_str(p);
        op.push(' ');
    }
    match n["Strategy"].as_str() {
        Some("Sorted") => op.push_str("Group "),
        Some("Plain") | None => {}
        Some(s) => {
            op.push_str(s);
            op.push(' ');
        }
    }
    if n["Parallel Aware"].as_bool() == Some(true) {
        op.push_str("Parallel ");
    }
    op.push_str(n["Node Type"].as_str().unwrap_or_default());
    let mut details = serde_json::Map::new();
    details.insert("estimatedRows".into(), n["Plan Rows"].clone());
    details.insert(
        "estimatedCost".into(),
        serde_json::json!((((total - child_cost) * 100.0).round() / 100.0).max(0.0)),
    );
    for (src, dst) in [("Group Key", "groupByKeys"), ("Sort Key", "sortKeys")] {
        if n[src].is_array() {
            details.insert(dst.into(), n[src].clone());
        }
    }
    if let Some(j) = n["Join Type"].as_str() {
        details.insert("joinType".into(), j.into());
    }
    if n["Node Type"] == "Hash Join" {
        details.insert("joinAlgorithm".into(), "hash".into());
    }
    if let Some(f) = n["Filter"].as_str() {
        details.insert("condition".into(), redact_literals(f).into());
    }
    if let Some(a) = n["Alias"].as_str() {
        details.insert("alias".into(), a.into());
    }
    // The table itself: an alias (Hibernate's hc1_0) is not something an index goes on.
    if let Some(r) = n["Relation Name"].as_str() {
        details.insert("relation".into(), r.into());
    }
    if let Some(sc) = n["Schema"].as_str() {
        details.insert("schema".into(), sc.into());
    }
    if let Some(k) = n["Index Name"].as_str() {
        details.insert("keyUsed".into(), k.into());
    }
    let mut out = serde_json::json!({ "operation": op, "details": details });
    if !children.is_empty() {
        out["children"] = serde_json::Value::Array(children.into_iter().map(plan_node).collect());
    }
    out
}

/// Literal values become `?`, as Alloy redacts plan conditions.
/// The W3C trace context a tracer put in the statement's comment
/// (sqlcommenter, Datadog's DBM propagation `full`): `traceparent='00-<trace
/// id>-<span id>-<flags>'`. Read before literals are redacted. None when the
/// statement carries none, or an all-zero id.
pub fn traceparent(sql: &str) -> Option<(String, String)> {
    let at = sql.find("traceparent='")? + "traceparent='".len();
    let value = sql.get(at..at + 55)?;
    let parts: Vec<&str> = value.split('-').collect();
    let hex = |p: &str, n: usize| {
        p.len() == n
            && p.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    if parts.len() != 4
        || parts[0] != "00"
        || !hex(parts[1], 32)
        || !hex(parts[2], 16)
        || !hex(parts[3], 2)
    {
        return None;
    }
    if parts[1].bytes().all(|b| b == b'0') || parts[2].bytes().all(|b| b == b'0') {
        return None;
    }
    Some((parts[1].to_string(), parts[2].to_string()))
}

/// ` trace_id=".." span_id=".."` for a sample line, or "".
pub fn trace_fields(trace: &Option<(String, String)>) -> String {
    match trace {
        Some((t, s)) => format!(" trace_id=\"{t}\" span_id=\"{s}\""),
        None => String::new(),
    }
}

pub fn redact_literals(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            for c in chars.by_ref() {
                if c == '\'' {
                    break;
                }
            }
            out.push('?');
            // A cast after a literal stays.
        } else if ch.is_ascii_digit()
            && !out.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        {
            while chars
                .peek()
                .is_some_and(|c| c.is_ascii_digit() || *c == '.')
            {
                chars.next();
            }
            out.push('?');
        } else {
            out.push(ch);
        }
    }
    out
}

fn explain(
    dsn: &str,
    ca_env: &str,
    c: &mut Client,
    d: &mut Dbm,
    version: &str,
    lines: &mut Vec<LogLine>,
) -> Result<(), String> {
    let rows = c
        .query(
            format!("SELECT s.queryid, s.query, d.datname::text, s.calls::float8 FROM {} s JOIN pg_database d ON d.oid = s.dbid
             WHERE s.rank <= {EXPLAINS_PER_DB} AND NOT d.datistemplate AND d.datallowconn
             ORDER BY s.rank, s.total_exec_time DESC LIMIT {EXPLAINS_MAX}",
                ranked_statements("s.queryid IS NOT NULL AND s.query IS NOT NULL AND s.dbid IN (SELECT oid FROM pg_database WHERE NOT datistemplate AND datallowconn)")).as_str(),
            &[],
        )
        .map_err(|e| e.to_string())?;
    let deny = [
        "INSERT",
        "UPDATE",
        "DELETE",
        "MERGE",
        "CREATE",
        "ALTER",
        "DROP",
        "TRUNCATE",
        "GRANT",
        "REVOKE",
        "COPY",
        "VACUUM",
        "ANALYZE",
        "SET",
        "BEGIN",
        "COMMIT",
        "ROLLBACK",
        "EXPLAIN",
        "PREPARE",
        "DEALLOCATE",
        "CALL",
        "DO",
        "LOCK",
    ];
    let mut done = 0;
    for r in rows {
        if done >= 2 {
            break;
        }
        let (id, query, db, calls): (i64, String, String, f64) =
            (r.get(0), r.get(1), r.get(2), num(&r, 3).unwrap_or(0.0));
        let upper = query.trim_start().to_ascii_uppercase();
        if query.ends_with("...")
            || deny.iter().any(|w| upper.starts_with(w))
            || !upper.starts_with("SELECT") && !upper.starts_with("WITH")
        {
            continue;
        }
        // Each database's busiest statement comes first (ordered by rank), and a
        // statement explained in the last ten minutes waits: a busy database's
        // calls change every pass and would otherwise take every place.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|t| t.as_secs_f64())
            .unwrap_or(0.0);
        if d.explain_calls
            .get(&id)
            .is_some_and(|(c, at)| *c == calls || explain_waits(*at, now))
        {
            continue;
        }
        d.explain_calls.insert(id, (calls, now));
        done += 1;
        let mut cfg = parse(dsn)?;
        cfg.dbname(&db);
        cfg.connect_timeout(Duration::from_secs(5));
        let Ok(mut ec) = open(&cfg, tls_mode(dsn), ca_env) else {
            continue;
        };
        let params = (1..=20)
            .rev()
            .find(|n| query.contains(&format!("${n}")))
            .unwrap_or(0);
        let name = format!("explain_plan_{}", id.to_string().replace('-', "_"));
        let args = vec!["null"; params].join(",");
        // The DBA's helper (docs/dbm/postgres-setup.sql), as Datadog's
        // datadog.explain_statement: the plan without the monitoring user
        // reading any table. Without it, the plan is asked directly, which
        // needs read access to the tables.
        let helper = ec
            .query_one(
                "SELECT to_regprocedure('artemis.explain_statement(text,integer)') IS NOT NULL",
                &[],
            )
            .ok()
            .and_then(|r| r.try_get::<_, bool>(0).ok())
            .unwrap_or(false);
        let plan = (|| -> Result<serde_json::Value, String> {
            if helper {
                let r = ec
                    .query_one(
                        "SELECT artemis.explain_statement($1, $2)::text",
                        &[&query, &(params as i32)],
                    )
                    .map_err(|e| describe(&e))?;
                let text: String = r.try_get(0).map_err(|e| describe(&e))?;
                return serde_json::from_str(&text).map_err(|e| e.to_string());
            }
            ec.batch_execute(&format!("PREPARE {name} AS {query}"))
                .map_err(|e| describe(&e))?;
            ec.batch_execute("SET plan_cache_mode = force_generic_plan")
                .map_err(|e| describe(&e))?;
            let sql = if params > 0 {
                format!("EXPLAIN (FORMAT JSON) EXECUTE {name}({args})")
            } else {
                format!("EXPLAIN (FORMAT JSON) EXECUTE {name}")
            };
            let r = ec.query_one(sql.as_str(), &[]).map_err(|e| describe(&e))?;
            let v: serde_json::Value = r.try_get(0).map_err(|e| describe(&e))?;
            let _ = ec.batch_execute(&format!("DEALLOCATE {name}"));
            Ok(v)
        })();
        let generated = crate::cluster::postgres::rfc3339(SystemTime::now());
        let (result, reason, tree) = match &plan {
            Ok(v) => ("success", String::new(), Some(plan_node(&v[0]["Plan"]))),
            Err(e) => ("failed", e.clone(), None),
        };
        let mut out = serde_json::json!({
            "metadata": {"databaseEngine": "PostgreSQL", "databaseVersion": version, "queryIdentifier": id.to_string(), "generatedAt": generated,
                         "processingResult": result, "processingResultReason": reason}
        });
        if let Some(t) = tree {
            out["plan"] = t;
        }
        let encoded = base64_encode(&serde_json::to_vec(&out).unwrap_or_default());
        lines.push(LogLine {
            op: "explain_plan_output",
            time_ns: now_ns(),
            line: format!(
                "schema={} digest={} explain_plan_output={}",
                q(&db),
                q(&id.to_string()),
                q(&encoded)
            ),
        });
    }
    Ok(())
}

/// How long a statement waits before it is explained again.
const EXPLAIN_AGAIN_SECS: f64 = 600.0;

fn explain_waits(at: f64, now: f64) -> bool {
    now - at < EXPLAIN_AGAIN_SECS
}

pub fn rfc3339(t: SystemTime) -> String {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn health(c: &mut Client, lines: &mut Vec<LogLine>) {
    let t = now_ns();
    let mut check = |name: &str, ok: bool, value: String| {
        lines.push(LogLine {
            op: "health_status",
            time_ns: t,
            line: format!("check={} result=\"{ok}\" value={}", q(name), q(&value)),
        });
    };
    let has_rows = c
        .query_one("SELECT count(*) > 0 FROM pg_stat_statements", &[])
        .map(|r| r.get::<_, bool>(0));
    check("PgStatStatementsEnabled", has_rows.is_ok(), String::new());
    check(
        "PgStatStatementsHasRows",
        has_rows.unwrap_or(false),
        String::new(),
    );
    let setting = |c: &mut Client, n: &str| {
        c.query_one(&format!("SELECT current_setting('{n}')"), &[])
            .map(|r| r.get::<_, String>(0))
            .unwrap_or_default()
    };
    let qid = setting(c, "compute_query_id");
    check("ComputeQueryIdEnabled", qid == "on" || qid == "auto", qid);
    // current_setting gives units ("4kB"); pg_settings.setting is bytes.
    let size = c
        .query_one(
            "SELECT setting FROM pg_settings WHERE name = 'track_activity_query_size'",
            &[],
        )
        .map(|r| r.get::<_, String>(0))
        .unwrap_or_default();
    check(
        "TrackActivityQuerySize",
        size.parse::<i64>().map(|v| v >= 4096).unwrap_or(false),
        size,
    );
    let privs = c
        .query_one(
            "SELECT has_table_privilege('pg_stat_statements', 'SELECT'), pg_has_role(current_user, 'pg_monitor', 'MEMBER'), pg_has_role(current_user, 'pg_read_all_stats', 'MEMBER')",
            &[],
        )
        .map(|r| (r.get::<_, bool>(0), r.get::<_, bool>(1), r.get::<_, bool>(2)));
    if let Ok((sel, mon, stats)) = privs {
        check("MonitoringUserPrivileges", sel && (mon || stats), format!("can_select_view={sel},has_pg_monitor_role={mon},has_pg_read_all_stats_role={stats},sees_insufficient_privilege=false"));
    }
    // Datadog's setup also asks for I/O timing (disk read time per query)
    // and the explain function (plans without reading the tables).
    let io = setting(c, "track_io_timing");
    check("TrackIoTiming", io == "on", io);
    let explain = c
        .query_one(
            "SELECT to_regprocedure('artemis.explain_statement(text,integer)') IS NOT NULL",
            &[],
        )
        .map(|r| r.get::<_, bool>(0))
        .unwrap_or(false);
    check("ExplainFunction", explain, String::new());
    check(
        "AlloyVersion",
        true,
        format!("artemis-sensor v{}", env!("CARGO_PKG_VERSION")),
    );
}

/// One DBM pass: query samples every call (the loop runs every 10 s),
/// associations and plans every minute, schema details every ten.
pub fn dbm_pass(inst: &Instance, d: &mut Dbm) -> Result<(String, Vec<LogLine>), String> {
    let dsn = inst.dsn();
    let mut c = connect(&dsn, &inst.ca_env)?;
    let s = server(&mut c, &dsn)?;
    let now = epoch_seconds();
    let mut lines = Vec::new();
    samples(&mut c, d, &mut lines)?;
    if now - d.last_details >= DETAILS_EVERY {
        d.last_details = now;
        details(&mut c, d, now, &mut lines)
            .map_err(|e| crate::log::warn("query details failed", &[("err", &e)]))
            .ok();
        schema(&mut c, d, now, &mut lines)
            .map_err(|e| crate::log::warn("schema details failed", &[("err", &e)]))
            .ok();
    }
    if now - d.last_explain >= EXPLAIN_EVERY {
        d.last_explain = now;
        explain(&dsn, &inst.ca_env, &mut c, d, &s.short_version, &mut lines)
            .map_err(|e| crate::log::warn("explain failed", &[("err", &e)]))
            .ok();
    }
    if now - d.last_health >= HEALTH_EVERY {
        d.last_health = now;
        health(&mut c, &mut lines);
    }
    Ok((s.id, lines))
}

/// `16.10.0` → `16.1`: today's `database_observability` parses major.minor
/// as a number.
fn engine_version(short: &str) -> String {
    let mut it = short.split('.');
    let mm = match (it.next(), it.next()) {
        (Some(a), Some(b)) => format!("{a}.{b}"),
        (Some(a), None) => a.to_string(),
        _ => return short.to_string(),
    };
    mm.parse::<f64>()
        .map(|v| v.to_string())
        .unwrap_or_else(|_| short.to_string())
}

/// Groups DBM lines into the log streams the hub expects: resource labels
/// of today's `loki.process "dbo"` stage, `op` and identity as attributes.
pub fn streams(
    inst: &Instance,
    cfg: (&str, &str, &str),
    server_id: &str,
    dsn_instance: &str,
    lines: Vec<LogLine>,
) -> crate::otlp::LogBatch {
    let (cluster, project, env) = cfg;
    let resource = vec![
        ("cluster", cluster.to_string()),
        ("project", project.to_string()),
        ("env", env.to_string()),
        ("namespace", inst.namespace.clone()),
        ("source", "dbo".to_string()),
        ("service_name", "database-observability".to_string()),
        // Loki names the stream from `service.name`; without it the line is
        // `unknown_service`, as today's `service_name_extracted` shows.
        ("service.name", "database-observability".to_string()),
    ];
    let mut by_op: BTreeMap<&'static str, Vec<(u64, String)>> = BTreeMap::new();
    for l in lines {
        by_op
            .entry(l.op)
            .or_default()
            .push((l.time_ns, format!("level=\"info\" {}", l.line)));
    }
    crate::otlp::LogBatch {
        resource,
        records: by_op
            .into_iter()
            .flat_map(|(op, ls)| {
                let attrs = vec![
                    ("op", op.to_string()),
                    ("server_id", server_id.to_string()),
                    ("job", "integrations/db-o11y".to_string()),
                    ("instance", dsn_instance.to_string()),
                ];
                ls.into_iter()
                    .map(move |(t, line)| (attrs.clone(), t, line))
            })
            .collect(),
    }
}

/// Connects as the instance and names the server (managed databases' check).
/// `server` is what every pass starts with: a database it fails on sends
/// nothing, so it is not reported as connected.
pub fn probe(inst: &Instance) -> Result<String, String> {
    let dsn = inst.dsn();
    let mut client = connect(&dsn, &inst.ca_env)?;
    server(&mut client, &dsn)?;
    let row = client
        .query_one("SHOW server_version", &[])
        .map_err(|e| describe(&e))?;
    Ok(format!("PostgreSQL {}", row.get::<_, String>(0)))
}

/// Runs a setup script as the administrator of `admin_dsn`.
pub fn run_setup(admin_dsn: &str, ca_env: &str, sql: &str) -> Result<(), String> {
    let mut client = connect(admin_dsn, ca_env)?;
    client.batch_execute(sql).map_err(|e| describe(&e))
}

#[cfg(test)]
mod tests {

    fn session(pid: i32, state: &str) -> Sample {
        Sample {
            datname: "lab".into(),
            pid,
            leader_pid: String::new(),
            user: "app".into(),
            app: "orders".into(),
            client: "10.0.0.1:5000".into(),
            backend_type: "client backend".into(),
            state: state.into(),
            xid: 0,
            xmin: 0,
            xact_start: Some(90.0),
            query_start: Some(95.0),
            queryid: 7,
            last_seen: 100.0,
            ended: false,
            waits: Vec::new(),
            trace: None,
        }
    }

    // The idle-in-transaction holder is in the snapshot though it waits on
    // nothing; a session neither blocked nor blocking is not.
    #[test]
    fn a_blocking_snapshot_holds_waiters_and_holders() {
        let rows = vec![
            (
                session(1, "idle in transaction"),
                String::new(),
                String::new(),
                vec![],
            ),
            (
                session(2, "active"),
                "Lock".into(),
                "transactionid".into(),
                vec![1],
            ),
            (session(3, "active"), String::new(), String::new(), vec![]),
        ];
        let pids: Vec<i32> = blocking_snapshot(&rows).iter().map(|r| r.0.pid).collect();
        assert_eq!(pids, vec![1, 2]);
        let line = activity_line(&rows[1].0, "Lock", "transactionid", &[1, 4], 100.0);
        assert!(
            line.contains("wait_event_name=\"Lock:transactionid\" blocked_by_pids=\"[1,4]\""),
            "{line}"
        );
        assert!(line.contains("xact_time=\"10s\""), "{line}");
        assert!(blocking_snapshot(&rows[2..]).is_empty());
    }

    #[test]
    fn engine_version_reads_like_todays() {
        assert_eq!(super::engine_version("16.10.0"), "16.1");
        assert_eq!(super::engine_version("15.4.0"), "15.4");
        assert_eq!(super::engine_version("17"), "17");
    }

    use super::*;
    use postgres::config::SslMode;

    #[test]
    fn reads_the_trace_from_a_sqlcommenter_comment() {
        let dd = "SELECT * FROM orders WHERE id = $1 /*dddbs='api',dde='prod',traceparent='00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01'*/";
        assert_eq!(
            traceparent(dd),
            Some((
                "0af7651916cd43dd8448eb211c80319c".into(),
                "b7ad6b7169203331".into()
            ))
        );
        let otel = "/*traceparent='00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00'*/ UPDATE t SET a = 1";
        assert_eq!(traceparent(otel).unwrap().1, "00f067aa0ba902b7");
        for bad in [
            "SELECT 1",
            "SELECT 1 /*traceparent='00-00000000000000000000000000000000-b7ad6b7169203331-01'*/",
            "SELECT 1 /*traceparent='01-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01'*/",
            "SELECT 1 /*traceparent='00-0AF7651916CD43DD8448EB211C80319C-b7ad6b7169203331-01'*/",
            "SELECT 1 /*traceparent='00-0af76519'*/",
        ] {
            assert_eq!(traceparent(bad), None, "{bad}");
        }
        assert_eq!(trace_fields(&None), "");
        assert_eq!(
            trace_fields(&traceparent(dd)),
            " trace_id=\"0af7651916cd43dd8448eb211c80319c\" span_id=\"b7ad6b7169203331\""
        );
    }

    #[test]
    fn all_statement_totals_never_go_down() {
        let k = |q: &str| ("app".to_string(), "db".to_string(), q.to_string());
        let mut st = State::default();
        add_statements(
            &mut st,
            vec![(k("1"), (100.0, 10.0)), (k("2"), (50.0, 5.0))],
        );
        assert_eq!(
            st.all[&("app".into(), "db".into())],
            (0.0, 0.0),
            "the first pass is the baseline"
        );
        // 1 grows by 10, 2 is evicted, 3 is new.
        add_statements(&mut st, vec![(k("1"), (110.0, 11.0)), (k("3"), (4.0, 0.5))]);
        assert_eq!(st.all[&("app".into(), "db".into())], (14.0, 1.5));
        // A reset: 1 starts again from 2.
        add_statements(&mut st, vec![(k("1"), (2.0, 0.2)), (k("3"), (4.0, 0.5))]);
        assert_eq!(st.all[&("app".into(), "db".into())], (16.0, 1.7));
    }

    /// Against a local server with tables in more than one database:
    /// ARTEMIS_TEST_PG_DSN names one of them.
    #[test]
    #[ignore]
    fn tables_come_from_every_database() {
        let dsn = std::env::var("ARTEMIS_TEST_PG_DSN").unwrap();
        let mut c = connect(&dsn, "").unwrap();
        let s = server(&mut c, &dsn).unwrap();
        let mut out = Out::default();
        let mut e = Emit {
            out: &mut out,
            base: vec![],
        };
        stat_user_tables(&mut c, &mut e, &s).unwrap();
        other_databases(&dsn, "", &mut c, &mut e, &s);
        let dbs: std::collections::BTreeSet<String> = out.families
            ["pg_stat_user_tables_n_live_tup"]
            .points
            .iter()
            .filter_map(|(l, _)| {
                l.iter()
                    .find(|(k, _)| *k == "datname")
                    .map(|(_, v)| v.clone())
            })
            .collect();
        assert!(dbs.len() > 1, "{dbs:?}");
    }

    fn counted(user: &str, db: &str, id: usize, calls: f64, secs: f64) -> (StatementKey, Counts) {
        (
            (user.into(), db.into(), id.to_string()),
            Counts {
                calls,
                secs,
                ..Counts::default()
            },
        )
    }

    #[test]
    fn a_cheap_statement_is_sent_once_it_ran() {
        let mut recent = Recent::default();
        // 100 heavy statements of the past, a cheap one, and our own.
        let mut all: HashMap<_, _> = (0..100)
            .map(|i| counted("app", "pay", i, 5.0, 1000.0 - i as f64))
            .collect();
        all.extend([
            counted("app", "pay", 500, 9.0, 0.001),
            counted("alloydbadmin", "pay", 600, 9.0, 9999.0),
        ]);
        let cheap = counted("app", "pay", 500, 0.0, 0.0).0;
        let sent = recent.choose(&all, 1000.0);
        assert_eq!(
            sent.len(),
            STATEMENTS_PER_DB,
            "the first pass knows only the heaviest"
        );
        assert!(!sent.contains(&cheap));
        // It ran, and so did a statement never seen before.
        all.extend([
            counted("app", "pay", 500, 10.0, 0.002),
            counted("app", "pay", 501, 1.0, 0.001),
            counted("alloydbadmin", "pay", 600, 10.0, 9999.0),
        ]);
        let sent = recent.choose(&all, 1060.0);
        assert_eq!(sent.len(), STATEMENTS_PER_DB + 2);
        assert!(sent.contains(&cheap));
        // It is still sent within the day, and not after it.
        assert!(recent.choose(&all, 1060.0 + 3600.0).contains(&cheap));
        assert!(!recent
            .choose(&all, 1060.0 + STATEMENT_KEPT)
            .contains(&cheap));
    }

    #[test]
    fn a_full_instance_keeps_each_database_and_the_latest() {
        let mut recent = Recent::default();
        let at = |calls: f64, upto: usize| -> HashMap<_, _> {
            (0..STATEMENTS_MAX + 500)
                .map(|i| counted("app", "big", i, if i < upto { calls } else { 1.0 }, 1e6))
                .chain([counted("app", "small", 1, 1.0, 0.1)])
                .collect()
        };
        recent.choose(&at(1.0, 0), 0.0);
        recent.choose(&at(2.0, STATEMENTS_MAX + 500), 60.0);
        let last = at(3.0, 1500);
        let mut last = last;
        for i in 1500..STATEMENTS_MAX + 500 {
            last.extend([counted("app", "big", i, 2.0, 1e6)]);
        }
        let sent = recent.choose(&last, 120.0);
        assert_eq!(sent.len(), STATEMENTS_MAX);
        assert!(sent.contains(&counted("app", "small", 1, 0.0, 0.0).0));
        for i in 0..1500 {
            assert!(
                sent.contains(&counted("app", "big", i, 0.0, 0.0).0),
                "{i} ran last"
            );
        }
    }

    /// Against a local superuser server with pg_stat_statements loaded:
    /// ARTEMIS_TEST_PG_STATEMENTS_DSN. Creates and drops its own roles.
    #[test]
    #[ignore]
    fn statements_that_ran_are_sent_with_their_text() {
        let dsn = std::env::var("ARTEMIS_TEST_PG_STATEMENTS_DSN").unwrap();
        let mut c = connect(&dsn, "").unwrap();
        c.batch_execute(
            "CREATE EXTENSION IF NOT EXISTS pg_stat_statements; SELECT pg_stat_statements_reset();
            CREATE ROLE artemis_monitor; CREATE ROLE shop_app;",
        )
        .unwrap();
        // Distinct column counts make distinct statements.
        let run = |c: &mut Client, role: &str, from: usize, to: usize| {
            c.batch_execute(&format!("SET ROLE {role}")).unwrap();
            for n in from..to {
                c.batch_execute(&format!("SELECT {}", vec!["1"; n].join(", ")))
                    .unwrap();
            }
            c.batch_execute("RESET ROLE").unwrap();
        };
        run(&mut c, "artemis_monitor", 1, 40);
        run(&mut c, "shop_app", 1, 260);
        let (mut state, mut d) = (State::default(), Dbm::default());
        let mut pass = |c: &mut Client, now: f64| {
            let mut out = Out::default();
            let mut e = Emit {
                out: &mut out,
                base: vec![],
            };
            statements(c, &mut e, &mut state, now).unwrap();
            let mut lines = Vec::new();
            details(c, &mut d, now, &mut lines).unwrap();
            let users: Vec<String> = out.families["pg_stat_statements_calls_total"]
                .points
                .iter()
                .map(|(l, _)| l.iter().find(|(k, _)| *k == "user").unwrap().1.clone())
                .collect();
            assert!(!users.contains(&"artemis_monitor".to_string()));
            let texts = lines.iter().filter(|l| l.op == "query_association").count();
            (users.iter().filter(|u| *u == "shop_app").count(), texts)
        };
        let (sent, texts) = pass(&mut c, 1e9);
        assert!(
            sent <= STATEMENTS_PER_DB && texts <= STATEMENTS_PER_DB,
            "{sent} {texts}"
        );
        run(&mut c, "shop_app", 1, 260);
        let (sent, texts) = pass(&mut c, 1e9 + 60.0);
        c.batch_execute("DROP ROLE artemis_monitor; DROP ROLE shop_app")
            .unwrap();
        // 259 SELECTs, and RESET ROLE, which runs as the application too.
        assert_eq!(sent, 260, "every statement that ran");
        assert!(texts >= 259 - STATEMENTS_PER_DB, "{texts} new texts");
    }

    /// Against a TLS server: ARTEMIS_TEST_PG_TLS_DSN with sslmode=verify-full,
    /// its CA in ARTEMIS_TEST_PG_TLS_CA.
    #[test]
    #[ignore]
    fn connects_over_verified_tls() {
        let dsn = std::env::var("ARTEMIS_TEST_PG_TLS_DSN").unwrap();
        let mut c = connect(&dsn, "ARTEMIS_TEST_PG_TLS_CA").unwrap();
        // What every pass does next; 0.20.6 connected and then failed here.
        let host = server(&mut c, &dsn).unwrap().host_port;
        assert!(host.starts_with("localhost:"), "{host}");
        let row = c
            .query_one(
                "SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
                &[],
            )
            .unwrap();
        assert!(row.get::<_, bool>(0));
        // The PEM itself, as a managed database's.
        let pem = std::env::var("ARTEMIS_TEST_PG_TLS_CA").unwrap();
        assert!(connect(&dsn, &pem).is_ok());
        assert!(
            connect(&dsn, "").is_err(),
            "public roots trusted a private CA"
        );
        // `require` encrypts without verifying, so no CA is needed.
        let require = dsn.replace("sslmode=verify-full", "sslmode=require");
        let mut c = connect(&require, "").unwrap();
        let row = c
            .query_one(
                "SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
                &[],
            )
            .unwrap();
        assert!(row.get::<_, bool>(0));
    }

    #[test]
    fn tls_modes_as_libpq_reads_them() {
        for (dsn, want) in [
            ("postgresql://u@db:5432/app", Tls::Plain),
            ("postgresql://u@db:5432/app?sslmode=disable", Tls::Plain),
            ("postgresql://u@db:5432/app?sslmode=prefer", Tls::Plain),
            (
                "postgresql://u@db:5432/app?sslmode=require",
                Tls::EncryptOnly,
            ),
            (
                "postgresql://u@db:5432/app?sslmode=require&application_name=artemis-dbm",
                Tls::EncryptOnly,
            ),
            (
                "postgresql://u@db:5432/app?application_name=x&sslmode=verify-ca",
                Tls::Verified,
            ),
            (
                "postgresql://u@db:5432/app?sslmode=verify-full",
                Tls::Verified,
            ),
            (
                "host=db user=u sslmode=require dbname=app",
                Tls::EncryptOnly,
            ),
            ("host=db user=u sslmode='verify-full'", Tls::Verified),
        ] {
            assert_eq!(tls_mode(dsn), want, "{dsn}");
        }
    }

    #[test]
    fn libpq_verify_modes_read_as_require() {
        for mode in ["verify-full", "verify-ca", "require"] {
            let cfg = parse(&format!(
                "postgresql://u@db.example:5432/app?sslmode={mode}"
            ))
            .unwrap();
            assert_eq!(cfg.get_ssl_mode(), SslMode::Require, "{mode}");
        }
        let plain = parse("postgresql://u@demo-postgres:5432/app").unwrap();
        assert_eq!(plain.get_ssl_mode(), SslMode::Prefer);
    }

    #[test]
    fn go_durations() {
        assert_eq!(go_duration(Duration::from_micros(538)), "538µs");
        assert_eq!(go_duration(Duration::from_nanos(192_884_000)), "192.884ms");
        assert_eq!(go_duration(Duration::from_millis(1500)), "1.5s");
        assert_eq!(go_duration(Duration::from_secs(123)), "2m3s");
    }

    #[test]
    fn settings_units() {
        assert_eq!(setting_unit("8kB"), Some(("_bytes", 8192.0)));
        assert_eq!(setting_unit("ms"), Some(("_seconds", 0.001)));
        assert_eq!(setting_unit("min"), Some(("_seconds", 60.0)));
        assert_eq!(setting_unit("16MB"), Some(("_bytes", 16.0 * 1048576.0)));
    }

    #[test]
    fn tables_and_redaction() {
        assert_eq!(
            tables("SELECT a FROM stock s JOIN orders o ON o.id = s.id WHERE x = $1"),
            vec!["stock", "orders"]
        );
        assert_eq!(tables("UPDATE stock SET q = q - $1"), vec!["stock"]);
        assert_eq!(
            redact_literals("(sku = 'abc'::text) AND (qty > 5)"),
            "(sku = ?::text) AND (qty > ?)"
        );
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
    }

    #[test]
    fn a_statement_is_explained_again_after_ten_minutes() {
        assert!(explain_waits(1000.0, 1060.0));
        assert!(!explain_waits(1000.0, 1600.0));
    }

    #[test]
    fn plan_nodes_follow_alloys_format() {
        let p: serde_json::Value = serde_json::from_str(r#"{"Node Type": "Hash Join", "Join Type": "Inner", "Total Cost": 10.5, "Plan Rows": 3,
            "Plans": [{"Node Type": "Seq Scan", "Relation Name": "stock", "Schema": "public", "Alias": "s", "Total Cost": 4.0, "Plan Rows": 3, "Filter": "(q > 5)"}]}"#).unwrap();
        let n = plan_node(&p);
        assert_eq!(n["operation"], "Hash Join");
        assert_eq!(n["details"]["estimatedCost"], 6.5);
        assert_eq!(n["details"]["joinAlgorithm"], "hash");
        assert_eq!(n["children"][0]["details"]["condition"], "(q > ?)");
        assert_eq!(n["children"][0]["details"]["alias"], "s");
        assert_eq!(n["children"][0]["details"]["relation"], "stock");
        assert_eq!(n["children"][0]["details"]["schema"], "public");
        assert!(
            n["details"].get("relation").is_none(),
            "a join names no table"
        );
        assert_eq!(
            rfc3339(UNIX_EPOCH + Duration::from_secs(1_792_990_560)),
            "2026-10-26T04:56:00Z"
        );
    }
}
