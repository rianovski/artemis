//! Databases added in Artemis Insight (phase 17.3d): no Secret and no chart
//! value. This thread asks Artemis Insight for the cluster's list on the
//! control endpoint (signed with the agent certificate, component
//! "databases"); passwords come sealed to the cluster's key and are opened
//! here with `collector.key`. It sets a database up when an administrator was
//! given (docs/dbm/*-setup.sql, once), checks the connection, runs metrics
//! and DBM for it, and sends what it found with the next request. Passwords
//! stay in memory. Nothing in Kubernetes is needed, so an image update is
//! enough to turn this on.

use super::postgres::Instance;
use super::{mssql, mysql, postgres, DbmExporter};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MONITOR_USER: &str = "artemis_monitor";
const EVERY: Duration = Duration::from_secs(60);
/// A running database's connection is checked again this often.
const RECHECK: Duration = Duration::from_secs(300);

const PG_SETUP: &str = include_str!("../../../../docs/dbm/postgres-setup.sql");
const MYSQL_SETUP: &str = include_str!("../../../../docs/dbm/mysql-setup.sql");
const MSSQL_SETUP: &str = include_str!("../../../../docs/dbm/sqlserver-setup.sql");

/// A database as Artemis Insight sends it (artemis.AgentDatabase).
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
pub struct Item {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub project: String,
    pub engine: String,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub tls: bool,
    /// With `tls`, verify the server's certificate and host name. Absent
    /// (an Artemis Insight older than the switch), TLS is verified, as it was.
    #[serde(default)]
    pub tls_verify: Option<bool>,
    /// PEM certificates of the CA that signs the server's certificate, when
    /// no public one does. Empty means the public roots.
    #[serde(default)]
    pub tls_ca: String,
    pub user: String,
    pub password: Value,
    #[serde(default)]
    pub admin_user: String,
    #[serde(default)]
    pub admin: Option<Value>,
}

#[derive(Debug, Deserialize, Default)]
struct List {
    #[serde(default)]
    items: Vec<Item>,
}

/// Where the agent's certificate lives and where to ask.
pub struct Source {
    pub url: String,
    pub cert: std::path::PathBuf,
    pub key: std::path::PathBuf,
}

/// What is reported per database (artemis.DatabaseReport).
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct Report {
    pub id: i64,
    pub state: String,
    pub message: String,
    pub setup_done: bool,
}

pub enum EngineState {
    Pg(postgres::State),
    My(mysql::State),
    Ms(mssql::State),
}

/// A database this cluster monitors.
pub struct Entry {
    pub id: i64,
    item: Item,
    /// None when its password could not be opened: nothing runs then.
    pub inst: Option<Instance>,
    pub state: EngineState,
    stop: Arc<AtomicBool>,
    checked: Instant,
    report: Report,
}

pub type Shared = Arc<Mutex<Vec<Entry>>>;

impl Drop for Entry {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Percent-encodes a URL user, password or path part.
fn enc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// An ADO value quoted so `;` and `=` stay inside it.
fn ado_quote(value: &str) -> Result<String, String> {
    match (value.contains('"'), value.contains('\'')) {
        (false, _) => Ok(format!("\"{value}\"")),
        (true, false) => Ok(format!("'{value}'")),
        (true, true) => Err("a SQL Server user or password cannot hold both ' and \"".into()),
    }
}

impl Item {
    /// TLS with the server's certificate verified: asked for, or TLS from a
    /// Artemis Insight that sends no `tls_verify`.
    fn verified(&self) -> bool {
        self.tls && self.tls_verify.unwrap_or(true)
    }

    /// The CA to verify against; empty (the public roots) when nothing is verified.
    fn ca(&self) -> &str {
        if self.verified() {
            &self.tls_ca
        } else {
            ""
        }
    }

    /// libpq's sslmode: plain, encrypted only (AlloyDB, Cloud SQL), or verified.
    fn sslmode(&self) -> &'static str {
        match (self.tls, self.verified()) {
            (false, _) => "disable",
            (true, false) => "require",
            (true, true) => "verify-full",
        }
    }
}

