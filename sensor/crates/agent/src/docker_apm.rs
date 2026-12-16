//! APM for a VM's Docker containers (agent 0.20.0), with no change to the
//! application or its compose file.
//!
//! Docker runs every new container through the agent's runtime
//! (`/usr/local/libexec/artemis-runc`, set as Docker's `default-runtime` by
//! install.sh). For `create`, a child process (`artemis-sensor oci-inject`)
//! adds the pinned OpenTelemetry tracer to the container's OCI spec when the
//! host group turned tracing on for it: a read-only bind of
//! `/opt/artemis/apm/<language>` and the tracer's variables, pointing at the
//! agent's intake on the Docker bridge. Whatever the child does, the runtime
//! then executes runc with the same arguments, so a container always starts.
//!
//! A choice applies when Docker next creates the container: the next deploy,
//! or `docker compose up -d --force-recreate <service>`.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The group's choice, written by the agent, read by the runtime.
pub const CHOICE: &str = "/var/lib/artemis-sensor/apm-containers.json";
const CONTAINERS: &str = "/var/lib/docker/containers";
const DAEMON_JSON: &str = "/etc/docker/daemon.json";
/// Docker's name for the agent's runtime.
pub const RUNTIME: &str = "artemis";
/// Kept on uninstall: containers created with it still name it, and without
/// the agent it runs runc alone.
pub const SHIM: &str = "/usr/local/libexec/artemis-runc";
/// Set in a traced container, so the agent sees which run with the tracer.
const MARKER: &str = "ARTEMIS_APM_CONTAINER";
const PREFIX: &str = "docker:";

/// A container, from Docker's record of it.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Meta {
    pub id: String,
    pub name: String,
    pub project: String,
    pub service: String,
    /// `artemis.example.com/service` on the container, when set.
    pub label_service: String,
    pub running: bool,
    pub pid: u32,
}

