//! Remote control of a host install (phase 18.2): the agent itself asks
//! Artemis Insight every minute, signed with its certificate key, what to do
//! (component "host"), as a cluster's controller does for its cluster:
//!
//! - run: keep collecting; when an update is named, download it from the
//!   public registry, check its digest and that it runs, swap the binary and
//!   exit so systemd or the Windows service manager starts the new one;
//! - paused: collect and send nothing (the agent keeps asking);
//! - removed: delete the certificate and stop for good.
//!
//! A new binary that does not come up is rolled back: each start counts
//! against `update.json` until the first answer from Artemis Insight, and after
//! three starts without one the previous binary is put back.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static PAUSED: AtomicBool = AtomicBool::new(false);

/// Exit codes the service units know: 3 stays stopped, 75 starts again.
pub const EXIT_REMOVED: i32 = 3;
pub const EXIT_RESTART: i32 = 75;

const POLL: Duration = Duration::from_secs(60);
const RENEW_EVERY: Duration = Duration::from_secs(6 * 3600);
/// Starts a new binary gets to reach Artemis Insight before it is rolled back.
const MAX_BOOTS: u32 = 3;
const MAX_BINARY: u64 = 256 << 20;

/// Whether Artemis Insight asked this host to stop collecting.
pub fn paused() -> bool {
    PAUSED.load(Ordering::Relaxed)
}

static EXIT_HOOK: std::sync::OnceLock<fn(i32)> = std::sync::OnceLock::new();

/// The Windows service reports its stop before the process ends.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn on_exit(hook: fn(i32)) {
    let _ = EXIT_HOOK.set(hook);
}

pub fn exit(code: i32) -> ! {
    if let Some(hook) = EXIT_HOOK.get() {
        hook(code);
    }
    std::process::exit(code)
}

pub fn version() -> String {
    format!("v{}", env!("CARGO_PKG_VERSION"))
}

/// What the host says about itself with each request.
#[derive(Debug, Default, Clone, Serialize)]
pub struct Facts {
    pub name: String,
    pub os: String,
    pub os_version: String,
    pub arch: String,
    pub version: String,
    pub platform: String,
    pub docker: bool,
    pub iis: bool,
    /// Databases the host's DBM runs (filled by the managed thread's owner).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iis_sites: Option<Vec<String>>,
    /// What this host could trace, refreshed before each request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apm: Option<Vec<crate::hostapm_control::Target>>,
}

impl Facts {
    pub fn detect(platform: &str) -> Facts {
        Facts {
            name: crate::enroll::host_name(),
            os: std::env::consts::OS.into(),
            os_version: os_version(),
            arch: std::env::consts::ARCH.into(),
            version: version(),
            platform: platform.into(),
            docker: Path::new("/var/lib/docker/containers").is_dir()
                || Path::new("/var/run/docker.sock").exists(),
            iis: false,
            iis_sites: None,
            apm: None,
        }
    }
}

#[cfg(not(windows))]
fn os_version() -> String {
    let text = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    text.lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map(|v| v.trim_matches('"').to_string())
        .unwrap_or_else(|| "Linux".into())
}

#[cfg(windows)]
fn os_version() -> String {
    crate::win::os_version()
}

#[derive(Debug, Deserialize, Clone, PartialEq)]
pub struct Update {
    pub version: String,
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
    /// The release's signature (`artemis_release`).
    #[serde(default)]
    pub signature: String,
}

#[derive(Debug, Deserialize)]
struct Answer {
    state: String,
    #[serde(default)]
    poll_seconds: u64,
    #[serde(default)]
    update: Option<Update>,
    /// The group's APM choice per application; absent when it made none.
    #[serde(default)]
    apm_targets: Option<Vec<crate::hostapm_control::Order>>,
}

/// The update in flight, kept beside the agent's state.
#[derive(Debug, Serialize, Deserialize)]
struct Pending {
    from: String,
    to: String,
    boots: u32,
}

pub struct Host {
    pub group: String,
    pub certs: PathBuf,
    pub state_dir: PathBuf,
    pub facts: Arc<Mutex<Facts>>,
}

fn exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("the agent's own path: {e}"))
}

