//! APM for a VM's systemd services (phase 18.6): the same OpenTelemetry
//! zero-code tracers the Kubernetes injector uses, pulled from the registry
//! into `/opt/artemis/apm/<language>`, and a drop-in that points the service
//! at the agent's local intake. Run by the host's owner:
//!
//! ```text
//! artemis-sensor host-apm enable  --unit orders.service --lang java [--service orders] [--restart]
//! artemis-sensor host-apm disable --unit orders.service [--restart]
//! artemis-sensor host-apm status
//! ```
//!
//! The service is restarted only with `--restart`: the owner picks when.
//! A variable the unit already sets that the tracer appends to
//! (JAVA_TOOL_OPTIONS, NODE_OPTIONS, PYTHONPATH) keeps its value, ours after.
#![cfg_attr(windows, allow(dead_code, unused_variables, unused_assignments))]

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

const BASE: &str = "/opt/artemis/apm";
const UNIT_DIR: &str = "/etc/systemd/system";
const DROP_IN: &str = "artemis-apm.conf";
const ENDPOINT: &str = "http://127.0.0.1:4318";

/// The tracer images, as the cluster chart pins them.
pub(crate) fn image(language: &str) -> Option<String> {
    let pinned = match language {
        "java" => "registry.example.com/artemis/autoinstrumentation-java:2.33.1@sha256:59f489585bd395043df1ba7da9287eb6f8b56504bdabb972820db88d74870142",
        "nodejs" => "registry.example.com/artemis/autoinstrumentation-nodejs:0.83.0@sha256:c2b9236d6a6debfa1f91e15184b46f4ccf3ad470aa720b81e74322eb5e95b22c",
        "python" => "registry.example.com/artemis/autoinstrumentation-python:0.66b2@sha256:720712de742917864d39b1de628e390f723d9964821c9e9abe0e02328754f645",
        "dotnet" => "registry.example.com/artemis/autoinstrumentation-dotnet:1.19.0@sha256:89748e39984a4b27fb6069c39e77479efc2339970a6735ef2d50864541a11228",
        // Windows (IIS): the release zip, mirrored by scripts/push-dotnet-windows-tracer.py.
        "dotnet-windows" => "registry.example.com/artemis/autoinstrumentation-dotnet-windows:1.19.1@sha256:76f181004fbd8c6f0fb5092ee5046783a8d4a9c92bb340f00521f68538e3f000",
        _ => return None,
    };
    let key = format!(
        "ARTEMIS_APM_IMAGE_{}",
        language.to_uppercase().replace('-', "_")
    );
    Some(
        std::env::var(&key)
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| pinned.to_string()),
    )
}