pub fn meta(record: &[u8], id: &str) -> Option<Meta> {
    let v: Value = serde_json::from_slice(record).ok()?;
    let label = |k: &str| {
        v.pointer("/Config/Labels")
            .and_then(|l| l.get(k))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    Some(Meta {
        id: id.to_string(),
        name: v
            .get("Name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_start_matches('/')
            .to_string(),
        project: label("com.docker.compose.project"),
        service: label("com.docker.compose.service"),
        label_service: label("artemis.example.com/service"),
        running: v
            .pointer("/State/Running")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        pid: v
            .pointer("/State/Pid")
            .and_then(Value::as_u64)
            .and_then(|p| u32::try_from(p).ok())
            .unwrap_or(0),
    })
}

fn read_meta(id: &str) -> Option<Meta> {
    let path = Path::new(CONTAINERS).join(id).join("config.v2.json");
    meta(&std::fs::read(path).ok()?, id)
}

/// The application a container is, across recreations: the compose project
/// and service, else the container's name.
pub fn target_name(m: &Meta) -> String {
    if !m.project.is_empty() && !m.service.is_empty() {
        format!("{PREFIX}{}:{}", m.project, m.service)
    } else {
        format!("{PREFIX}{}", m.name)
    }
}

/// The service its spans carry: the container's own label, the compose
/// service, else the container's name.
pub fn service_name(m: &Meta) -> String {
    [&m.label_service, &m.service, &m.name]
        .into_iter()
        .find(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| m.id.chars().take(12).collect())
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Chosen {
    pub lang: String,
    #[serde(default)]
    pub service: String,
}

pub fn load_choice(path: &Path) -> BTreeMap<String, Chosen> {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| serde_json::from_value(v.get("containers")?.clone()).ok())
        .unwrap_or_default()
}

fn save_choice(path: &Path, choice: &BTreeMap<String, Chosen>) -> Result<(), String> {
    let text =
        serde_json::to_vec_pretty(&json!({ "containers": choice })).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.new");
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Whether Docker creates containers through the agent's runtime.
pub fn runtime_installed() -> bool {
    std::fs::read(DAEMON_JSON)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .is_some_and(|v| v.get("default-runtime").and_then(Value::as_str) == Some(RUNTIME))
}

/// One running application this host's Docker could trace.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub name: String,
    pub lang: String,
    pub service: String,
    /// Some container of it runs with the tracer now.
    pub on: bool,
    /// The group's choice is on.
    pub chosen: bool,
    /// What is not as chosen yet, and why.
    pub note: String,
}

/// Running containers whose main program has a tracer, or that are traced
/// or chosen; replicas of one compose service are one application.
pub fn targets() -> Vec<Found> {
    let choice = load_choice(Path::new(CHOICE));
    let Ok(dir) = std::fs::read_dir(CONTAINERS) else {
        return Vec::new();
    };
    let mut out: BTreeMap<String, Found> = BTreeMap::new();
    let mut older: BTreeMap<String, Meta> = BTreeMap::new();
    for e in dir.flatten().take(500) {
        let id = e.file_name().to_string_lossy().to_string();
        let Some(m) = read_meta(&id).filter(|m| m.running && m.pid > 0) else {
            continue;
        };
        let name = target_name(&m);
        let exe = std::fs::read_link(format!("/proc/{}/exe", m.pid)).unwrap_or_default();
        let lang =
            crate::hostapm::exe_language(&exe.file_name().unwrap_or_default().to_string_lossy())
                .unwrap_or("")
                .to_string();
        let on = traced(m.pid);
        let chosen = choice.get(&name);
        if lang.is_empty() && !on && chosen.is_none() {
            continue;
        }
        let f = out.entry(name.clone()).or_insert_with(|| Found {
            name,
            lang: chosen
                .map(|c| c.lang.clone())
                .filter(|l| !l.is_empty())
                .unwrap_or(lang),
            service: service_name(&m),
            on: false,
            chosen: chosen.is_some(),
            note: String::new(),
        });
        f.on |= on;
        if container_runtime(&id) != RUNTIME {
            older.entry(f.name.clone()).or_insert(m);
        }
    }
    let ready = runtime_installed();
    for f in out.values_mut() {
        f.note = match (f.chosen, f.on) {
            (true, false) if !ready => "Docker on this host does not run the agent's runtime yet: run the agent's install.sh again".into(),
            (true, false) | (false, true) => match older.get(&f.name) {
                Some(m) => recreate_note(m),
                None => "follows when its containers restart".into(),
            },
            _ => String::new(),
        };
    }
    out.into_values().collect()
}

/// Turns tracing on or off for an application. With `restart`, its running
/// containers that Docker made through the agent's runtime restart now (each
/// start reads the choice); one made before through runc keeps runc until
/// it is created again, which the error says.
pub fn set(name: &str, on: bool, lang: &str, service: &str, restart: bool) -> Result<(), String> {
    let path = Path::new(CHOICE);
    let mut choice = load_choice(path);
    let before = choice.clone();
    if on {
        if lang.is_empty() {
            return Err("its runtime is not known: choose the language".into());
        }
        if !runtime_installed() {
            return Err("Docker on this host does not run the agent's runtime yet: run the agent's install.sh again".into());
        }
        crate::hostapm::ensure_tracer(lang)?;
        choice.insert(
            name.to_string(),
            Chosen {
                lang: lang.to_string(),
                service: service.to_string(),
            },
        );
    } else {
        choice.remove(name);
    }
    if choice != before {
        save_choice(path, &choice)?;
    }
    if !restart {
        return Ok(());
    }
    let mut older = Vec::new();
    for (m, runtime) in running(name) {
        // Already as chosen: left alone, so asking again restarts nothing.
        if traced(m.pid) == on {
            continue;
        }
        if runtime == RUNTIME {
            restart_container(&m.id).map_err(|e| format!("{}: restart failed: {e}", m.name))?;
            crate::log::info("container restarted for APM", &[("container", &m.name)]);
        } else {
            older.push(m);
        }
    }
    match older.first() {
        None => Ok(()),
        Some(m) => Err(recreate_note(m)),
    }
}

/// Why a container made through runc does not follow, and what does it.
fn recreate_note(m: &Meta) -> String {
    let how = if m.service.is_empty() {
        format!("docker rm -f {0} and run it again", m.name)
    } else {
        format!(
            "in its compose directory: docker compose rm -s -f {0} && docker compose up -d --no-deps {0}",
            m.service
        )
    };
    format!(
        "{} was created before container APM, through runc: create it once more ({how}); after that this switch restarts it by itself",
        m.name
    )
}

/// The running containers of an application, with the runtime Docker made
/// each with.
fn running(name: &str) -> Vec<(Meta, String)> {
    let Ok(dir) = std::fs::read_dir(CONTAINERS) else {
        return Vec::new();
    };
    dir.flatten()
        .filter_map(|e| {
            let id = e.file_name().to_string_lossy().to_string();
            let m = read_meta(&id).filter(|m| m.running && target_name(m) == name)?;
            let runtime = container_runtime(&id);
            Some((m, runtime))
        })
        .collect()
}

/// Whether a container's main process runs with the tracer.
fn traced(pid: u32) -> bool {
    std::fs::read(format!("/proc/{pid}/environ"))
        .map(|b| {
            b.split(|c| *c == 0)
                .any(|kv| kv.starts_with(format!("{MARKER}=").as_bytes()))
        })
        .unwrap_or(false)
}

/// `HostConfig.Runtime` of a container: fixed when Docker created it.
fn container_runtime(id: &str) -> String {
    std::fs::read(Path::new(CONTAINERS).join(id).join("hostconfig.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("Runtime").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| "runc".into())
}

/// `POST /containers/<id>/restart` on Docker's socket (the agent's unit
/// allows Unix sockets; no docker CLI, which writes under $HOME).
fn restart_container(id: &str) -> Result<(), String> {
    use std::io::{Read, Write};
    if !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("not a container ID".into());
    }
    let mut s = std::os::unix::net::UnixStream::connect("/var/run/docker.sock")
        .map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(60)))
        .map_err(|e| e.to_string())?;
    write!(
        s,
        "POST /containers/{id}/restart?t=10 HTTP/1.0\r\nHost: docker\r\nContent-Length: 0\r\n\r\n"
    )
    .map_err(|e| e.to_string())?;
    let mut head = [0u8; 64];
    let n = s.read(&mut head).map_err(|e| e.to_string())?;
    let status = String::from_utf8_lossy(&head[..n]);
    let code = status.split_whitespace().nth(1).unwrap_or("");
    if code == "204" {
        Ok(())
    } else {
        Err(format!(
            "Docker answered {}",
            status.lines().next().unwrap_or("nothing")
        ))
    }
}

// --- The runtime ---

/// `artemis-sensor oci-runtime <runc arguments>`: for `create`, lets a child
/// add the tracer, then becomes runc. Never returns.
pub fn runtime_main(args: &[String]) -> ! {
    use std::os::unix::process::CommandExt;
    let runc = std::env::var("ARTEMIS_RUNC")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "runc".into());
    if let Some((bundle, id)) = create_args(args) {
        if let Ok(me) = std::env::current_exe() {
            if let Ok(mut child) = Command::new(me)
                .args(["oci-inject", &bundle, &id])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) | Err(_) => break,
                        Ok(None) if Instant::now() > deadline => {
                            let _ = child.kill();
                            let _ = child.wait();
                            break;
                        }
                        Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                    }
                }
            }
        }
    }
    let err = Command::new(&runc).args(args).exec();
    eprintln!("artemis-runc: {runc}: {err}");
    std::process::exit(127)
}

