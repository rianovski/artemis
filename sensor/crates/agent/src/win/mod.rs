//! The agent on Windows Server (phase 18.7–18.9): one service process that
//! sends host and IIS metrics (windows_exporter's names), IIS request logs and
//! the Event Log, runs the SDK intake on loopback, and follows Artemis Insight
//! (control, update, renewal). No database monitoring here: that runs on
//! Linux VMs and clusters.
//!
//! `artemis-sensor service` is what the service manager starts (install.ps1
//! registers it); `artemis-sensor run` runs the same in a console.

mod eventlog;
mod metrics;
mod pdh;
mod service;

use crate::{env_or, export, hostctl, logs, otlp, remote_write, selfmon, wintext, Config};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

pub const SERVICE_NAME: &str = "ArtemisSensor";

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A NUL-terminated UTF-16 string.
///
/// # Safety
/// `p` is null or points at a NUL-terminated UTF-16 string.
pub unsafe fn from_wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    // SAFETY: the caller promises a terminator.
    while unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    // SAFETY: n characters were just read.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
}

pub fn from_wide_buf(buf: &[u16]) -> String {
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn registry_string(key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::*;
    let (k, v) = (wide(key), wide(value));
    let mut size = 0u32;
    // SAFETY: a size query on HKLM.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            k.as_ptr(),
            v.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if status != 0 || size == 0 {
        return None;
    }
    let mut buf = vec![0u16; size as usize / 2 + 1];
    // SAFETY: buf holds `size` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            k.as_ptr(),
            v.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    (status == 0).then(|| from_wide_buf(&buf))
}

const CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

/// Product, release and build, e.g. ("Windows Server 2022 Standard", "21H2", "20348").
pub fn os_info() -> (String, String, String) {
    (
        registry_string(CURRENT_VERSION, "ProductName").unwrap_or_else(|| "Windows".into()),
        registry_string(CURRENT_VERSION, "DisplayVersion")
            .or_else(|| registry_string(CURRENT_VERSION, "ReleaseId"))
            .unwrap_or_default(),
        registry_string(CURRENT_VERSION, "CurrentBuild").unwrap_or_default(),
    )
}

pub fn os_version() -> String {
    let (product, _, build) = os_info();
    if build.is_empty() {
        product
    } else {
        format!("{product} (build {build})")
    }
}

/// IIS's sites from its configuration, or none when IIS is not installed.
fn iis_sites() -> Vec<wintext::Site> {
    let windir = std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into());
    let path = PathBuf::from(windir).join(r"System32\inetsrv\config\applicationHost.config");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let vars = |name: &str| std::env::var(name).ok();
    match wintext::iis_sites(&text, &vars) {
        Ok(sites) => sites,
        Err(e) => {
            crate::log::warn("IIS configuration unreadable", &[("err", &e)]);
            Vec::new()
        }
    }
}