pub fn main(args: &[String]) -> Result<(), String> {
    if cfg!(windows) {
        return crate::hostapm_iis::main(args);
    }
    let mut opts: BTreeMap<&str, String> = BTreeMap::new();
    let mut restart = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--restart" => restart = true,
            flag @ ("--unit" | "--container" | "--lang" | "--service") => {
                let v = args.get(i + 1).ok_or(format!("{flag} needs a value"))?;
                opts.insert(flag, v.clone());
                i += 1;
            }
            other => return Err(format!("unknown argument {other}")),
        }
        i += 1;
    }
    // A Docker container (agent 0.20.0): `docker:<project>:<service>` or
    // `docker:<name>`, as `status` lists them; on when Docker next creates it.
    #[cfg(unix)]
    if let Some(name) = opts.get("--container") {
        let on = match args.first().map(String::as_str) {
            Some("enable") => true,
            Some("disable") => false,
            _ => return Err("--container goes with enable or disable".into()),
        };
        let lang = opts.get("--lang").map(String::as_str).unwrap_or("");
        let service = opts.get("--service").map(String::as_str).unwrap_or("");
        crate::docker_apm::set(name, on, lang, service, restart)?;
        println!(
            "{name}: APM {}{}",
            if on { "on" } else { "off" },
            if restart {
                "; its containers restarted"
            } else {
                " at its containers' next start: add --restart to restart them now"
            }
        );
        return Ok(());
    }
    match args.first().map(String::as_str) {
        Some("enable") => {
            let unit = unit_name(opts.get("--unit").ok_or("--unit is required")?)?;
            let lang = opts.get("--lang").ok_or("--lang is required (java, nodejs, python, dotnet)")?;
            let service = opts
                .get("--service")
                .cloned()
                .unwrap_or_else(|| unit.trim_end_matches(".service").to_string());
            enable(&unit, lang, &service, restart)
        }
        Some("disable") => {
            let unit = unit_name(opts.get("--unit").ok_or("--unit is required")?)?;
            disable(&unit, restart)
        }
        Some("status") => {
            status();
            #[cfg(unix)]
            for f in crate::docker_apm::targets() {
                println!(
                    "{}\t{}\t{}{}",
                    f.name,
                    if f.lang.is_empty() { "?" } else { &f.lang },
                    match (f.chosen, f.on) { (true, true) => "on", (false, false) => "off", (true, false) => "on (waits)", (false, true) => "off (waits)" },
                    if f.note.is_empty() { String::new() } else { format!(" — {}", f.note) }
                );
            }
            Ok(())
        }
        _ => Err("usage: artemis-sensor host-apm enable --unit U --lang java|nodejs|python|dotnet [--service S] [--restart] | disable --unit U [--restart] | status".into()),
    }
}

/// `orders` → `orders.service`; anything a unit name cannot hold is refused.
pub(crate) fn unit_name(u: &str) -> Result<String, String> {
    let u = if u.contains('.') {
        u.to_string()
    } else {
        format!("{u}.service")
    };
    let ok = !u.is_empty()
        && u.ends_with(".service")
        && u.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.@:\\".contains(c))
        && !u.contains("..");
    ok.then_some(u)
        .ok_or_else(|| "--unit must name a systemd service".into())
}