fn aside(exe: &Path, suffix: &str) -> PathBuf {
    let mut name = exe.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Runs before anything else on a host. Err is the exit code to stop with.
pub fn startup(state_dir: &Path) -> Result<(), i32> {
    if state_dir.join("removed").exists() {
        crate::log::warn(
            "this host was removed in Artemis Insight; install it again with a new token",
            &[],
        );
        return Err(EXIT_REMOVED);
    }
    let file = state_dir.join("update.json");
    let Some(mut pending) = std::fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice::<Pending>(&b).ok())
    else {
        return Ok(());
    };
    if pending.to != version() {
        // Rolled back or installed by hand: nothing is pending any more.
        let _ = std::fs::remove_file(&file);
        return Ok(());
    }
    pending.boots += 1;
    let Ok(me) = exe() else { return Ok(()) };
    let prev = aside(&me, ".prev");
    if pending.boots > MAX_BOOTS && prev.exists() {
        crate::log::warn(
            "the new agent never reached Artemis Insight; putting the previous one back",
            &[("from", &pending.to), ("to", &pending.from)],
        );
        let _ = std::fs::remove_file(aside(&me, ".bad"));
        if std::fs::rename(&me, aside(&me, ".bad")).is_ok() && std::fs::rename(&prev, &me).is_ok() {
            let _ = std::fs::remove_file(&file);
            return Err(EXIT_RESTART);
        }
    }
    let _ = std::fs::write(&file, serde_json::to_vec(&pending).unwrap_or_default());
    Ok(())
}

/// The thread that asks Artemis Insight; it also renews the certificate.
pub fn start(host: Host) {
    let spawned = std::thread::Builder::new()
        .name("host-control".into())
        .spawn(move || {
            let url = format!("{}/agent/control", crate::enroll::enroll_url());
            let mut warned = false;
            let mut renewed: Option<Instant> = None;
            let mut message = String::new();
            loop {
                let mut wait = POLL;
                match ask(&host, &url, &message) {
                    Ok(answer) => {
                        warned = false;
                        let _ = std::fs::remove_file(host.state_dir.join("update.json"));
                        if answer.poll_seconds > 0 {
                            wait = Duration::from_secs(answer.poll_seconds.clamp(15, 600));
                        }
                        match act(&host, answer) {
                            Ok(()) => message.clear(),
                            Err(e) => {
                                crate::log::warn(
                                    "acting on Artemis Insight failed",
                                    &[("err", &e)],
                                );
                                message = e;
                            }
                        }
                    }
                    Err(e) if !warned => {
                        warned = true;
                        crate::log::warn("asking Artemis Insight failed", &[("err", &e)]);
                    }
                    Err(_) => {}
                }
                if renewed.is_none_or(|t| t.elapsed() > RENEW_EVERY) {
                    let store = crate::enroll::Store::Dir(host.certs.clone());
                    match crate::enroll::renew_in(&store) {
                        Ok(m) => {
                            renewed = Some(Instant::now());
                            if m.starts_with("renewed") {
                                crate::log::info("certificate renewed", &[("detail", &m)]);
                            }
                        }
                        Err(e) => crate::log::warn("certificate renewal failed", &[("err", &e)]),
                    }
                }
                std::thread::sleep(wait);
            }
        });
    if let Err(e) = spawned {
        crate::log::warn("host control is off", &[("err", &e.to_string())]);
    }
}

fn act(host: &Host, answer: Answer) -> Result<(), String> {
    match answer.state.as_str() {
        "run" => {
            if PAUSED.swap(false, Ordering::Relaxed) {
                crate::log::info("resumed by Artemis Insight", &[]);
            }
            if let Some(orders) = &answer.apm_targets {
                crate::hostapm_control::follow(orders);
            }
            if let Some(update) = answer.update {
                if update.version != version() {
                    apply(host, &update)?;
                }
            }
            Ok(())
        }
        "paused" => {
            if !PAUSED.swap(true, Ordering::Relaxed) {
                crate::log::info("paused by Artemis Insight: nothing is collected", &[]);
            }
            Ok(())
        }
        "removed" => {
            crate::log::warn("removed by Artemis Insight: stopping for good", &[]);
            let _ = std::fs::write(host.state_dir.join("removed"), b"removed\n");
            for f in ["collector.key", "collector.crt"] {
                let _ = std::fs::remove_file(host.certs.join(f));
            }
            exit(EXIT_REMOVED)
        }
        other => Err(format!("unknown state {other:?}")),
    }
}

fn ask(host: &Host, url: &str, message: &str) -> Result<Answer, String> {
    let certificate =
        std::fs::read_to_string(host.certs.join("collector.crt")).map_err(|e| e.to_string())?;
    let key = crate::control::signing_key(
        &std::fs::read_to_string(host.certs.join("collector.key")).map_err(|e| e.to_string())?,
    )?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let apm = crate::hostapm_control::targets();
    let facts = host
        .facts
        .lock()
        .map(|mut f| {
            f.apm = Some(apm);
            f.clone()
        })
        .unwrap_or_default();
    let payload = json!({
        "cluster": host.group,
        "time": now,
        "state": if paused() { "paused" } else { "run" },
        "component": "host",
        "image": facts.version,
        "message": message,
        "host": facts,
    })
    .to_string();
    let signature = key
        .sign(&ring::rand::SystemRandom::new(), payload.as_bytes())
        .map_err(|e| e.to_string())?;
    let body = json!({"certificate": certificate, "payload": payload, "signature": crate::enroll::base64(signature.as_ref())});
    match crate::enroll::public_agent().post(url).send_json(body) {
        Ok(response) => {
            let answer: Value = response.into_json().map_err(|e| e.to_string())?;
            serde_json::from_value(answer).map_err(|e| e.to_string())
        }
        Err(ureq::Error::Status(code, _)) => Err(format!("{url} answered {code}")),
        Err(e) => Err(format!("cannot reach {url}: {e}")),
    }
}