/// The DSN of `item` for `user` and `password`; `admin` points SQL Server at master.
pub fn dsn(item: &Item, user: &str, password: &str, admin: bool) -> Result<String, String> {
    let (host, port) = (&item.host, item.port);
    match item.engine.as_str() {
        "postgres" => Ok(format!(
            "postgresql://{}:{}@{host}:{port}/{}?sslmode={}&application_name=artemis-dbm",
            enc(user),
            enc(password),
            enc(if item.database.is_empty() {
                "postgres"
            } else {
                &item.database
            }),
            item.sslmode()
        )),
        "mysql" => Ok(format!(
            "mysql://{}:{}@{host}:{port}/{}",
            enc(user),
            enc(password),
            enc(&item.database)
        )),
        "mssql" => {
            let database = if admin {
                "master"
            } else {
                item.database.as_str()
            };
            // The connection is always encrypted (SQL Server often insists);
            // the certificate is verified only when asked for, as most
            // internal servers have a self-signed one.
            let mut out = format!(
                "server=tcp:{host},{port};user id={};password={};encrypt=true;TrustServerCertificate={}",
                ado_quote(user)?,
                ado_quote(password)?,
                if item.verified() { "false" } else { "true" }
            );
            if !database.is_empty() {
                out.push_str(&format!(";database={}", ado_quote(database)?));
            }
            Ok(out)
        }
        other => Err(format!("unknown engine {other}")),
    }
}

fn sql_literal(text: &str) -> String {
    text.replace('\'', "''")
}

/// The statements outside comments, split at `;` (MySQL's `DELIMITER $$`
/// blocks are one statement each, as the server takes them).
fn statements(script: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut delimiter = ";".to_string();
    let mut current = String::new();
    for line in script.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("--") || trimmed.is_empty() && current.is_empty() {
            continue;
        }
        if let Some(d) = trimmed.strip_prefix("DELIMITER ") {
            delimiter = d.trim().to_string();
            continue;
        }
        let line = match line.find(" --") {
            Some(i) if delimiter == ";" => &line[..i],
            _ => line,
        };
        current.push_str(line);
        current.push('\n');
        if line.trim_end().ends_with(delimiter.as_str()) {
            let text = current.trim_end();
            let text = text[..text.len() - delimiter.len()].trim().to_string();
            if !text.is_empty() {
                out.push(text);
            }
            current.clear();
        }
    }
    out
}

/// PostgreSQL: the setup script with artemis_monitor made or given its new password.
pub fn pg_setup(password: &str) -> Result<String, String> {
    let create = "CREATE USER artemis_monitor WITH PASSWORD 'CHANGE-ME';";
    if !PG_SETUP.contains(create) {
        return Err("the PostgreSQL setup script changed".into());
    }
    let role = format!(
        "DO $artemis$ BEGIN IF NOT EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = '{MONITOR_USER}') THEN CREATE ROLE {MONITOR_USER} LOGIN; END IF; END $artemis$;\nALTER ROLE {MONITOR_USER} WITH LOGIN PASSWORD '{}';",
        sql_literal(password)
    );
    Ok(PG_SETUP.replace(create, &role))
}

/// MySQL: the setup statements for `schema`.
pub fn mysql_setup(password: &str, schema: &str) -> Result<Vec<String>, String> {
    let quoted = password.replace('\\', "\\\\").replace('\'', "''");
    let schema = format!("`{}`", schema.replace('`', "``"));
    let mut out = Vec::new();
    for s in statements(MYSQL_SETUP) {
        let s = s.replace("<schema>", &schema);
        if s.starts_with("CREATE USER IF NOT EXISTS 'artemis_monitor'") {
            out.push(s.replace("'CHANGE-ME'", &format!("'{quoted}'")));
            out.push(format!(
                "ALTER USER '{MONITOR_USER}'@'%' IDENTIFIED BY '{quoted}'"
            ));
        } else {
            out.push(s);
        }
    }
    if out.len() < 5 {
        return Err("the MySQL setup script changed".into());
    }
    Ok(out)
}