fn list(name: &str, default: &str) -> Vec<String> {
    env_or(name, default)
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn main(as_service: bool) {
    if as_service {
        service::dispatch();
    } else if let Err(e) = run() {
        crate::log::warn("stopped", &[("err", &e)]);
        std::process::exit(1);
    }
}

pub fn run() -> Result<(), String> {
    let cfg = Config::from_env()?;
    if let Err(code) = hostctl::startup(&cfg.state_dir) {
        hostctl::exit(code);
    }
    std::fs::create_dir_all(&cfg.state_dir).map_err(|e| e.to_string())?;
    let tls = || export::TlsFiles {
        ca: cfg.certs.join("trust-bundle.crt"),
        cert: Some(cfg.certs.join("collector.crt")),
        key: Some(cfg.certs.join("collector.key")),
    };

    let found = iis_sites();
    let sites = Arc::new(Mutex::new(to_log_sites(&found)));
    let mut facts = hostctl::Facts::detect("windows");
    facts.docker = false;
    facts.iis = !found.is_empty();
    facts.iis_sites = Some(found.iter().map(|s| s.name.clone()).collect());
    let facts = Arc::new(Mutex::new(facts));

    let events = (env_or("ARTEMIS_EVENTLOG", "on") != "off").then(|| {
        eventlog::start(
            &cfg.state_dir,
            list("ARTEMIS_EVENT_CHANNELS", "Application,System"),
            env_or("ARTEMIS_EVENT_LEVEL", "3").parse().unwrap_or(3),
            env_or("ARTEMIS_SECURITY_EVENTS", "on") != "off",
        )
    });
    let log_stats = Arc::new(Mutex::new(logs::Stats {
        lines: 0,
        dropped_lines: 0,
        deferred_ticks: 0,
        sent_batches: 0,
        failed_batches: 0,
        spool_bytes: 0,
    }));
    let log_cfg = logs::Config {
        host_root: PathBuf::from(r"C:\"),
        state_dir: cfg.state_dir.clone(),
        namespaces: Vec::new(),
        exclude_namespaces: Vec::new(),
        cluster: cfg.cluster.clone(),
        node: cfg.node.clone(),
        project: cfg.project.clone(),
        env: cfg.env.clone(),
        runtime_events: None,
        runtime_native: None,
        sbom: None,
        vm: true,
        files: cfg.log_files.clone(),
        journal: None,
        platform: "windows",
        docker: false,
        iis: (env_or("ARTEMIS_IIS_LOGS", "on") != "off").then(|| Arc::clone(&sites)),
        events,
        // SAP installs into \usr\sap of any drive.
        sap: crate::sap::places(
            &env_or("ARTEMIS_SAP_AUDIT", "on"),
            ('C'..='Z')
                .map(|d| PathBuf::from(format!(r"{d}:\usr\sap")))
                .collect(),
        ),
    };
    let log_exporter = export::Exporter::new(&cfg.logs_endpoint, "/v1/logs", tls())?;
    let st = Arc::clone(&log_stats);
    std::thread::Builder::new()
        .name("logs".into())
        .spawn(move || logs::run(log_cfg, Arc::new(Mutex::new(Vec::new())), log_exporter, st))
        .map_err(|e| e.to_string())?;

    let no_pods = Arc::new(Mutex::new(Vec::new()));
    let intake = crate::start_intake(&cfg, &no_pods)?;
    let integrations = crate::host_services(&cfg, "windows", Some(Arc::clone(&facts)));

    let remote = remote_write::mode();
    let mut exporter = remote_write::exporter(remote.is_some(), &cfg.endpoint, tls())?;
    let identity = otlp::Identity {
        common: vec![
            ("cluster", cfg.cluster.clone()),
            ("node", cfg.node.clone()),
            ("environment", cfg.env.clone()),
            ("platform", "windows".into()),
            ("project", cfg.project.clone()),
        ],
        resource: vec![
            ("service.name", "artemis-sensor".into()),
            ("service.instance.id", cfg.node.clone()),
        ],
        typed_counters: env_or("ARTEMIS_TYPED_COUNTERS", "false") == "true",
    };
    let mut collector = metrics::Collector::new(list(
        "ARTEMIS_WINDOWS_SERVICES",
        "W3SVC,WAS,ArtemisSensor,MSSQLSERVER,W32Time,WinRM",
    ));
    let start = crate::nanos(SystemTime::now());
    let mut last_payload = 0usize;
    let mut sites_read = Instant::now();
    crate::log::info(
        "started",
        &[
            ("cluster", &cfg.cluster),
            ("node", &cfg.node),
            ("platform", "windows"),
            ("iis_sites", &found.len().to_string()),
        ],
    );
    loop {
        let cycle = Instant::now();
        if hostctl::paused() {
            std::thread::sleep(cfg.interval);
            continue;
        }
        if sites_read.elapsed() > Duration::from_secs(300) {
            sites_read = Instant::now();
            let found = iis_sites();
            if let Ok(mut s) = sites.lock() {
                *s = to_log_sites(&found);
            }
            if let Ok(mut f) = facts.lock() {
                f.iis = !found.is_empty();
                f.iis_sites = Some(found.iter().map(|s| s.name.clone()).collect());
            }
        }
        let mut out = crate::model::Out::default();
        let mut timings = Vec::new();
        let t = Instant::now();
        collector.collect(&mut out);
        timings.push(("host", t.elapsed()));
        integrations.collect(&mut out, &mut timings);
        if let Ok(l) = log_stats.lock() {
            out.counter(
                "artemis_sensor_log_lines_total",
                crate::labels!("result" => "sent"),
                l.lines as f64,
            );
            out.counter(
                "artemis_sensor_log_lines_total",
                crate::labels!("result" => "dropped"),
                l.dropped_lines as f64,
            );
            out.gauge(
                "artemis_sensor_log_spool_bytes",
                Vec::new(),
                l.spool_bytes as f64,
            );
        }
        if let Some(r) = intake
            .as_ref()
            .and_then(|s| s.received.lock().ok().map(|r| *r))
        {
            out.counter(
                "artemis_sensor_intake_batches_total",
                crate::labels!("result" => "accepted"),
                r.0 as f64,
            );
        }
        let series = out.series();
        selfmon::collect(
            &selfmon::Cycle {
                collect: &timings,
                series,
                export: exporter.stats,
                payload_bytes: last_payload,
            },
            &mut out,
        );
        let mut batch = remote_write::Batch::new(
            &identity,
            remote.as_deref(),
            crate::nanos(SystemTime::now()),
            start,
        );
        batch.add(out);
        let bodies = batch.finish();
        last_payload = bodies.iter().map(Vec::len).sum();
        for body in bodies {
            if let Err(err) = exporter.send(body) {
                crate::log::warn("sending to the hub failed", &[("err", &err)]);
            }
        }
        std::thread::sleep(cfg.interval.saturating_sub(cycle.elapsed()));
    }
}

fn to_log_sites(found: &[wintext::Site]) -> Vec<logs::IisSite> {
    found
        .iter()
        .map(|s| logs::IisSite {
            name: s.name.clone(),
            dir: s.log_dir.clone(),
        })
        .collect()
}