fn systemctl(args: &[&str]) -> Result<String, String> {
    let out = Command::new("systemctl")
        .args(args)
        .output()
        .map_err(|e| format!("systemctl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "systemctl {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub(crate) fn enable(unit: &str, lang: &str, service: &str, restart: bool) -> Result<(), String> {
    image(lang).ok_or("--lang is java, nodejs, python or dotnet")?;
    let load = systemctl(&["show", "-p", "LoadState", "--value", unit])?;
    if load.trim() != "loaded" {
        return Err(format!("{unit} is not a loaded systemd unit"));
    }
    if lang == "python" {
        python_supported(&systemctl(&["show", "-p", "ExecStart", "--value", unit])?)?;
    }
    let dir = ensure_tracer(lang)?;
    let existing = unit_env(&systemctl(&["show", "-p", "Environment", "--value", unit])?);
    let env = crate::apm::language_env_at(lang, ENDPOINT, &dir.to_string_lossy(), service);
    let text = drop_in(&env, &existing, &resource_attributes(), unit);
    let path = Path::new(UNIT_DIR).join(format!("{unit}.d"));
    std::fs::create_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    std::fs::write(path.join(DROP_IN), text).map_err(|e| e.to_string())?;
    systemctl(&["daemon-reload"])?;
    if restart {
        systemctl(&["try-restart", unit])?;
        println!("{unit}: APM on ({lang}, service {service}); restarted");
    } else {
        println!("{unit}: APM on at its next restart ({lang}, service {service}); restart it when it suits: systemctl restart {unit}");
    }
    Ok(())
}

/// The pinned tracer of `lang` under `/opt/artemis/apm/<lang>`, pulled when
/// missing or another version: shared by systemd services and containers.
pub(crate) fn ensure_tracer(lang: &str) -> Result<PathBuf, String> {
    let image = image(lang).ok_or("the language is java, nodejs, python or dotnet")?;
    let dir = Path::new(BASE).join(lang);
    let marker = dir.join(".image");
    if std::fs::read_to_string(&marker).ok().as_deref() != Some(image.as_str()) {
        println!("downloading the {lang} tracer ({image})");
        let tmp = Path::new(BASE).join(format!(".{lang}.new"));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
        pull(&image, &tmp, lang)?;
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::rename(&tmp, &dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        std::fs::write(&marker, &image).map_err(|e| e.to_string())?;
    }
    Ok(dir)
}

/// The Python tracer needs Python 3.10 or later (it imports
/// `importlib.metadata.EntryPoints`); RHEL 9's own python3 is 3.9. The
/// unit's interpreter is asked when its ExecStart names one.
fn python_supported(exec_start: &str) -> Result<(), String> {
    let Some(program) = exec_start
        .split(';')
        .find_map(|f| {
            f.trim()
                .trim_start_matches('{')
                .trim()
                .strip_prefix("path=")
        })
        .map(str::trim)
        .filter(|p| {
            p.rsplit('/')
                .next()
                .is_some_and(|b| b.starts_with("python"))
        })
    else {
        // A wrapper (gunicorn, a shell script): its Python is not known here.
        return Ok(());
    };
    let out = Command::new(program)
        .args(["-c", "import sys; print(sys.version_info >= (3, 10))"])
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if String::from_utf8_lossy(&out.stdout).trim() == "True" {
        Ok(())
    } else {
        Err(format!(
            "{program} is older than Python 3.10, which the Python tracer needs; run the service on python3.11 (dnf install python3.11) or instrument it in code"
        ))
    }
}

pub(crate) fn disable(unit: &str, restart: bool) -> Result<(), String> {
    let path = Path::new(UNIT_DIR).join(format!("{unit}.d")).join(DROP_IN);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!("{unit}: APM was not on");
            return Ok(());
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    systemctl(&["daemon-reload"])?;
    if restart {
        systemctl(&["try-restart", unit])?;
    }
    println!(
        "{unit}: APM off{}",
        if restart {
            "; restarted"
        } else {
            " at its next restart"
        }
    );
    Ok(())
}

fn status() {
    let Ok(dir) = std::fs::read_dir(UNIT_DIR) else {
        return;
    };
    let mut any = false;
    for e in dir.flatten() {
        let path = e.path().join(DROP_IN);
        if let Ok(text) = std::fs::read_to_string(&path) {
            let name = e
                .file_name()
                .to_string_lossy()
                .trim_end_matches(".d")
                .to_string();
            let lang = text
                .lines()
                .find_map(|l| l.strip_prefix("# language: "))
                .unwrap_or("?");
            println!("{name}\t{lang}");
            any = true;
        }
    }
    if !any {
        println!("no service has APM on");
    }
}

/// What this VM could trace, for Artemis Insight: units with APM on (their
/// drop-in names the language) and running services whose main process is a
/// runtime a tracer exists for. (unit, language, on)
pub(crate) fn targets() -> Vec<(String, String, bool)> {
    let mut out: Vec<(String, String, bool)> = Vec::new();
    if let Ok(dir) = std::fs::read_dir(UNIT_DIR) {
        for e in dir.flatten() {
            if let Ok(text) = std::fs::read_to_string(e.path().join(DROP_IN)) {
                let unit = e
                    .file_name()
                    .to_string_lossy()
                    .trim_end_matches(".d")
                    .to_string();
                let lang = text
                    .lines()
                    .find_map(|l| l.strip_prefix("# language: "))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                out.push((unit, lang, true));
            }
        }
    }
    let Ok(running) = systemctl(&[
        "list-units",
        "--type=service",
        "--state=running",
        "--no-legend",
        "--plain",
    ]) else {
        return out;
    };
    let units: Vec<&str> = running
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|u| u.ends_with(".service") && !u.starts_with("artemis-"))
        .take(300)
        .collect();
    if units.is_empty() {
        return out;
    }
    let mut args = vec!["show", "-p", "Id", "-p", "MainPID"];
    args.extend(units.iter().copied());
    let Ok(shown) = systemctl(&args) else {
        return out;
    };
    for (unit, pid) in main_pids(&shown) {
        if out.iter().any(|(u, _, _)| *u == unit) {
            continue;
        }
        let exe = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap_or_default();
        if let Some(lang) = exe_language(&exe.file_name().unwrap_or_default().to_string_lossy()) {
            out.push((unit, lang.into(), false));
        }
    }
    out.sort();
    out
}

/// `Id=` and `MainPID=` pairs of `systemctl show`, one block per unit.
fn main_pids(text: &str) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let mut id = String::new();
    for line in text.lines().chain(std::iter::once("")) {
        if let Some(v) = line.strip_prefix("Id=") {
            id = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("MainPID=") {
            if let Ok(pid) = v.trim().parse::<u32>() {
                if pid > 0 && !id.is_empty() {
                    out.push((std::mem::take(&mut id), pid));
                }
            }
        } else if line.trim().is_empty() {
            id.clear();
        }
    }
    out
}

/// The tracer for a service's main program, by its file name.
pub(crate) fn exe_language(name: &str) -> Option<&'static str> {
    match name {
        "java" => Some("java"),
        "node" | "nodejs" => Some("nodejs"),
        "dotnet" => Some("dotnet"),
        n if n.starts_with("python3") || n == "python" => Some("python"),
        _ => None,
    }
}

/// `host.name` and, from the installed agent's settings, the group and
/// environment, so traces name the host as the Hosts tab does.
pub(crate) fn resource_attributes() -> String {
    let mut attrs = vec![format!("host.name={}", crate::enroll::host_name())];
    if let Ok(text) = std::fs::read_to_string("/etc/artemis-sensor/agent.env") {
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("ARTEMIS_ENV=") {
                attrs.push(format!("deployment.environment={}", v.trim()));
            } else if let Some(v) = line.strip_prefix("ARTEMIS_CLUSTER=") {
                attrs.push(format!("service.namespace={}", v.trim()));
            }
        }
    }
    attrs.join(",")
}

/// `systemctl show -p Environment` → name to value (values may be quoted).
fn unit_env(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        let (item, tail) = if let Some(r) = rest.strip_prefix('"') {
            let end = r.find('"').unwrap_or(r.len());
            (&r[..end], r.get(end + 1..).unwrap_or(""))
        } else {
            let end = rest.find(' ').unwrap_or(rest.len());
            (&rest[..end], &rest[end..])
        };
        if let Some((k, v)) = item.split_once('=') {
            out.insert(k.to_string(), v.to_string());
        }
        rest = tail.trim_start();
    }
    out
}

/// The drop-in's text: every variable quoted for systemd.
fn drop_in(
    env: &[(String, serde_json::Value, bool)],
    existing: &BTreeMap<String, String>,
    attributes: &str,
    unit: &str,
) -> String {
    let lang = env
        .iter()
        .find_map(|(k, _, _)| match k.as_str() {
            "JAVA_TOOL_OPTIONS" => Some("java"),
            "NODE_OPTIONS" => Some("nodejs"),
            "PYTHONPATH" => Some("python"),
            "CORECLR_ENABLE_PROFILING" => Some("dotnet"),
            _ => None,
        })
        .unwrap_or("?");
    let mut s = format!(
        "# Written by artemis-sensor host-apm (phase 18.6). Remove with:\n#   artemis-sensor host-apm disable --unit {unit}\n# language: {lang}\n[Service]\n"
    );
    let quote = |v: &str| {
        v.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    };
    let mut put = |k: &str, v: &str| {
        s.push_str(&format!("Environment=\"{}={}\"\n", k, quote(v)));
    };
    for (k, v, append) in env {
        let v = v.as_str().unwrap_or_default();
        let value = match (append, existing.get(k)) {
            (true, Some(theirs)) if !theirs.is_empty() => {
                let sep = if k == "PYTHONPATH" { ":" } else { " " };
                format!("{theirs}{sep}{v}")
            }
            (false, Some(theirs)) if k == "OTEL_SERVICE_NAME" => theirs.clone(),
            _ => v.to_string(),
        };
        put(k, &value);
    }
    let attrs = match existing.get("OTEL_RESOURCE_ATTRIBUTES") {
        Some(theirs) if !theirs.is_empty() => format!("{theirs},{attributes}"),
        _ => attributes.to_string(),
    };
    put("OTEL_RESOURCE_ATTRIBUTES", &attrs);
    s
}

// --- Registry pull (OCI distribution, anonymous) ---

struct Reference {
    host: String,
    repo: String,
    reference: String,
}

fn parse_reference(image: &str) -> Option<Reference> {
    let (host, rest) = image.split_once('/')?;
    let (name, reference) = match rest.split_once('@') {
        Some((n, d)) => (n, d.to_string()),
        None => {
            let (n, t) = rest.rsplit_once(':')?;
            (n, t.to_string())
        }
    };
    let repo = name.split(':').next()?.to_string();
    Some(Reference {
        host: host.to_string(),
        repo,
        reference,
    })
}

struct Registry {
    agent: ureq::Agent,
    host: String,
    token: Option<String>,
}

impl Registry {
    fn new(host: &str) -> Result<Registry, String> {
        let mut b = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(600));
        if let Some(p) = std::env::var("HTTPS_PROXY").ok().filter(|p| !p.is_empty()) {
            b = b.proxy(ureq::Proxy::new(p).map_err(|e| e.to_string())?);
        }
        Ok(Registry {
            agent: b.build(),
            host: host.to_string(),
            token: None,
        })
    }

    fn get(&mut self, path: &str, accept: &str) -> Result<ureq::Response, String> {
        let url = format!("https://{}{path}", self.host);
        for _ in 0..2 {
            let mut req = self.agent.get(&url).set("Accept", accept);
            if let Some(t) = &self.token {
                req = req.set("Authorization", &format!("Bearer {t}"));
            }
            match req.call() {
                Ok(r) => return Ok(r),
                Err(ureq::Error::Status(401, r)) if self.token.is_none() => {
                    let challenge = r.header("WWW-Authenticate").unwrap_or_default().to_string();
                    self.token = Some(self.anonymous_token(&challenge)?);
                }
                Err(e) => return Err(format!("{url}: {e}")),
            }
        }
        Err(format!("{url}: unauthorized"))
    }

    /// The bearer token a registry hands anonymous pulls.
    fn anonymous_token(&self, challenge: &str) -> Result<String, String> {
        let field = |name: &str| {
            challenge
                .split(&format!("{name}=\""))
                .nth(1)
                .and_then(|r| r.split('"').next())
                .map(str::to_string)
        };
        let realm = field("realm").ok_or("the registry asked for credentials")?;
        let mut req = self.agent.get(&realm);
        for k in ["service", "scope"] {
            if let Some(v) = field(k) {
                req = req.query(k, &v);
            }
        }
        let body: serde_json::Value = req
            .call()
            .map_err(|e| format!("registry token: {e}"))?
            .into_json()
            .map_err(|e| e.to_string())?;
        body["token"]
            .as_str()
            .or(body["access_token"].as_str())
            .map(str::to_string)
            .ok_or("the registry gave no token".into())
    }
}