/// SQL Server: the setup statements, the login made or given its new password.
pub fn mssql_setup(password: &str) -> Result<Vec<String>, String> {
    let quoted = sql_literal(password);
    let mut out = Vec::new();
    for s in statements(MSSQL_SETUP) {
        if s.eq_ignore_ascii_case("USE master") {
            continue;
        }
        if s.starts_with("CREATE LOGIN artemis_monitor") {
            out.push(format!(
                "IF NOT EXISTS (SELECT 1 FROM sys.server_principals WHERE name = N'{MONITOR_USER}') \
                 CREATE LOGIN {MONITOR_USER} WITH PASSWORD = N'{quoted}', CHECK_POLICY = ON \
                 ELSE ALTER LOGIN {MONITOR_USER} WITH PASSWORD = N'{quoted}'"
            ));
        } else {
            out.push(s);
        }
    }
    if out.len() < 4 {
        return Err("the SQL Server setup script changed".into());
    }
    Ok(out)
}

fn short(e: &str) -> String {
    e.chars().take(600).collect()
}

/// Opens the boxes and builds the instance; also the monitoring password and
/// the administrator's, if any.
type Opened = (Instance, String, Option<String>);

fn open(item: &Item, cluster: &str, key: &crate::dbseal::Keys) -> Result<Opened, String> {
    let aad = |field: &str| format!("{cluster}/{}/{field}", item.id);
    let password = crate::dbseal::open(&item.password, key, &aad("password"))?;
    let admin = match &item.admin {
        Some(b) if !item.admin_user.is_empty() => Some(crate::dbseal::open(b, key, &aad("admin"))?),
        _ => None,
    };
    let inst = Instance {
        instance: item.name.clone(),
        dsn_env: String::new(),
        namespace: item.project.clone(),
        ca_env: item.ca().to_string(),
        dsn: Some(dsn(item, &item.user, &password, false)?),
    };
    Ok((inst, password, admin))
}

fn setup(item: &Item, monitor_password: &str, admin_password: &str) -> Result<(), String> {
    let admin_dsn = dsn(item, &item.admin_user, admin_password, true)?;
    match item.engine.as_str() {
        "postgres" => postgres::run_setup(&admin_dsn, item.ca(), &pg_setup(monitor_password)?),
        "mysql" => mysql::run_setup(&admin_dsn, &mysql_setup(monitor_password, &item.database)?),
        "mssql" => mssql::run_setup(&admin_dsn, item.ca(), &mssql_setup(monitor_password)?),
        other => Err(format!("unknown engine {other}")),
    }
}

fn probe(engine: &str, inst: &Instance) -> Result<String, String> {
    match engine {
        "postgres" => postgres::probe(inst),
        "mysql" => mysql::probe(inst),
        "mssql" => mssql::probe(inst),
        other => Err(format!("unknown engine {other}")),
    }
}

fn checked(engine: &str, inst: &Instance, report: &mut Report) {
    match probe(engine, inst) {
        Ok(version) => {
            report.state = "ok".into();
            report.message = if report.setup_done {
                format!("{MONITOR_USER} was set up; connected to {version}")
            } else {
                format!("connected to {version}")
            };
        }
        Err(e) => {
            report.state = "error".into();
            report.message = short(&format!("cannot connect as {}: {e}", inst_user(inst)));
        }
    }
}

fn inst_user(inst: &Instance) -> String {
    let dsn = inst.dsn();
    if let Some(rest) = dsn.split("://").nth(1) {
        return rest.split(':').next().unwrap_or_default().to_string();
    }
    dsn.split(';')
        .find_map(|p| p.strip_prefix("user id="))
        .unwrap_or_default()
        .trim_matches(|c| c == '"' || c == '\'')
        .to_string()
}