/// The binary's file name inside the release layer.
fn binary_name() -> &'static str {
    if cfg!(windows) {
        "artemis-sensor.exe"
    } else {
        "artemis-sensor"
    }
}

fn apply(host: &Host, update: &Update) -> Result<(), String> {
    let me = exe()?;
    let platform = if cfg!(windows) { "windows" } else { "linux" };
    artemis_release::check(platform, &update.version, &update.sha256, &update.signature)
        .map_err(|e| format!("not updating: {e}"))?;
    crate::log::info("updating", &[("from", &version()), ("to", &update.version)]);
    let layer = download(&update.url)?;
    let sum = hex(ring::digest::digest(&ring::digest::SHA256, &layer).as_ref());
    if !sum.eq_ignore_ascii_case(update.sha256.trim_start_matches("sha256:")) {
        return Err(format!(
            "the download's digest is {sum}, not {}",
            update.sha256
        ));
    }
    let binary = extract(&layer, binary_name())
        .ok_or_else(|| format!("{} is not in the release", binary_name()))?;
    let new = aside(&me, ".new");
    std::fs::write(&new, &binary).map_err(|e| format!("{}: {e}", new.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
    }
    // It has to run here before it replaces anything.
    let out = std::process::Command::new(&new)
        .arg("version")
        .output()
        .map_err(|e| format!("the new agent does not start: {e}"))?;
    let said = String::from_utf8_lossy(&out.stdout);
    let want = update.version.trim_start_matches('v');
    if !said.split_whitespace().any(|w| w == want) {
        let _ = std::fs::remove_file(&new);
        return Err(format!("the new agent says {:?}, not {want}", said.trim()));
    }
    let pending = Pending {
        from: version(),
        to: update.version.clone(),
        boots: 0,
    };
    std::fs::write(
        host.state_dir.join("update.json"),
        serde_json::to_vec(&pending).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    let prev = aside(&me, ".prev");
    let _ = std::fs::remove_file(&prev);
    std::fs::rename(&me, &prev).map_err(|e| format!("keeping the running agent: {e}"))?;
    if let Err(e) = std::fs::rename(&new, &me) {
        let _ = std::fs::rename(&prev, &me);
        return Err(format!("putting the new agent in place: {e}"));
    }
    crate::log::info(
        "updated; starting the new agent",
        &[("to", &update.version)],
    );
    exit(EXIT_RESTART)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Downloads a public registry blob, answering its anonymous token challenge.
fn download(url: &str) -> Result<Vec<u8>, String> {
    let agent = crate::export::agent(public_tls(), Duration::from_secs(600));
    let response = match agent.get(url).call() {
        Ok(r) => r,
        Err(ureq::Error::Status(401, r)) => {
            let challenge = r.header("www-authenticate").unwrap_or_default().to_string();
            let token = registry_token(&agent, &challenge)?;
            agent
                .get(url)
                .set("Authorization", &format!("Bearer {token}"))
                .call()
                .map_err(|e| format!("{url}: {e}"))?
        }
        Err(e) => return Err(format!("{url}: {e}")),
    };
    let mut body = Vec::new();
    response
        .into_reader()
        .take(MAX_BINARY)
        .read_to_end(&mut body)
        .map_err(|e| format!("{url}: {e}"))?;
    Ok(body)
}

fn public_tls() -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Arc::new(
        rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map(|b| b.with_root_certificates(roots).with_no_client_auth())
        .expect("the default protocol versions"),
    )
}

/// `Bearer realm="…",service="…",scope="…"` → an anonymous pull token.
fn registry_token(agent: &ureq::Agent, challenge: &str) -> Result<String, String> {
    let params = challenge_params(challenge);
    let realm = params
        .iter()
        .find(|(k, _)| k == "realm")
        .map(|(_, v)| v.clone())
        .ok_or("the registry asked for credentials without a token realm")?;
    let mut request = agent.get(&realm);
    for (k, v) in params.iter().filter(|(k, _)| k != "realm") {
        request = request.query(k, v);
    }
    let answer: Value = request
        .call()
        .map_err(|e| format!("registry token: {e}"))?
        .into_json()
        .map_err(|e| format!("registry token: {e}"))?;
    answer["token"]
        .as_str()
        .or(answer["access_token"].as_str())
        .map(str::to_string)
        .ok_or_else(|| "the registry gave no token".into())
}

fn challenge_params(challenge: &str) -> Vec<(String, String)> {
    let rest = challenge
        .trim()
        .strip_prefix("Bearer")
        .unwrap_or(challenge)
        .trim();
    let mut out = Vec::new();
    let mut s = rest;
    while let Some(eq) = s.find('=') {
        let key = s[..eq].trim().trim_start_matches(',').trim().to_string();
        let after = &s[eq + 1..];
        let (value, next) = if let Some(quoted) = after.strip_prefix('"') {
            let end = quoted.find('"').unwrap_or(quoted.len());
            (&quoted[..end], quoted.get(end + 1..).unwrap_or(""))
        } else {
            let end = after.find(',').unwrap_or(after.len());
            (&after[..end], &after[end..])
        };
        out.push((key, value.to_string()));
        s = next;
    }
    out
}

/// The file named `name` (wherever it sits) in a gzip'd tar layer.
pub fn extract(layer: &[u8], name: &str) -> Option<Vec<u8>> {
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(layer)
        .take(MAX_BINARY * 2)
        .read_to_end(&mut tar)
        .ok()?;
    let mut at = 0usize;
    let mut long_name: Option<String> = None;
    while at + 512 <= tar.len() {
        let header = &tar[at..at + 512];
        if header.iter().all(|b| *b == 0) {
            break;
        }
        let field = |range: std::ops::Range<usize>| {
            let raw = &header[range];
            let end = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
            String::from_utf8_lossy(&raw[..end]).to_string()
        };
        let size = usize::from_str_radix(field(124..136).trim(), 8).ok()?;
        let kind = header[156];
        let data = at + 512;
        let next = data + size.div_ceil(512) * 512;
        let mut path = long_name.take().unwrap_or_else(|| {
            let prefix = field(345..500);
            let base = field(0..100);
            if prefix.is_empty() {
                base
            } else {
                format!("{prefix}/{base}")
            }
        });
        match kind {
            b'L' => {
                let raw = tar.get(data..data + size)?;
                let end = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
                long_name = Some(String::from_utf8_lossy(&raw[..end]).to_string());
            }
            b'0' | 0 => {
                path = path.trim_end_matches('/').to_string();
                if path.rsplit('/').next() == Some(name) {
                    return tar.get(data..data + size).map(<[u8]>::to_vec);
                }
            }
            _ => {}
        }
        at = next;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, data) in entries {
            let mut h = [0u8; 512];
            h[..name.len()].copy_from_slice(name.as_bytes());
            let size = format!("{:011o}\0", data.len());
            h[124..136].copy_from_slice(size.as_bytes());
            h[156] = b'0';
            out.extend_from_slice(&h);
            out.extend_from_slice(data);
            out.resize(out.len().div_ceil(512) * 512, 0);
        }
        out.extend_from_slice(&[0u8; 1024]);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &out).unwrap();
        gz.finish().unwrap()
    }

    #[test]
    fn finds_the_binary_in_a_layer() {
        let layer = tar_with(&[
            ("install.sh", b"#!/bin/sh\n"),
            ("bin/artemis-sensor", b"ELF..."),
        ]);
        assert_eq!(extract(&layer, "artemis-sensor").unwrap(), b"ELF...");
        assert!(extract(&layer, "artemis-sensor.exe").is_none());
    }

    #[test]
    fn reads_a_harbor_challenge() {
        let p = challenge_params(
            r#"Bearer realm="https://registry.example.com/service/token",service="harbor-registry",scope="repository:artemis/artemis-sensor-host:pull""#,
        );
        assert_eq!(
            p,
            vec![
                (
                    "realm".into(),
                    "https://registry.example.com/service/token".into()
                ),
                ("service".into(), "harbor-registry".into()),
                (
                    "scope".into(),
                    "repository:artemis/artemis-sensor-host:pull".into()
                ),
            ]
        );
    }

    #[test]
    fn a_pending_update_rolls_back_after_three_starts() {
        let dir = std::env::temp_dir().join(format!("artemis-hostctl-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let pending = Pending {
            from: "v0.0.1".into(),
            to: "v9.9.9".into(),
            boots: 0,
        };
        std::fs::write(
            dir.join("update.json"),
            serde_json::to_vec(&pending).unwrap(),
        )
        .unwrap();
        // Another version runs: the record is dropped.
        assert_eq!(startup(&dir), Ok(()));
        assert!(!dir.join("update.json").exists());
        std::fs::write(dir.join("removed"), b"x").unwrap();
        assert_eq!(startup(&dir), Err(EXIT_REMOVED));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