const MANIFESTS: &str = "application/vnd.oci.image.index.v1+json,application/vnd.docker.distribution.manifest.list.v2+json,application/vnd.oci.image.manifest.v1+json,application/vnd.docker.distribution.manifest.v2+json";

/// Pulls `image` (linux/amd64) and writes the tracer's files under `dest`.
pub(crate) fn pull(image: &str, dest: &Path, lang: &str) -> Result<(), String> {
    let r = parse_reference(image).ok_or_else(|| format!("bad image reference {image}"))?;
    let mut reg = Registry::new(&r.host)?;
    let mut manifest: serde_json::Value = reg
        .get(
            &format!("/v2/{}/manifests/{}", r.repo, r.reference),
            MANIFESTS,
        )?
        .into_json()
        .map_err(|e| e.to_string())?;
    if let Some(list) = manifest["manifests"].as_array() {
        let digest = list
            .iter()
            .find(|m| m["platform"]["os"] == "linux" && m["platform"]["architecture"] == "amd64")
            .and_then(|m| m["digest"].as_str())
            .ok_or("the tracer image has no linux/amd64 build")?
            .to_string();
        manifest = reg
            .get(&format!("/v2/{}/manifests/{digest}", r.repo), MANIFESTS)?
            .into_json()
            .map_err(|e| e.to_string())?;
    }
    let layers = manifest["layers"]
        .as_array()
        .ok_or("the manifest lists no layers")?;
    let mut written = 0;
    for layer in layers {
        let digest = layer["digest"].as_str().ok_or("a layer has no digest")?;
        let mut body = Vec::new();
        reg.get(&format!("/v2/{}/blobs/{digest}", r.repo), "*/*")?
            .into_reader()
            .take(1 << 30)
            .read_to_end(&mut body)
            .map_err(|e| e.to_string())?;
        let sum = ring::digest::digest(&ring::digest::SHA256, &body);
        let hex: String = sum.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        if digest != format!("sha256:{hex}") {
            return Err(format!("layer {digest} does not match its digest"));
        }
        written += untar(&mut flate2::read::GzDecoder::new(&body[..]), dest, lang)?;
    }
    if written == 0 {
        return Err("the image held no tracer files".into());
    }
    Ok(())
}