/// The bundle and container ID of `runc [global flags] create … <id>`.
fn create_args(args: &[String]) -> Option<(String, String)> {
    // runc's global flags that take a value; the subcommand follows them.
    const VALUED: [&str; 5] = ["--root", "--log", "--log-format", "--criu", "--rootless"];
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if VALUED.contains(&a) {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        if a != "create" {
            return None;
        }
        let rest = &args[i + 1..];
        let mut bundle = None;
        let mut j = 0;
        while j < rest.len() {
            let r = rest[j].as_str();
            if r == "--bundle" || r == "-b" {
                bundle = rest.get(j + 1).cloned();
                j += 2;
                continue;
            }
            if let Some(v) = r.strip_prefix("--bundle=") {
                bundle = Some(v.to_string());
            }
            j += 1;
        }
        let id = rest.last()?.clone();
        let hex = id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit());
        return hex.then(|| (bundle.unwrap_or_else(|| ".".into()), id));
    }
    None
}

/// `artemis-sensor oci-inject <bundle> <id>`: adds the tracer to the bundle's
/// spec when the container is chosen. Its failure leaves the spec as it was.
pub fn inject_main(args: &[String]) -> Result<(), String> {
    let (bundle, id) = match args {
        [b, i, ..] => (Path::new(b), i.as_str()),
        _ => return Err("usage: oci-inject <bundle> <container id>".into()),
    };
    let m = read_meta(id).ok_or("not a Docker container")?;
    let choice = load_choice(Path::new(CHOICE));
    let Some(chosen) = choice.get(&target_name(&m)) else {
        return Ok(());
    };
    let dir = PathBuf::from("/opt/artemis/apm").join(&chosen.lang);
    if !dir.join(".image").exists() {
        return Err(format!("no {} tracer at {}", chosen.lang, dir.display()));
    }
    let path = bundle.join("config.json");
    let mut spec: Value = serde_json::from_slice(&std::fs::read(&path).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let service = if chosen.service.is_empty() {
        service_name(&m)
    } else {
        chosen.service.clone()
    };
    add_tracer(&mut spec, &chosen.lang, &dir, &service, &m, bridge_ip())?;
    let tmp = bundle.join(".config.json.artemis");
    std::fs::write(&tmp, serde_json::to_vec(&spec).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

/// The tracer's mount and variables in an OCI spec. A container in the
/// host's network sends to loopback, any other to the Docker bridge.
fn add_tracer(
    spec: &mut Value,
    lang: &str,
    dir: &Path,
    service: &str,
    m: &Meta,
    bridge: Option<Ipv4Addr>,
) -> Result<(), String> {
    let own_network = spec
        .pointer("/linux/namespaces")
        .and_then(Value::as_array)
        .is_some_and(|ns| {
            ns.iter().any(|n| {
                n.get("type").and_then(Value::as_str) == Some("network")
                    && n.get("path")
                        .and_then(Value::as_str)
                        .is_none_or(|p| !p.ends_with("/1/ns/net"))
            })
        });
    let host = if own_network {
        bridge.ok_or("no Docker bridge address")?.to_string()
    } else {
        "127.0.0.1".to_string()
    };
    let endpoint = format!("http://{host}:4318");
    let dir_text = dir.to_string_lossy().to_string();
    let env = spec
        .pointer_mut("/process/env")
        .and_then(Value::as_array_mut)
        .ok_or("the spec has no process environment")?;
    let mut theirs: BTreeMap<String, String> = BTreeMap::new();
    for v in env.iter() {
        if let Some((k, val)) = v.as_str().and_then(|s| s.split_once('=')) {
            theirs.insert(k.to_string(), val.to_string());
        }
    }
    let mut put: BTreeMap<String, String> = BTreeMap::new();
    for (k, v, append) in crate::apm::language_env_at(lang, &endpoint, &dir_text, service) {
        let v = v.as_str().unwrap_or_default().to_string();
        let value = match (append, theirs.get(&k)) {
            (true, Some(t)) if !t.is_empty() => {
                let sep = if k == "PYTHONPATH" { ":" } else { " " };
                format!("{t}{sep}{v}")
            }
            (false, Some(t)) if k == "OTEL_SERVICE_NAME" && !t.is_empty() => t.clone(),
            _ => v,
        };
        put.insert(k, value);
    }
    let ours = format!(
        "{},container.name={},container.id={}",
        crate::hostapm::resource_attributes(),
        m.name,
        m.id
    );
    put.insert(
        "OTEL_RESOURCE_ATTRIBUTES".into(),
        match theirs.get("OTEL_RESOURCE_ATTRIBUTES") {
            Some(t) if !t.is_empty() => format!("{t},{ours}"),
            _ => ours,
        },
    );
    // Not the cloud detectors: on a VM they ask a metadata address that is
    // not there, at every start, and that call is traced too.
    if lang == "nodejs" && !theirs.contains_key("OTEL_NODE_RESOURCE_DETECTORS") {
        put.insert(
            "OTEL_NODE_RESOURCE_DETECTORS".into(),
            "env,host,os,process,container".into(),
        );
    }
    put.insert(MARKER.into(), "1".into());
    env.retain(|v| {
        v.as_str()
            .and_then(|s| s.split_once('='))
            .is_none_or(|(k, _)| !put.contains_key(k))
    });
    env.extend(put.into_iter().map(|(k, v)| json!(format!("{k}={v}"))));
    let mounts = spec
        .as_object_mut()
        .ok_or("the spec is not an object")?
        .entry("mounts")
        .or_insert_with(|| json!([]));
    let mounts = mounts
        .as_array_mut()
        .ok_or("the spec's mounts are not a list")?;
    mounts.retain(|x| x.get("destination").and_then(Value::as_str) != Some(dir_text.as_str()));
    mounts.push(json!({
        "destination": dir_text,
        "type": "bind",
        "source": dir_text,
        "options": ["rbind", "ro", "nosuid", "nodev"],
    }));
    Ok(())
}

/// The IPv4 address of Docker's default bridge, which every bridge network's
/// containers reach through the host. Asked with SIOCGIFADDR on an AF_INET
/// socket: the agent's unit allows no netlink socket (getifaddrs).
#[cfg(not(target_os = "linux"))]
pub fn bridge_ip() -> Option<Ipv4Addr> {
    None
}

#[cfg(target_os = "linux")]
pub fn bridge_ip() -> Option<Ipv4Addr> {
    let want = std::env::var("ARTEMIS_DOCKER_BRIDGE").unwrap_or_else(|_| "docker0".into());
    let name = want.as_bytes();
    if name.is_empty() || name.len() >= libc::IFNAMSIZ {
        return None;
    }
    // SAFETY: a zeroed ifreq with a NUL-terminated name; the socket is closed
    // on every path; the address is read only after the call succeeded.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return None;
        }
        let mut req: libc::ifreq = std::mem::zeroed();
        for (dst, src) in req.ifr_name.iter_mut().zip(name) {
            *dst = *src as libc::c_char;
        }
        let ok = libc::ioctl(fd, libc::SIOCGIFADDR as _, &mut req) == 0;
        libc::close(fd);
        if !ok {
            return None;
        }
        let addr = &*(std::ptr::addr_of!(req.ifr_ifru) as *const libc::sockaddr_in);
        (i32::from(addr.sin_family) == libc::AF_INET)
            .then(|| Ipv4Addr::from(u32::from_be(addr.sin_addr.s_addr)))
    }
}

// --- Docker's daemon.json ---

/// `artemis-sensor docker-runtime install|remove` (run by install.sh): makes
/// the agent's runtime Docker's default, or runc again. Docker re-reads both
/// settings on reload, without restarting a container.
pub fn daemon_main(args: &[String]) -> Result<(), String> {
    let install = match args.first().map(String::as_str) {
        Some("install") => true,
        Some("remove") => false,
        _ => return Err("usage: artemis-sensor docker-runtime install|remove".into()),
    };
    let path = Path::new(DAEMON_JSON);
    let before = std::fs::read(path).ok();
    let mut v: Value = match &before {
        Some(b) if !b.iter().all(u8::is_ascii_whitespace) => {
            serde_json::from_slice(b).map_err(|e| format!("{DAEMON_JSON}: {e}"))?
        }
        _ => json!({}),
    };
    let obj = v
        .as_object_mut()
        .ok_or(format!("{DAEMON_JSON} is not an object"))?;
    let current = obj
        .get("default-runtime")
        .and_then(Value::as_str)
        .unwrap_or("runc")
        .to_string();
    if install {
        if current != "runc" && current != RUNTIME {
            return Err(format!(
                "Docker's default runtime is {current}: container APM left off so as not to replace it"
            ));
        }
        if !Path::new(SHIM).exists() {
            return Err(format!("{SHIM} is missing"));
        }
        let runtimes = obj.entry("runtimes").or_insert_with(|| json!({}));
        runtimes
            .as_object_mut()
            .ok_or("daemon.json runtimes is not an object")?
            .insert(RUNTIME.into(), json!({ "path": SHIM }));
        obj.insert("default-runtime".into(), json!(RUNTIME));
    } else {
        if current != RUNTIME {
            return Ok(());
        }
        // The runtime stays defined: containers made with it name it.
        obj.insert("default-runtime".into(), json!("runc"));
    }
    let text = serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?;
    if before.as_deref() == Some(text.as_slice()) {
        return Ok(());
    }
    if let Some(b) = &before {
        let _ = std::fs::write(path.with_extension("json.before-artemis"), b);
    }
    std::fs::create_dir_all("/etc/docker").map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.new");
    std::fs::write(&tmp, &text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    let ok = Command::new("systemctl")
        .args(["reload", "docker"])
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        // Back as it was: a daemon.json Docker could not read must not wait
        // for its next restart.
        match &before {
            Some(b) => std::fs::write(path, b).map_err(|e| e.to_string())?,
            None => std::fs::remove_file(path).map_err(|e| e.to_string())?,
        }
        let _ = Command::new("systemctl")
            .args(["reload", "docker"])
            .status();
        return Err("Docker did not reload its settings; daemon.json is back as it was".into());
    }
    println!(
        "Docker's default runtime: {}",
        if install { RUNTIME } else { "runc" }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m() -> Meta {
        Meta {
            id: "a".repeat(64),
            name: "utt_app-rups-be-utt_1".into(),
            project: "utt".into(),
            service: "app-rups-be-utt".into(),
            label_service: String::new(),
            running: true,
            pid: 42,
        }
    }

    #[test]
    fn a_record_names_the_compose_service() {
        let rec = br#"{"Name":"/utt_app-rups-be-utt_1","State":{"Running":true,"Pid":42},
            "Config":{"Labels":{"com.docker.compose.project":"utt","com.docker.compose.service":"app-rups-be-utt"}}}"#;
        let got = meta(rec, &"a".repeat(64)).unwrap();
        assert_eq!(got, m());
        assert_eq!(target_name(&got), "docker:utt:app-rups-be-utt");
        assert_eq!(service_name(&got), "app-rups-be-utt");
        let plain = Meta {
            project: String::new(),
            service: String::new(),
            ..m()
        };
        assert_eq!(target_name(&plain), "docker:utt_app-rups-be-utt_1");
    }

    #[test]
    fn create_arguments_are_found_after_global_flags() {
        let id = "b".repeat(64);
        let args: Vec<String> = [
            "--root",
            "/var/run/docker/runtime-runc/moby",
            "--log",
            "/run/x/log.json",
            "--log-format",
            "json",
            "--systemd-cgroup",
            "create",
            "--bundle",
            "/run/containerd/b",
            "--pid-file",
            "/run/p",
            &id,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            create_args(&args),
            Some(("/run/containerd/b".into(), id.clone()))
        );
        let start: Vec<String> = ["--root", "/r", "start", &id]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(create_args(&start), None);
        let state: Vec<String> = ["state", "create"].iter().map(|s| s.to_string()).collect();
        assert_eq!(create_args(&state), None);
    }

    #[test]
    fn the_tracer_is_added_and_their_variables_kept() {
        let mut spec = json!({
            "process": {"env": ["PATH=/usr/bin", "NODE_OPTIONS=--max-old-space-size=512", "OTEL_SERVICE_NAME=mine"]},
            "mounts": [{"destination": "/proc", "type": "proc", "source": "proc"}],
            "linux": {"namespaces": [{"type": "pid"}, {"type": "network"}]}
        });
        let dir = Path::new("/opt/artemis/apm/nodejs");
        add_tracer(
            &mut spec,
            "nodejs",
            dir,
            "app-rups-be-utt",
            &m(),
            Some(Ipv4Addr::new(172, 17, 0, 1)),
        )
        .unwrap();
        let env: Vec<&str> = spec["process"]["env"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(env.contains(&"PATH=/usr/bin"));
        assert!(env.contains(&"NODE_OPTIONS=--max-old-space-size=512 --require /opt/artemis/apm/nodejs/autoinstrumentation.js"));
        assert!(env.contains(&"OTEL_SERVICE_NAME=mine"));
        assert!(env.contains(&"OTEL_EXPORTER_OTLP_ENDPOINT=http://172.17.0.1:4318"));
        assert!(env.contains(&"ARTEMIS_APM_CONTAINER=1"));
        assert!(env.contains(&"OTEL_NODE_RESOURCE_DETECTORS=env,host,os,process,container"));
        assert_eq!(
            env.iter()
                .filter(|e| e.starts_with("NODE_OPTIONS="))
                .count(),
            1
        );
        let mounts = spec["mounts"].as_array().unwrap();
        assert_eq!(mounts.len(), 2);
        assert_eq!(mounts[1]["source"], "/opt/artemis/apm/nodejs");
        // Twice is the same as once.
        let once = spec.clone();
        add_tracer(
            &mut spec,
            "nodejs",
            dir,
            "x",
            &m(),
            Some(Ipv4Addr::new(172, 17, 0, 1)),
        )
        .unwrap();
        assert_eq!(spec["mounts"].as_array().unwrap().len(), 2);
        assert_eq!(
            spec["process"]["env"].as_array().unwrap().len(),
            once["process"]["env"].as_array().unwrap().len()
        );
    }

    #[test]
    fn a_host_network_container_sends_to_loopback() {
        let mut spec = json!({"process": {"env": []}, "linux": {"namespaces": [{"type": "pid"}]}});
        add_tracer(
            &mut spec,
            "java",
            Path::new("/opt/artemis/apm/java"),
            "s",
            &m(),
            None,
        )
        .unwrap();
        let env: Vec<&str> = spec["process"]["env"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(env.contains(&"OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318"));
        assert!(env
            .iter()
            .any(|e| e.starts_with("JAVA_TOOL_OPTIONS=-javaagent:/opt/artemis/apm/java/")));
    }

    #[test]
    fn the_choice_file_round_trips() {
        let path = std::env::temp_dir().join(format!("artemis-choice-{}.json", std::process::id()));
        let mut c = BTreeMap::new();
        c.insert(
            "docker:utt:app".to_string(),
            Chosen {
                lang: "nodejs".into(),
                service: "app".into(),
            },
        );
        save_choice(&path, &c).unwrap();
        assert_eq!(load_choice(&path), c);
        let _ = std::fs::remove_file(&path);
    }
}