/// A new entry for `item`: opened, set up when asked, checked, and running.
fn start_entry(
    item: &Item,
    cluster: &str,
    key: Option<&crate::dbseal::Keys>,
    ids: &(String, String, String),
    exporter: &DbmExporter,
) -> Entry {
    let mut report = Report {
        id: item.id,
        state: "error".into(),
        message: String::new(),
        setup_done: false,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let state = match item.engine.as_str() {
        "mysql" => EngineState::My(mysql::State::default()),
        "mssql" => EngineState::Ms(mssql::State::default()),
        _ => EngineState::Pg(postgres::State::default()),
    };
    let opened = match key {
        Some(key) => open(item, cluster, key),
        None => Err("collector.key cannot be read".into()),
    };
    let inst = match opened {
        Err(e) => {
            report.message = short(&e);
            None
        }
        Ok((inst, monitor, admin)) => {
            let mut setup_failed = None;
            if let Some(admin) = admin {
                match setup(item, &monitor, &admin) {
                    Ok(()) => report.setup_done = true,
                    Err(e) => {
                        setup_failed =
                            Some(short(&format!("setup as {} failed: {e}", item.admin_user)))
                    }
                }
            }
            checked(&item.engine, &inst, &mut report);
            if let Some(e) = setup_failed {
                report.state = "error".into();
                report.message = e;
            }
            super::spawn_engine(
                &item.engine,
                inst.clone(),
                ids.clone(),
                exporter,
                Some(Arc::clone(&stop)),
            );
            crate::log::info(
                "managed database on",
                &[
                    ("name", &item.name),
                    ("engine", &item.engine),
                    ("state", &report.state),
                ],
            );
            Some(inst)
        }
    };
    Entry {
        id: item.id,
        item: item.clone(),
        inst,
        state,
        stop,
        checked: Instant::now(),
        report,
    }
}

/// Brings `shared` to `items`: new or changed entries start, removed ones
/// stop, running ones are checked again now and then. Returns the reports.
pub fn reconcile(
    shared: &Shared,
    items: &[Item],
    cluster: &str,
    key: Option<&crate::dbseal::Keys>,
    ids: &(String, String, String),
    exporter: &DbmExporter,
) -> Vec<Report> {
    let mut old: Vec<Entry> = shared
        .lock()
        .map(|mut v| std::mem::take(&mut *v))
        .unwrap_or_default();
    let mut next = Vec::with_capacity(items.len());
    for item in items {
        let entry = match old.iter().position(|e| e.id == item.id && &e.item == item) {
            Some(i) => {
                let mut e = old.swap_remove(i);
                if e.checked.elapsed() >= RECHECK {
                    if let Some(inst) = &e.inst {
                        let setup_done = e.report.setup_done;
                        checked(&item.engine, inst, &mut e.report);
                        e.report.setup_done = setup_done;
                    }
                    e.checked = Instant::now();
                }
                e
            }
            None => start_entry(item, cluster, key, ids, exporter),
        };
        next.push(entry);
    }
    drop(old);
    let reports = next.iter().map(|e| e.report.clone()).collect();
    if let Ok(mut v) = shared.lock() {
        *v = next;
    }
    reports
}

/// One request: the reports go out, the list comes back (None when
/// Artemis Insight sends none, i.e. before phase 17.3d).
fn ask(src: &Source, cluster: &str, reports: &[Report]) -> Result<Option<Vec<Item>>, String> {
    let certificate = std::fs::read_to_string(&src.cert).map_err(|e| e.to_string())?;
    let pem = std::fs::read_to_string(&src.key).map_err(|e| e.to_string())?;
    let key = crate::identity::Identity::from_pem(&pem)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let mut payload = json!({"cluster": cluster, "time": now, "state": "run", "component": "databases", "databases": reports});
    // With it, Artemis Insight seals passwords hybrid (dbseal.rs); one that does
    // not know the field ignores it.
    if let Some(kem) = crate::dbseal::KemKey::from_pem(&pem)? {
        payload["kem_key"] = json!(kem.announced());
    }
    // A certificate that is not P-256 says nothing of the P-256 key.
    if key.algorithm() != crate::identity::Algorithm::P256 {
        let point = crate::dbseal::public_point(&crate::dbseal::secret_key(&pem)?);
        payload["seal_point"] = json!(crate::enroll::base64(&point));
    }
    let payload = payload.to_string();
    let signature = key.sign(payload.as_bytes())?;
    let body = json!({"certificate": certificate, "payload": payload, "signature": crate::enroll::base64(&signature)});
    match crate::enroll::public_agent().post(&src.url).send_json(body) {
        Ok(response) => {
            let answer: Value = response.into_json().map_err(|e| e.to_string())?;
            Ok(answer.get("databases").filter(|v| v.is_object()).map(|v| {
                serde_json::from_value::<List>(v.clone())
                    .unwrap_or_default()
                    .items
            }))
        }
        Err(ureq::Error::Status(code, _)) => Err(format!("{} answered {code}", src.url)),
        Err(e) => Err(format!("cannot reach {}: {e}", src.url)),
    }
}

/// The thread that follows the list. When Artemis Insight cannot be reached,
/// what runs keeps running.
pub fn start(shared: Shared, src: Source, ids: (String, String, String), exporter: DbmExporter) {
    let spawned = std::thread::Builder::new()
        .name("managed-dbs".into())
        .spawn(move || {
            let mut reports: Vec<Report> = Vec::new();
            let mut warned = false;
            loop {
                match ask(&src, &ids.0, &reports) {
                    Ok(Some(items)) => {
                        warned = false;
                        let key = std::fs::read_to_string(&src.key)
                            .ok()
                            .and_then(|pem| crate::dbseal::Keys::from_pem(&pem).ok());
                        let next =
                            reconcile(&shared, &items, &ids.0, key.as_ref(), &ids, &exporter);
                        // A change goes out at once rather than a minute later.
                        if next != reports && !next.is_empty() {
                            reports = next;
                            if let Err(e) = ask(&src, &ids.0, &reports) {
                                crate::log::warn(
                                    "sending the database report failed",
                                    &[("err", &e)],
                                );
                            }
                        } else {
                            reports = next;
                        }
                    }
                    Ok(None) => {}
                    Err(e) if !warned => {
                        warned = true;
                        crate::log::warn("asking for the managed databases failed", &[("err", &e)]);
                    }
                    Err(_) => {}
                }
                std::thread::sleep(EVERY);
            }
        });
    if let Err(e) = spawned {
        crate::log::warn(
            "starting managed databases failed",
            &[("err", &e.to_string())],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(engine: &str) -> Item {
        Item {
            id: 7,
            name: "orders-db".into(),
            project: "shop".into(),
            engine: engine.into(),
            host: "10.0.3.11".into(),
            port: 5432,
            database: "orders".into(),
            tls: false,
            tls_verify: None,
            tls_ca: String::new(),
            user: MONITOR_USER.into(),
            password: json!({}),
            admin_user: String::new(),
            admin: None,
        }
    }

    #[test]
    fn tls_switches_pick_sslmode_and_trust() {
        let with = |tls, tls_verify| Item {
            tls,
            tls_verify,
            ..item("postgres")
        };
        let password = std::process::id().to_string();
        let mode = |i: &Item| dsn(i, "mon", &password, false).unwrap();
        assert!(mode(&with(false, None)).contains("sslmode=disable"));
        assert!(mode(&with(false, Some(true))).contains("sslmode=disable"));
        // AlloyDB, Cloud SQL: encrypted, the self-signed certificate not verified.
        assert!(mode(&with(true, Some(false))).contains("sslmode=require"));
        assert!(mode(&with(true, Some(true))).contains("sslmode=verify-full"));
        // An Artemis Insight without the switch: TLS verified, as before.
        assert!(mode(&with(true, None)).contains("sslmode=verify-full"));
        let mssql = |tls, tls_verify| {
            dsn(
                &Item {
                    tls,
                    tls_verify,
                    port: 1433,
                    ..item("mssql")
                },
                "mon",
                &password,
                false,
            )
            .unwrap()
        };
        assert!(mssql(false, None).contains("TrustServerCertificate=true"));
        assert!(mssql(true, Some(false)).contains("TrustServerCertificate=true"));
        assert!(mssql(true, Some(true)).contains("TrustServerCertificate=false"));
        assert!(mssql(true, None).contains("TrustServerCertificate=false"));
    }

    #[test]
    fn a_ca_counts_only_when_the_certificate_is_verified() {
        let with = |tls, tls_verify| Item {
            tls,
            tls_verify,
            tls_ca: "pem".into(),
            ..item("postgres")
        };
        assert_eq!(with(true, Some(true)).ca(), "pem");
        assert_eq!(with(true, Some(false)).ca(), "");
        assert_eq!(with(false, Some(true)).ca(), "");
    }

    #[test]
    fn dsns_keep_awkward_passwords_whole() {
        let pw = "p@ss:w/rd;x=1'\"";
        let pg = dsn(&item("postgres"), "mon", pw, false).unwrap();
        let cfg: ::postgres::Config = pg.parse().unwrap();
        assert_eq!(cfg.get_password(), Some(pw.as_bytes()));
        assert_eq!(cfg.get_dbname(), Some("orders"));
        let my = dsn(&item("mysql"), "mon", pw, false).unwrap();
        let opts = ::mysql::Opts::from_url(&my).unwrap();
        assert_eq!(opts.get_pass(), Some(pw));
        assert_eq!(opts.get_db_name(), Some("orders"));
        // SQL Server: quoted so ; and = stay in the value; both quotes refused.
        assert!(dsn(&item("mssql"), "mon", pw, false).is_err());
        let ms = dsn(&item("mssql"), "mon", "a;b=c'd", true).unwrap();
        assert!(ms.contains("password=\"a;b=c'd\"") && ms.contains("database=\"master\""));
        assert!(tiberius::Config::from_ado_string(&ms).is_ok());
    }

    #[test]
    fn setup_scripts_make_or_reset_the_monitor_user() {
        let pg = pg_setup("Aa9xyz").unwrap();
        assert!(pg.contains("ALTER ROLE artemis_monitor WITH LOGIN PASSWORD 'Aa9xyz'"));
        assert!(!pg.contains("CHANGE-ME") && pg.contains("artemis.explain_statement"));
        let my = mysql_setup("Aa9'x", "shop").unwrap();
        assert!(my
            .iter()
            .any(|s| s == "ALTER USER 'artemis_monitor'@'%' IDENTIFIED BY 'Aa9''x'"));
        assert!(my
            .iter()
            .any(|s| s.starts_with("CREATE PROCEDURE IF NOT EXISTS `shop`.explain_statement")));
        assert!(my.iter().all(|s| !s.contains("CHANGE-ME")
            && !s.contains("DELIMITER")
            && !s.contains("<schema>")));
        let procedure = my
            .iter()
            .find(|s| s.contains("artemis.table_sizes()"))
            .unwrap();
        assert!(
            procedure.ends_with("END"),
            "a $$ block is one statement: {procedure}"
        );
        let ms = mssql_setup("Aa9xyz").unwrap();
        assert!(ms[0].contains("ELSE ALTER LOGIN artemis_monitor WITH PASSWORD = N'Aa9xyz'"));
        assert!(ms
            .iter()
            .any(|s| s == "GRANT VIEW SERVER STATE TO artemis_monitor"));
        assert!(ms
            .iter()
            .all(|s| !s.contains("--") && !s.eq_ignore_ascii_case("USE master")));
    }

    #[test]
    fn a_box_that_does_not_open_runs_nothing_and_says_why() {
        let key = crate::dbseal::Keys {
            p256: p256::SecretKey::from_slice(&[7u8; 32]).unwrap(),
            kem: None,
        };
        let other = p256::SecretKey::from_slice(&[9u8; 32]).unwrap();
        let mut it = item("postgres");
        it.password =
            crate::dbseal::seal("pw", &crate::dbseal::public_point(&other), "c/7/password")
                .unwrap();
        let shared: Shared = Arc::new(Mutex::new(Vec::new()));
        let exporter: DbmExporter = Arc::new(Mutex::new(
            crate::export::Exporter::new(
                "https://127.0.0.1:9/x",
                "/v1/logs",
                crate::export::TlsFiles {
                    // Any readable CA bundle; nothing is sent in this test.
                    ca: ["/etc/ssl/cert.pem", "/etc/ssl/certs/ca-certificates.crt"]
                        .into_iter()
                        .find(|p| std::path::Path::new(p).exists())
                        .unwrap_or("/etc/ssl/cert.pem")
                        .into(),
                    cert: None,
                    key: None,
                },
            )
            .unwrap(),
        ));
        let ids = ("c".to_string(), "p".to_string(), "e".to_string());
        let reports = reconcile(&shared, &[it], "c", Some(&key), &ids, &exporter);
        assert_eq!(reports[0].state, "error");
        assert!(
            reports[0].message.contains("re-enter the password"),
            "{}",
            reports[0].message
        );
        assert!(shared.lock().unwrap()[0].inst.is_none());
        assert!(reconcile(&shared, &[], "c", Some(&key), &ids, &exporter).is_empty());
        assert!(shared.lock().unwrap().is_empty());
    }
}