/// Which file of the image goes where: Java's single jar, else everything
/// under `/autoinstrumentation/` (as the cluster injector copies them).
fn tracer_path(lang: &str, name: &str) -> Option<PathBuf> {
    let name = name.trim_start_matches("./").trim_start_matches('/');
    let rel = if lang == "java" {
        (name == "javaagent.jar").then_some(name)?
    } else {
        name.strip_prefix("autoinstrumentation/")?
    };
    let p = Path::new(rel);
    if rel.is_empty()
        || p.components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    Some(p.to_path_buf())
}

/// A minimal ustar/PAX/GNU reader: regular files, directories and symlinks
/// of the tracer, nothing outside `dest`. Returns the files written.
fn untar(r: &mut dyn Read, dest: &Path, lang: &str) -> Result<usize, String> {
    let mut written = 0;
    let mut long_name: Option<String> = None;
    let mut long_link: Option<String> = None;
    loop {
        let mut h = [0u8; 512];
        if read_full(r, &mut h)? < 512 || h.iter().all(|b| *b == 0) {
            return Ok(written);
        }
        let field = |a: usize, b: usize| {
            let s = &h[a..b];
            let end = s.iter().position(|c| *c == 0).unwrap_or(s.len());
            String::from_utf8_lossy(&s[..end]).into_owned()
        };
        let size = u64::from_str_radix(field(124, 136).trim(), 8).unwrap_or(0);
        let kind = h[156];
        let mut data = Vec::new();
        if matches!(kind, b'x' | b'L' | b'K') || kind == b'0' || kind == 0 {
            if size > 512 << 20 {
                return Err("a tracer file is too large".into());
            }
            data.resize(size as usize, 0);
            read_full(r, &mut data)?;
        } else {
            skip(r, size)?;
        }
        skip(r, (512 - size % 512) % 512)?;
        let mut name = field(0, 100);
        let prefix = field(345, 500);
        if !prefix.is_empty() {
            name = format!("{prefix}/{name}");
        }
        let mut link = field(157, 257);
        match kind {
            b'x' => {
                for rec in String::from_utf8_lossy(&data).lines() {
                    if let Some((_, kv)) = rec.split_once(' ') {
                        if let Some(v) = kv.strip_prefix("path=") {
                            long_name = Some(v.to_string());
                        } else if let Some(v) = kv.strip_prefix("linkpath=") {
                            long_link = Some(v.to_string());
                        }
                    }
                }
                continue;
            }
            b'L' => {
                long_name = Some(
                    String::from_utf8_lossy(&data)
                        .trim_end_matches('\0')
                        .to_string(),
                );
                continue;
            }
            b'K' => {
                long_link = Some(
                    String::from_utf8_lossy(&data)
                        .trim_end_matches('\0')
                        .to_string(),
                );
                continue;
            }
            _ => {}
        }
        if let Some(n) = long_name.take() {
            name = n;
        }
        if let Some(l) = long_link.take() {
            link = l;
        }
        let Some(rel) = tracer_path(lang, &name) else {
            continue;
        };
        let out = dest.join(&rel);
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        match kind {
            b'0' | 0 => {
                let mode = u32::from_str_radix(field(100, 108).trim(), 8).unwrap_or(0o644) & 0o755;
                let _ = std::fs::remove_file(&out);
                std::fs::write(&out, &data).map_err(|e| format!("{}: {e}", out.display()))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(
                        &out,
                        std::fs::Permissions::from_mode(mode | 0o444),
                    );
                }
                written += 1;
            }
            b'5' => std::fs::create_dir_all(&out).map_err(|e| e.to_string())?,
            #[cfg(unix)]
            b'2' if !link.starts_with('/')
                && !Path::new(&link)
                    .components()
                    .any(|c| c == std::path::Component::ParentDir) =>
            {
                let _ = std::fs::remove_file(&out);
                let _ = std::os::unix::fs::symlink(&link, &out);
            }
            _ => {}
        }
    }
}

fn read_full(r: &mut dyn Read, buf: &mut [u8]) -> Result<usize, String> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(n)
}

fn skip(r: &mut dyn Read, n: u64) -> Result<(), String> {
    std::io::copy(&mut r.take(n), &mut std::io::sink()).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_main_pids() {
        let text = "Id=orders.service\nMainPID=412\n\nId=cron.service\nMainPID=0\n\nMainPID=7\nId=billing.service\n";
        assert_eq!(main_pids(text), vec![("orders.service".to_string(), 412)]);
    }

    #[test]
    fn knows_runtimes() {
        assert_eq!(exe_language("java"), Some("java"));
        assert_eq!(exe_language("python3.11"), Some("python"));
        assert_eq!(exe_language("node"), Some("nodejs"));
        assert_eq!(exe_language("nginx"), None);
    }

    use super::*;

    #[test]
    fn python_check_reads_the_units_interpreter() {
        // Not a python program: not checked.
        assert!(
            python_supported("{ path=/usr/bin/java ; argv[]=/usr/bin/java -jar a.jar ; }").is_ok()
        );
        assert!(python_supported("").is_ok());
        // A python program that cannot run is refused with the reason.
        let err = python_supported(
            "{ path=/nonexistent/python3 ; argv[]=/nonexistent/python3 app.py ; }",
        )
        .unwrap_err();
        assert!(err.contains("/nonexistent/python3"), "{err}");
    }

    #[test]
    fn units_are_checked_and_completed() {
        assert_eq!(unit_name("orders").unwrap(), "orders.service");
        assert_eq!(unit_name("app@1.service").unwrap(), "app@1.service");
        assert!(unit_name("../etc/passwd").is_err());
        assert!(unit_name("x.socket").is_err());
        assert!(unit_name("a b").is_err());
    }

    #[test]
    fn unit_environment_is_parsed() {
        let env =
            unit_env(r#"JAVA_HOME=/usr/lib/jvm "JAVA_TOOL_OPTIONS=-Xmx512m -Dx=1" PORT=8080"#);
        assert_eq!(env["JAVA_TOOL_OPTIONS"], "-Xmx512m -Dx=1");
        assert_eq!(env["PORT"], "8080");
        assert!(unit_env("").is_empty());
    }

    #[test]
    fn drop_in_appends_to_the_units_own_values() {
        let env = crate::apm::language_env_at("java", ENDPOINT, "/opt/artemis/apm/java", "orders");
        let existing = unit_env(r#""JAVA_TOOL_OPTIONS=-Xmx512m" OTEL_SERVICE_NAME=orders-api"#);
        let text = drop_in(&env, &existing, "host.name=web01", "orders.service");
        assert!(text.contains("[Service]\n"));
        assert!(text.contains("# language: java"));
        assert!(text.contains(r#"Environment="JAVA_TOOL_OPTIONS=-Xmx512m -javaagent:/opt/artemis/apm/java/javaagent.jar""#), "{text}");
        assert!(text.contains(r#"Environment="OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318""#));
        assert!(
            text.contains(r#"Environment="OTEL_SERVICE_NAME=orders-api""#),
            "the team's name wins"
        );
        assert!(text.contains(r#"Environment="OTEL_RESOURCE_ATTRIBUTES=host.name=web01""#));
        let py = crate::apm::language_env_at("python", ENDPOINT, "/opt/artemis/apm/python", "etl");
        let text = drop_in(
            &py,
            &unit_env("PYTHONPATH=/srv/etl"),
            "host.name=web01",
            "etl.service",
        );
        assert!(
            text.contains("PYTHONPATH=/srv/etl:/opt/artemis/apm/python/"),
            "{text}"
        );
    }

    #[test]
    fn references_and_tracer_paths() {
        let r = parse_reference("registry.example.com/artemis/autoinstrumentation-java:2.33.1@sha256:ab")
            .unwrap();
        assert_eq!(
            (r.host.as_str(), r.repo.as_str(), r.reference.as_str()),
            (
                "registry.example.com",
                "artemis/autoinstrumentation-java",
                "sha256:ab"
            )
        );
        let r = parse_reference("localhost:5000/a/b:1").unwrap();
        assert_eq!((r.repo.as_str(), r.reference.as_str()), ("a/b", "1"));
        assert_eq!(
            tracer_path("java", "javaagent.jar"),
            Some(PathBuf::from("javaagent.jar"))
        );
        assert_eq!(tracer_path("java", "etc/passwd"), None);
        assert_eq!(
            tracer_path("nodejs", "./autoinstrumentation/autoinstrumentation.js"),
            Some(PathBuf::from("autoinstrumentation.js"))
        );
        assert_eq!(
            tracer_path("python", "autoinstrumentation/../../etc/x"),
            None
        );
        assert_eq!(tracer_path("python", "usr/bin/python"), None);
    }

    #[test]
    fn untar_writes_only_the_tracer() {
        fn entry(name: &str, body: &[u8], kind: u8) -> Vec<u8> {
            let mut h = [0u8; 512];
            h[..name.len()].copy_from_slice(name.as_bytes());
            h[100..107].copy_from_slice(b"0000644");
            let size = format!("{:011o}", body.len());
            h[124..135].copy_from_slice(size.as_bytes());
            h[156] = kind;
            let mut out = h.to_vec();
            out.extend_from_slice(body);
            out.resize(out.len() + (512 - body.len() % 512) % 512, 0);
            out
        }
        let mut tar = Vec::new();
        tar.extend(entry("autoinstrumentation/", b"", b'5'));
        tar.extend(entry(
            "autoinstrumentation/autoinstrumentation.js",
            b"require('x')",
            b'0',
        ));
        tar.extend(entry("etc/passwd", b"root", b'0'));
        tar.extend(entry("autoinstrumentation/../../escape", b"no", b'0'));
        tar.extend([0u8; 1024]);
        let dest = std::env::temp_dir().join(format!("artemis-untar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dest);
        std::fs::create_dir_all(&dest).unwrap();
        let n = untar(&mut &tar[..], &dest, "nodejs").unwrap();
        assert_eq!(n, 1);
        assert_eq!(
            std::fs::read(dest.join("autoinstrumentation.js")).unwrap(),
            b"require('x')"
        );
        assert!(!dest.join("etc").exists());
        std::fs::remove_dir_all(dest).ok();
    }
}
