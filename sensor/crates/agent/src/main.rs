//! The Artemis Sensor (node part). One process per node: every cycle it reads
//! the host, the container cgroups and its own node's pods, encodes one OTLP
//! batch and sends it to the hub. See docs/PLAN.md.
// On Windows only the host path runs (`win`); the Linux collectors stay built.
#![cfg_attr(windows, allow(dead_code))]

mod amqp;
mod apm;
mod cgroup;
mod cluster;
mod control;
mod datadog;
mod dbseal;
mod dns;
#[cfg(unix)]
mod docker_apm;
mod enroll;
mod export;
mod flows;
mod frames;
mod gateway_tracing;
mod go_tls;
mod host;
mod hostapm;
mod hostapm_control;
mod hostapm_iis;
mod hostctl;
mod http1;
mod http2;
mod http_capture;
mod httpd;
mod hub_control;
mod identity;
mod iis;
mod intake;
mod kafka;
mod kube;
mod languages;
mod log;
mod logs;
mod model;
mod modules;
mod mysql;
mod otlp;
mod pgsql;
mod podtags;
mod processes;
mod profiler;
mod projects;
mod redis;
mod remote_write;
mod rpmdb;
mod runtime;
mod sap;
mod sbom;
mod scrape;
mod selfmon;
mod spans;
mod system;
mod threat;
mod volumes;
mod vulns;
mod wakeup;
#[cfg(target_os = "linux")]
mod webfiles;
#[cfg(windows)]
mod win;
mod wintext;

use model::Out;

// musl's allocator keeps freed pages of one cycle's batch mapped and grows
// with every cycle; mimalloc returns them.
#[cfg(target_os = "linux")]
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Config {
    cluster: String,
    project: String,
    env: String,
    node: String,
    host_root: PathBuf,
    endpoint: String,
    certs: PathBuf,
    interval: Duration,
    logs_endpoint: String,
    state_dir: PathBuf,
    log_namespaces: Vec<String>,
    log_exclude_namespaces: Vec<String>,
    /// Namespaces whose requests make no spans (`ARTEMIS_SPAN_EXCLUDE_NAMESPACES`).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    span_exclude_namespaces: Vec<String>,
    /// The node IP the SDK intake listens on, and its ports; no IP turns
    /// the intake off.
    host_ip: Option<String>,
    intake_grpc: u16,
    intake_http: u16,
    /// `ARTEMIS_MODULES`: the modules beside the agent and their metrics.
    modules: String,
    /// Tetragon's export file, read when the security module runs.
    runtime_events: Option<PathBuf>,
    /// Where the profiler's targets are written, when it runs.
    profile_targets: Option<PathBuf>,
    /// `ARTEMIS_PLATFORM=vm`: a host without Kubernetes (phase 5).
    vm: bool,
    /// Log file patterns on a VM.
    log_files: Vec<String>,
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

impl Config {
    fn from_env() -> Result<Config, String> {
        let cluster =
            std::env::var("ARTEMIS_CLUSTER").map_err(|_| "ARTEMIS_CLUSTER is required")?;
        // A Windows host is always a host install (phase 18.7).
        let vm = cfg!(windows)
            || matches!(
                env_or("ARTEMIS_PLATFORM", "kubernetes").as_str(),
                "vm" | "windows"
            );
        // The node agent needs it; the cluster component has no node. A host
        // (VM or Windows) is named as it enrolled: its host name in lower
        // case without the domain, the name Manage Observability lists.
        let node = std::env::var("NODE_NAME")
            .ok()
            .filter(|n| !n.is_empty() || !vm)
            .or_else(|| vm.then(enroll::host_name))
            .unwrap_or_default();
        let secs: u64 = env_or("ARTEMIS_INTERVAL_SECONDS", "5")
            .parse()
            .map_err(|_| "ARTEMIS_INTERVAL_SECONDS must be a number")?;
        Ok(Config {
            cluster,
            project: env_or("ARTEMIS_PROJECT", "lab-platform"),
            env: env_or("ARTEMIS_ENV", "lab"),
            node,
            host_root: PathBuf::from(env_or("ARTEMIS_HOST_ROOT", if vm { "/" } else { "/host" })),
            endpoint: env_or(
                "ARTEMIS_ENDPOINT",
                "https://platform.example.com/agent/otlp",
            ),
            certs: PathBuf::from(env_or(
                "ARTEMIS_CERTS",
                if cfg!(windows) {
                    enroll::default_certs()
                } else {
                    "/certs"
                },
            )),
            interval: Duration::from_secs(secs.max(5)),
            logs_endpoint: env_or(
                "ARTEMIS_LOGS_ENDPOINT",
                "https://platform.example.com/agent/logs/otlp",
            ),
            state_dir: PathBuf::from(env_or(
                "ARTEMIS_STATE_DIR",
                if cfg!(windows) {
                    r"C:\ProgramData\Artemis\state"
                } else {
                    "/var/lib/artemis-sensor"
                },
            )),
            log_namespaces: env_or("ARTEMIS_LOG_NAMESPACES", "unified-proof,artemis-demo")
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            log_exclude_namespaces: env_or("ARTEMIS_LOG_EXCLUDE_NAMESPACES", "")
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            span_exclude_namespaces: env_or("ARTEMIS_SPAN_EXCLUDE_NAMESPACES", "artemis-hub")
                .split([',', '|'])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            // On a VM the intake is on loopback, where applications send.
            host_ip: std::env::var("HOST_IP")
                .ok()
                .or_else(|| vm.then(|| "127.0.0.1".to_string()))
                .filter(|v| !v.is_empty() && env_or("ARTEMIS_INTAKE", "on") != "off"),
            intake_grpc: env_or(
                "ARTEMIS_INTAKE_GRPC_PORT",
                if vm { "4317" } else { "34317" },
            )
            .parse()
            .map_err(|_| "ARTEMIS_INTAKE_GRPC_PORT must be a port")?,
            intake_http: env_or(
                "ARTEMIS_INTAKE_HTTP_PORT",
                if vm { "4318" } else { "34318" },
            )
            .parse()
            .map_err(|_| "ARTEMIS_INTAKE_HTTP_PORT must be a port")?,
            modules: env_or("ARTEMIS_MODULES", ""),
            vm,
            log_files: log_file_list(&env_or(
                "ARTEMIS_LOG_FILES",
                if cfg!(windows) {
                    " "
                } else {
                    "/var/log/{syslog,messages,nginx/*.log}"
                },
            )),
            runtime_events: std::env::var("ARTEMIS_RUNTIME_EVENTS")
                .ok()
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            profile_targets: std::env::var("ARTEMIS_PROFILE_TARGETS")
                .ok()
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
        })
    }
}

fn nanos(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

fn run(cfg: Config, once: bool) -> Result<(), String> {
    if cfg.node.is_empty() {
        return Err("NODE_NAME is required".into());
    }
    if cfg.vm && !once {
        if let Err(code) = hostctl::startup(&cfg.state_dir) {
            hostctl::exit(code);
        }
    }
    let mut host = host::Host::new(&cfg.host_root);
    host.vm = cfg.vm;
    let layout = cgroup::Layout::detect(&cfg.host_root);
    let kube = if cfg.vm {
        None
    } else {
        Some(kube::Kube::in_cluster().map_err(|e| format!("kubernetes: {e}"))?)
    };
    if !cfg.vm && !once {
        system::follow_policy();
    }
    let journal_dropped = Arc::new(Mutex::new(0u64));
    let tls = || export::TlsFiles {
        ca: cfg.certs.join("trust-bundle.crt"),
        cert: Some(cfg.certs.join("collector.crt")),
        key: Some(cfg.certs.join("collector.key")),
    };
    let remote = remote_write::mode();
    let mut exporter = if once {
        None
    } else {
        Some(remote_write::exporter(
            remote.is_some(),
            &cfg.endpoint,
            tls(),
        )?)
    };
    let shared_pods: Arc<Mutex<Vec<kube::Pod>>> = Arc::new(Mutex::new(Vec::new()));
    let log_stats = Arc::new(Mutex::new(logs::Stats {
        lines: 0,
        dropped_lines: 0,
        deferred_ticks: 0,
        sent_batches: 0,
        failed_batches: 0,
        spool_bytes: 0,
    }));
    let mut intake_shared: Option<Arc<intake::Shared>> = None;
    // Runtime security from the agent's own eBPF program (phase 7), in place
    // of Tetragon's metrics and export file.
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut runtime: Option<Arc<Mutex<runtime::Table>>> = None;
    #[cfg(target_os = "linux")]
    if !once && env_or("ARTEMIS_RUNTIME", "tetragon") == "native" {
        match runtime::probe::start(host.proc.clone(), Arc::clone(&shared_pods), cfg.vm) {
            Ok(t) => {
                if env_or("ARTEMIS_THREAT", "on") != "off" {
                    let hours: f64 = env_or("ARTEMIS_THREAT_LEARN_HOURS", "168")
                        .parse()
                        .unwrap_or(168.0);
                    let mut d = threat::Detector::new(hours * 3600.0);
                    let forget_days: f64 = env_or("ARTEMIS_THREAT_FORGET_DAYS", "14")
                        .parse()
                        .unwrap_or(threat::FORGET_S / 86_400.0);
                    let max_workloads: usize = env_or("ARTEMIS_THREAT_MAX_WORKLOADS", "4096")
                        .parse()
                        .unwrap_or(threat::MAX_WORKLOADS);
                    d.limits(forget_days * 86_400.0, max_workloads);
                    let _ = std::fs::create_dir_all(&cfg.state_dir);
                    d.persist(
                        &cfg.state_dir.join("threat-baseline.json"),
                        nanos(SystemTime::now()) as f64 / 1e9,
                    );
                    if let Ok(mut table) = t.lock() {
                        table.threat = Some(d);
                        table.host = cfg.node.clone();
                    }
                    let folders = env_or("ARTEMIS_WEB_FOLDERS", "");
                    if folders != "off" {
                        webfiles::start(&host.proc, cfg.vm, &folders, Arc::clone(&t));
                    }
                }
                runtime = Some(t)
            }
            Err(e) => log::warn("runtime events are off", &[("err", &e)]),
        }
    }
    // The CPU profiler (phase 7b) in place of the pyroscope.ebpf module.
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut cpu_profiler: Option<Arc<Mutex<profiler::Profiler>>> = None;
    #[cfg(target_os = "linux")]
    if !once && env_or("ARTEMIS_PROFILER", "module") == "native" {
        let exclude = env_or("ARTEMIS_PROFILER_EXCLUDE", profiler::INTERPRETERS)
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let p = Arc::new(Mutex::new(profiler::Profiler::new(
            &host.proc, cfg.vm, exclude,
        )));
        let mut common = vec![
            ("cluster".to_string(), cfg.cluster.clone()),
            ("node".to_string(), cfg.node.clone()),
        ];
        if cfg.vm {
            common.push(("platform".into(), "vm".into()));
            common.push(("project".into(), cfg.project.clone()));
        }
        let endpoint = env_or(
            "ARTEMIS_PROFILES_ENDPOINT",
            "https://platform.example.com/agent/profiles",
        );
        let started = export::Exporter::new(&endpoint, "/push.v1.PusherService/Push", tls())
            .map(|e| e.content_type("application/proto"))
            .and_then(|mut push| {
                profiler::perf::start(Arc::clone(&p), move |shared| {
                    let batch = match shared.lock() {
                        Ok(mut p) => p.take(),
                        Err(_) => return,
                    };
                    let Some(body) = batch.encode(&common, nanos(SystemTime::now()) as i64) else {
                        return;
                    };
                    let ok = push.send(export::gzip(&body)).is_ok();
                    if let Ok(mut p) = shared.lock() {
                        if ok {
                            p.stats.pushed += 1;
                        } else {
                            p.stats.push_errors += 1;
                        }
                    }
                })
            });
        match started {
            Ok(()) => cpu_profiler = Some(p),
            Err(e) => log::warn("the CPU profiler is off", &[("err", &e)]),
        }
    }
    // Image SBOMs for the hub's vulnerability matcher: pods' images, or on a
    // VM its Docker containers' images (phase 18.4).
    let docker_pods: Arc<Mutex<Vec<kube::Pod>>> = Arc::default();
    let sbom = (!once && env_or("ARTEMIS_SBOM", "on") != "off").then(|| {
        let _ = std::fs::create_dir_all(&cfg.state_dir);
        let minutes: u64 = env_or("ARTEMIS_SBOM_MINUTES", "10").parse().unwrap_or(10);
        sbom::start(
            host.proc.clone(),
            Arc::clone(if cfg.vm { &docker_pods } else { &shared_pods }),
            cfg.state_dir.join("sbom-sent.json"),
            Duration::from_secs(60 * minutes.max(1)),
            cfg.vm.then(|| sbom::HostScan {
                root: host.root.clone(),
                name: cfg.node.clone(),
            }),
        )
    });
    if !once {
        let _ = std::fs::create_dir_all(&cfg.state_dir);
        let log_cfg = logs::Config {
            host_root: cfg.host_root.clone(),
            state_dir: cfg.state_dir.clone(),
            namespaces: cfg.log_namespaces.clone(),
            exclude_namespaces: cfg.log_exclude_namespaces.clone(),
            cluster: cfg.cluster.clone(),
            node: cfg.node.clone(),
            project: cfg.project.clone(),
            env: cfg.env.clone(),
            runtime_events: cfg.runtime_events.clone(),
            runtime_native: runtime.clone(),
            sbom: sbom.clone(),
            vm: cfg.vm,
            files: if cfg.vm {
                cfg.log_files.clone()
            } else {
                Vec::new()
            },
            journal: (cfg.vm && env_or("ARTEMIS_JOURNAL", "on") != "off")
                .then(|| logs::follow_journal(&cfg.state_dir, Arc::clone(&journal_dropped))),
            platform: "vm",
            docker: cfg.vm && env_or("ARTEMIS_DOCKER_LOGS", "on") != "off",
            iis: None,
            events: None,
            sap: cfg
                .vm
                .then(|| {
                    sap::places(
                        &env_or("ARTEMIS_SAP_AUDIT", "on"),
                        vec![cfg.host_root.join("usr/sap")],
                    )
                })
                .flatten(),
        };
        let log_exporter = export::Exporter::new(&cfg.logs_endpoint, "/v1/logs", tls())?;
        let (p, st) = (Arc::clone(&shared_pods), Arc::clone(&log_stats));
        std::thread::Builder::new()
            .name("logs".into())
            .spawn(move || logs::run(log_cfg, p, log_exporter, st))
            .map_err(|e| e.to_string())?;
        intake_shared = start_intake(&cfg, &shared_pods)?;
    }
    let integrations = (cfg.vm && !once).then(|| host_services(&cfg, "vm", None));
    let mut common = vec![("cluster", cfg.cluster.clone()), ("node", cfg.node.clone())];
    if cfg.vm {
        // Today's VM package labels every series with these too.
        common.push(("environment", cfg.env.clone()));
        common.push(("platform", "vm".into()));
        common.push(("project", cfg.project.clone()));
    }
    let identity = otlp::Identity {
        common,
        resource: vec![
            ("service.name", "artemis-sensor".into()),
            ("service.instance.id", cfg.node.clone()),
        ],
        typed_counters: env_or("ARTEMIS_TYPED_COUNTERS", "false") == "true",
    };
    let defaults = podtags::Defaults {
        project: cfg.project.clone(),
        env: cfg.env.clone(),
    };
    let modules = modules::parse(&cfg.modules);
    let mut profile_targets = cfg
        .profile_targets
        .as_deref()
        .map(modules::TargetsFile::new);
    let start = nanos(SystemTime::now());
    let mut pods = Vec::new();
    let mut all_pods = Vec::new();
    let mut last_payload = 0usize;
    #[cfg(target_os = "linux")]
    let mut http_metrics = http_capture::Metrics::default();
    #[cfg(target_os = "linux")]
    let spans_on = env_or("ARTEMIS_SPANS", "off") == "on";
    #[cfg(target_os = "linux")]
    let mut native_spans = (0u64, 0u64);
    #[cfg(target_os = "linux")]
    let mut span_routes = spans::Routes::default();
    #[cfg(target_os = "linux")]
    let span_excluded: Vec<String> = cfg
        .span_exclude_namespaces
        .iter()
        .chain(system::namespaces())
        .cloned()
        .collect();
    #[cfg(target_os = "linux")]
    let (mut flow_probe, mut flow_state, mut ip_map, mut last_ipmap) = (
        // Flows name pods, or on a VM the host's processes (phase 18.4,
        // opt-in there: ARTEMIS_FLOWS=on).
        if once || env_or("ARTEMIS_FLOWS", if cfg.vm { "off" } else { "on" }) == "off" {
            None
        } else {
            match flows::probe::Probe::load() {
                Ok(p) => Some(p),
                Err(e) => {
                    log::warn("network flows are off", &[("err", &e)]);
                    None
                }
            }
        },
        flows::State::default(),
        flows::IpMap::default(),
        Instant::now(),
    );
    #[cfg(target_os = "linux")]
    if let (true, Some(probe)) = (spans_on, &flow_probe) {
        if let Ok(mut http) = probe.http.lock() {
            http.spans_on = true;
        }
    }
    // Which request thread a client call's I/O thread woke (phase 16.5).
    #[cfg(target_os = "linux")]
    let wakes = if spans_on && flow_probe.is_some() && env_or("ARTEMIS_WAKEUP", "on") != "off" {
        match wakeup::probe::start() {
            Ok(w) => Some(w),
            Err(e) => {
                log::warn("wakeup links are off", &[("err", &e)]);
                None
            }
        }
    } else {
        None
    };
    log::info(
        "started",
        &[
            ("cluster", &cfg.cluster),
            ("node", &cfg.node),
            (
                "cgroup",
                match &layout {
                    Some(cgroup::Layout::V2 { .. }) => "v2",
                    Some(_) => "v1",
                    None => "none",
                },
            ),
        ],
    );
    let mut processes = (env_or("ARTEMIS_PROCESSES", "on") != "off").then(|| {
        processes::Processes::new(
            &host.root,
            &host.proc,
            env_or("ARTEMIS_PROCESS_TOP", "30").parse().unwrap_or(30),
        )
    });
    // Language runtimes per container, for APM per namespace (phase 17.0a).
    let mut languages = (!cfg.vm && env_or("ARTEMIS_LANGUAGES", "on") != "off")
        .then(|| languages::Languages::new(&host.proc));
    let kubelet = if cfg.vm {
        None
    } else {
        volumes::Kubelet::local()
    };
    loop {
        let cycle = Instant::now();
        if hostctl::paused() {
            std::thread::sleep(cfg.interval);
            continue;
        }
        let mut out = Out::default();
        let mut timings = Vec::new();

        let t = Instant::now();
        if let Some(kube) = &kube {
            match kube.pods_on_node(&cfg.node) {
                Ok(p) => {
                    // System pods are left out of everything; the full list
                    // stays only to recognise their processes and sockets.
                    let kept: Vec<_> = p
                        .iter()
                        .filter(|pod| system::sent(&pod.namespace))
                        .cloned()
                        .collect();
                    // Shared whole: the runtime table must still know a
                    // system pod's processes are not the host's. Logs and
                    // runtime events skip system namespaces themselves.
                    if let Ok(mut shared) = shared_pods.lock() {
                        shared.clone_from(&p);
                    }
                    pods = kept;
                    all_pods = p;
                }
                Err(e) => log::warn("listing pods failed; using the last list", &[("err", &e)]),
            }
        }
        podtags::collect(&pods, &defaults, &mut out);
        if let (true, Some(layout), true) = (
            sbom.is_some() || env_or("ARTEMIS_SPANS", "off") == "on",
            &layout,
            cfg.vm,
        ) {
            let found = cgroup::docker_pods(layout, &host.root, &cfg.node);
            if let Ok(mut d) = docker_pods.lock() {
                *d = found;
            }
        }
        if let Some(s) = &sbom {
            if cfg.vm {
                sbom::image_info(
                    &docker_pods.lock().map(|d| d.clone()).unwrap_or_default(),
                    &mut out,
                );
                sbom::host_image_info(s, &cfg.node, &mut out);
            } else {
                sbom::image_info(&pods, &mut out);
            }
            sbom::collect(s, &mut out);
        }
        if let Some(f) = profile_targets.as_mut() {
            f.write(modules::profile_targets(&pods, &defaults));
        }
        timings.push(("pods", t.elapsed()));

        let t = Instant::now();
        log::trace("host");
        host::collect(&host, &mut out);
        timings.push(("host", t.elapsed()));

        if let Some(p) = processes.as_mut() {
            let t = Instant::now();
            p.collect(&all_pods, &mut out);
            timings.push(("processes", t.elapsed()));
        }

        if let Some(l) = languages.as_mut() {
            let t = Instant::now();
            l.collect(&all_pods, &mut out);
            timings.push(("languages", t.elapsed()));
        }

        if let Some(layout) = &layout {
            let t = Instant::now();
            if cfg.vm {
                cgroup::collect_docker(layout, &host.root, &host.proc, &mut out);
            } else {
                cgroup::collect(layout, &host.proc, &pods, &mut out);
            }
            timings.push(("containers", t.elapsed()));
        }

        let t = Instant::now();
        log::trace("scrape");
        scrape::collect(&pods, &mut out);
        timings.push(("scrape", t.elapsed()));

        if let Some(k) = &kubelet {
            let t = Instant::now();
            let ok = k.collect(&mut out);
            out.gauge(
                "artemis_sensor_list_success",
                labels!("resource" => "kubelet volumes"),
                if ok { 1.0 } else { 0.0 },
            );
            timings.push(("volumes", t.elapsed()));
        }

        if let Some(table) = &runtime {
            if let Ok(mut t) = table.lock() {
                t.collect(&mut out);
                if let Some(d) = t.threat.as_mut() {
                    d.save_due(nanos(SystemTime::now()) as f64 / 1e9);
                }
            }
        }
        if let Some(p) = &cpu_profiler {
            if let Ok(mut p) = p.lock() {
                if !cfg.vm {
                    let mountinfo =
                        std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
                    p.set_containers(
                        profiler::containers(&pods, &defaults),
                        profiler::own_container(
                            &pods,
                            &std::env::var("POD_UID").unwrap_or_default(),
                            &mountinfo,
                        ),
                    );
                }
                let s = p.stats;
                for (name, v) in [
                    ("artemis_sensor_profiler_samples_total", s.samples),
                    ("artemis_sensor_profiler_lost_samples_total", s.lost),
                    (
                        "artemis_sensor_profiler_unwind_errors_total",
                        s.unwind_errors,
                    ),
                    ("artemis_sensor_profiler_pushes_total", s.pushed),
                    ("artemis_sensor_profiler_push_errors_total", s.push_errors),
                ] {
                    out.counter(name, Vec::new(), v as f64);
                }
                out.gauge(
                    "artemis_sensor_profiler_processes",
                    Vec::new(),
                    p.processes() as f64,
                );
            }
        }

        if !modules.is_empty() {
            let t = Instant::now();
            modules::collect(&modules, cfg.vm, &mut out);
            timings.push(("modules", t.elapsed()));
        }
        if let Some(i) = &integrations {
            i.collect(&mut out, &mut timings);
        }

        #[cfg(target_os = "linux")]
        if let Some(probe) = flow_probe.as_mut() {
            let t = Instant::now();
            if let (true, Some(kube)) = (
                last_ipmap.elapsed() > Duration::from_secs(60) || ip_map.pods.is_empty(),
                &kube,
            ) {
                log::trace("flows ip map");
                if let (Ok(p), Ok(s)) = (
                    kube.list_as::<flows::PodRef>("/api/v1/pods"),
                    kube.list_as::<flows::ServiceRef>("/api/v1/services"),
                ) {
                    ip_map = flows::IpMap::from_lists(&p, &s);
                    last_ipmap = Instant::now();
                }
            }
            podtags::service_backends(&pods, &ip_map.backends, &defaults, &mut out);
            probe.attach_tls();
            out.gauge(
                "artemis_sensor_tls_libraries",
                labels!(),
                probe.tls_libraries() as f64,
            );
            log::trace("flows read");
            let entries = probe.read();
            let closed_read = probe.closed_read_len();
            out.gauge(
                "artemis_sensor_flow_sockets",
                labels!("state" => "closed"),
                closed_read as f64,
            );
            out.gauge(
                "artemis_sensor_flow_sockets",
                labels!("state" => "live"),
                (entries.len() - closed_read) as f64,
            );
            log::trace("flows fold");
            let closed = flows::fold_on(
                &entries,
                &mut flow_state,
                &ip_map,
                &all_pods,
                &host.proc,
                cfg.interval.as_secs(),
                cfg.vm.then_some(cfg.node.as_str()),
                &mut out,
            );
            for scan in std::mem::take(&mut flow_state.scans) {
                let Some(Ok(mut table)) = runtime.as_ref().map(|t| t.lock()) else {
                    break;
                };
                table.scanned(&scan, &all_pods, &host.proc);
            }
            log::trace("flows remove");
            let snapshot = probe.http.lock().ok().map(|mut http| http.snapshot());
            // On a VM the pods are its Docker containers (agent 0.20.0).
            let vm_pods = if cfg.vm {
                docker_pods.lock().map(|d| d.clone()).unwrap_or_default()
            } else {
                Vec::new()
            };
            let span_pods: &[kube::Pod] = if cfg.vm { &vm_pods } else { &all_pods };
            if let Some(mut snapshot) = snapshot {
                let (events, ignored) = spans::without_namespaces(
                    std::mem::take(&mut snapshot.spans),
                    &ip_map,
                    span_pods,
                    &host.proc,
                    &span_excluded,
                );
                if !ignored.is_empty() {
                    if let Ok(mut http) = probe.http.lock() {
                        http.ignore(ignored);
                    }
                }
                let mut events = events;
                if let Some(Ok(mut w)) = wakes.as_ref().map(|w| w.lock()) {
                    for e in events.iter_mut().filter(|e| e.flow.role != 2 && e.tid != 0) {
                        e.caller = w.caller(e.flow.tgid, e.tid, e.at).unwrap_or(0);
                    }
                    w.prune(spans::monotonic_now());
                    out.counter(
                        "artemis_sensor_wakeup_events_total",
                        labels!("result" => "received"),
                        w.received as f64,
                    );
                    out.counter(
                        "artemis_sensor_wakeup_events_total",
                        labels!("result" => "lost"),
                        w.lost as f64,
                    );
                    out.counter(
                        "artemis_sensor_wakeup_links_total",
                        labels!("result" => "linked"),
                        w.linked as f64,
                    );
                    out.counter(
                        "artemis_sensor_wakeup_links_total",
                        labels!("result" => "ambiguous"),
                        w.ambiguous as f64,
                    );
                }
                let sent = events.len() as u64;
                let mut queued = 0;
                if let Some(shared) = &intake_shared {
                    for message in spans::encode(
                        events,
                        &ip_map,
                        span_pods,
                        &host.proc,
                        &shared.id,
                        spans::monotonic_to_wall(),
                        &mut span_routes,
                    ) {
                        // A full queue means the hub is behind: drop.
                        queued += u64::from(shared.out.try_send(message));
                    }
                }
                native_spans.0 += sent;
                native_spans.1 += queued;
                if spans_on {
                    out.counter(
                        "artemis_sensor_spans_total",
                        labels!("result" => "captured"),
                        native_spans.0 as f64,
                    );
                    out.counter(
                        "artemis_sensor_spans_total",
                        labels!("result" => "dropped"),
                        snapshot.spans_dropped as f64,
                    );
                    out.counter(
                        "artemis_sensor_spans_total",
                        labels!("result" => "sampled"),
                        snapshot.spans_sampled as f64,
                    );
                    out.counter(
                        "artemis_sensor_span_messages_total",
                        labels!(),
                        native_spans.1 as f64,
                    );
                }
                http_metrics.collect(
                    snapshot,
                    &ip_map,
                    span_pods,
                    &host.proc,
                    cfg.interval.as_secs(),
                    &mut out,
                );
            }
            out.gauge(
                "artemis_sensor_http_capture_enabled",
                labels!(),
                if probe.http_active { 1.0 } else { 0.0 },
            );
            probe.remove(&closed);
            timings.push(("flows", t.elapsed()));
        }

        if let Ok(l) = log_stats.lock() {
            out.counter(
                "artemis_sensor_log_lines_total",
                labels!("result" => "sent"),
                l.lines as f64,
            );
            let journal = journal_dropped.lock().map(|d| *d).unwrap_or(0);
            out.counter(
                "artemis_sensor_log_lines_total",
                labels!("result" => "dropped"),
                (l.dropped_lines + journal) as f64,
            );
            out.counter(
                "artemis_sensor_log_deferred_ticks_total",
                labels!(),
                l.deferred_ticks as f64,
            );
            out.counter(
                "artemis_sensor_log_batches_total",
                labels!("result" => "sent"),
                l.sent_batches as f64,
            );
            out.counter(
                "artemis_sensor_log_batches_total",
                labels!("result" => "failed"),
                l.failed_batches as f64,
            );
            out.gauge(
                "artemis_sensor_log_spool_bytes",
                labels!(),
                l.spool_bytes as f64,
            );
        }
        if let Some(r) = intake_shared
            .as_ref()
            .and_then(|s| s.received.lock().ok().map(|r| *r))
        {
            out.counter(
                "artemis_sensor_intake_batches_total",
                labels!("result" => "accepted"),
                r.0 as f64,
            );
            out.counter(
                "artemis_sensor_intake_batches_total",
                labels!("result" => "rejected"),
                r.1 as f64,
            );
        }
        out.counter(
            "artemis_sensor_intake_spans_dropped_total",
            labels!("reason" => "tracer_agent"),
            intake::TRACER_SPANS_DROPPED.load(std::sync::atomic::Ordering::Relaxed) as f64,
        );

        let stats = exporter.as_ref().map(|e| e.stats).unwrap_or_default();
        let series = out.series();
        selfmon::collect(
            &selfmon::Cycle {
                collect: &timings,
                series,
                export: stats,
                payload_bytes: last_payload,
            },
            &mut out,
        );

        if once {
            for (name, family) in &out.families {
                println!("{name} {}", family.points.len());
            }
        }
        let series_total = out.series();
        let mut batch = remote_write::Batch::new(
            &identity,
            remote.as_deref(),
            nanos(SystemTime::now()),
            start,
        );
        batch.add(out);
        let bodies = batch.finish();
        last_payload = bodies.iter().map(Vec::len).sum();
        if once {
            println!("series {series_total} compressed {last_payload}");
            return Ok(());
        }
        if let Some(e) = exporter.as_mut() {
            for body in bodies {
                if let Err(err) = e.send(body) {
                    log::warn("sending to the hub failed", &[("err", &err)]);
                }
            }
        }
        std::thread::sleep(cfg.interval.saturating_sub(cycle.elapsed()));
    }
}

/// The SDK intake (OTLP on the node IP or loopback, and Datadog's), with the
/// thread that forwards what it receives to the hub.
fn start_intake(
    cfg: &Config,
    shared_pods: &Arc<Mutex<Vec<kube::Pod>>>,
) -> Result<Option<Arc<intake::Shared>>, String> {
    let tls = || export::TlsFiles {
        ca: cfg.certs.join("trust-bundle.crt"),
        cert: Some(cfg.certs.join("collector.crt")),
        key: Some(cfg.certs.join("collector.key")),
    };
    let Some(ip) = &cfg.host_ip else {
        return Ok(None);
    };
    let (tx, rx) = intake::queue();
    let shared = Arc::new(intake::Shared {
        pods: Arc::clone(shared_pods),
        id: intake::Identity {
            cluster: cfg.cluster.clone(),
            node: cfg.node.clone(),
            project: cfg.project.clone(),
            env: cfg.env.clone(),
            vm: cfg.vm,
        },
        out: tx,
        received: Mutex::new((0, 0)),
    });
    let addr = |port: u16| {
        format!("{ip}:{port}")
            .parse()
            .map_err(|e| format!("HOST_IP: {e}"))
    };
    // Another collector may already hold the ports (an OpenTelemetry
    // Collector on a VM): the agent then runs without its intake.
    // Datadog tracers send here once APM points them at the node
    // (phase 17.0b); 0 turns it off. Not on a VM.
    let dd_port: u16 = env_or(
        "ARTEMIS_DATADOG_INTAKE_PORT",
        if cfg.vm { "0" } else { "8126" },
    )
    .parse()
    .unwrap_or(0);
    if let Err(e) = intake::start(
        addr(cfg.intake_grpc)?,
        addr(cfg.intake_http)?,
        if dd_port == 0 {
            None
        } else {
            Some(addr(dd_port)?)
        },
        Arc::clone(&shared),
    ) {
        log::warn("the SDK intake is off", &[("err", &e)]);
    } else {
        #[cfg(unix)]
        if cfg.vm && env_or("ARTEMIS_INTAKE_BRIDGE", "on") != "off" {
            intake::start_bridge(cfg.intake_grpc, cfg.intake_http, Arc::clone(&shared));
        }
        let trace_exporter = export::Exporter::new(&cfg.endpoint, "/v1/traces", tls())?;
        let spool = export::Spool::new(cfg.state_dir.join("traces-spool"), 256 << 20);
        std::thread::Builder::new()
            .name("forward".into())
            .spawn(move || intake::forward(rx, trace_exporter, spool))
            .map_err(|e| e.to_string())?;
        return Ok(Some(shared));
    }
    Ok(None)
}

/// What a host install (VM or Windows) runs beside its collectors: control
/// from Artemis Insight (phase 18.2) and, on a Linux VM only, the databases an
/// administrator added for this host group or listed in `ARTEMIS_INTEGRATIONS`
/// (phase 18.5).
fn host_services(
    cfg: &Config,
    platform: &str,
    facts: Option<Arc<Mutex<hostctl::Facts>>>,
) -> cluster::Integrations {
    let facts = facts.unwrap_or_else(|| Arc::new(Mutex::new(hostctl::Facts::detect(platform))));
    if env_or("ARTEMIS_HOST_CONTROL", "on") != "off" && cfg.certs.join("collector.key").exists() {
        hostctl::start(hostctl::Host {
            group: cfg.cluster.clone(),
            certs: cfg.certs.clone(),
            state_dir: cfg.state_dir.clone(),
            facts,
        });
    }
    let path = env_or(
        "ARTEMIS_INTEGRATIONS",
        &cfg.state_dir
            .join("integrations.json")
            .display()
            .to_string(),
    );
    let integrations = cluster::Integrations::load(&cfg.project, &path);
    // Windows/IIS hosts run no database monitoring (user's choice 2026-11-24).
    if platform == "windows" {
        return integrations;
    }
    let files = || export::TlsFiles {
        ca: cfg.certs.join("trust-bundle.crt"),
        cert: Some(cfg.certs.join("collector.crt")),
        key: Some(cfg.certs.join("collector.key")),
    };
    match export::Exporter::new(&cfg.logs_endpoint, "/v1/logs", files()) {
        Ok(e) => {
            let dbm_exporter = Arc::new(Mutex::new(e));
            let ids = (cfg.cluster.clone(), cfg.project.clone(), cfg.env.clone());
            cluster::start_dbm(
                integrations.cfg.postgres.clone(),
                integrations.cfg.mysql.clone(),
                integrations.cfg.mssql.clone(),
                ids.clone(),
                &dbm_exporter,
            );
            if env_or("ARTEMIS_MANAGED_DATABASES", "on") != "off" {
                cluster::managed::start(
                    Arc::clone(&integrations.managed),
                    cluster::managed::Source {
                        url: format!("{}/agent/control", enroll::enroll_url()),
                        cert: cfg.certs.join("collector.crt"),
                        key: cfg.certs.join("collector.key"),
                    },
                    ids,
                    dbm_exporter,
                );
            }
        }
        Err(e) => log::warn("database monitoring is off", &[("err", &e)]),
    }
    integrations
}

/// The cluster component's loop: object state and events, one batch per cycle.
fn run_cluster(cfg: Config) -> Result<(), String> {
    let kube = kube::Kube::in_cluster().map_err(|e| format!("kubernetes: {e}"))?;
    system::follow_policy();
    let tls = export::TlsFiles {
        ca: cfg.certs.join("trust-bundle.crt"),
        cert: Some(cfg.certs.join("collector.crt")),
        key: Some(cfg.certs.join("collector.key")),
    };
    let remote = remote_write::mode();
    let mut exporter = remote_write::exporter(remote.is_some(), &cfg.endpoint, tls)?;
    let identity = otlp::Identity {
        common: vec![("cluster", cfg.cluster.clone())],
        resource: vec![
            ("service.name", "artemis-sensor-cluster".into()),
            ("service.instance.id", cfg.cluster.clone()),
        ],
        typed_counters: env_or("ARTEMIS_TYPED_COUNTERS", "false") == "true",
    };
    let start = nanos(SystemTime::now());
    let mut last_payload = 0usize;
    let integrations = cluster::Integrations::load(
        &cfg.project,
        &env_or("ARTEMIS_INTEGRATIONS", "/etc/artemis/integrations.json"),
    );
    let dbm_tls = export::TlsFiles {
        ca: cfg.certs.join("trust-bundle.crt"),
        cert: Some(cfg.certs.join("collector.crt")),
        key: Some(cfg.certs.join("collector.key")),
    };
    let dbm_exporter = std::sync::Arc::new(std::sync::Mutex::new(export::Exporter::new(
        &cfg.logs_endpoint,
        "/v1/logs",
        dbm_tls,
    )?));
    let dbm_ids = (cfg.cluster.clone(), cfg.project.clone(), cfg.env.clone());
    cluster::start_dbm(
        integrations.cfg.postgres.clone(),
        integrations.cfg.mysql.clone(),
        integrations.cfg.mssql.clone(),
        dbm_ids.clone(),
        &dbm_exporter,
    );
    cluster::managed::start(
        std::sync::Arc::clone(&integrations.managed),
        cluster::managed::Source {
            // The controller's endpoint; the gateway serves both.
            url: format!(
                "{}/agent/control",
                std::env::var("ARTEMIS_ENROLL_URL").unwrap_or_else(|_| cfg
                    .endpoint
                    .trim_end_matches('/')
                    .trim_end_matches("/agent/otlp")
                    .to_string())
            ),
            cert: cfg.certs.join("collector.crt"),
            key: cfg.certs.join("collector.key"),
        },
        dbm_ids,
        dbm_exporter,
    );
    if let Some(rum) = integrations.cfg.rum.clone() {
        let files = || export::TlsFiles {
            ca: cfg.certs.join("trust-bundle.crt"),
            cert: Some(cfg.certs.join("collector.crt")),
            key: Some(cfg.certs.join("collector.key")),
        };
        cluster::rum::start(
            rum,
            cluster::rum::Ids {
                cluster: cfg.cluster.clone(),
                project: cfg.project.clone(),
                env: cfg.env.clone(),
            },
            export::Exporter::new(&cfg.logs_endpoint, "/v1/logs", files())?,
            export::Exporter::new(&cfg.endpoint, "/v1/traces", files())?,
        )?;
    }
    if let Some(mobile) = integrations.cfg.mobile.clone() {
        cluster::mobile::start(
            mobile,
            cluster::mobile::Ids {
                cluster: cfg.cluster.clone(),
                project: cfg.project.clone(),
                env: cfg.env.clone(),
            },
            export::Exporter::new(
                &cfg.logs_endpoint,
                "/v1/logs",
                export::TlsFiles {
                    ca: cfg.certs.join("trust-bundle.crt"),
                    cert: Some(cfg.certs.join("collector.crt")),
                    key: Some(cfg.certs.join("collector.key")),
                },
            )?,
        )?;
    }
    let kube_state = env_or("ARTEMIS_KUBE_STATE", "on") != "off";
    // Configuration posture (in place of Kubescape's controls): the cluster's
    // own namespaces and the agent's are left out.
    let mut posture = (env_or("ARTEMIS_POSTURE", "on") != "off").then(|| {
        let own =
            std::fs::read_to_string("/var/run/secrets/kubernetes.io/serviceaccount/namespace")
                .unwrap_or_default();
        let mut skip: Vec<String> = env_or(
            "ARTEMIS_POSTURE_SKIP_NAMESPACES",
            "kube-system,kube-public,kube-node-lease",
        )
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
        if !own.trim().is_empty() {
            skip.push(own.trim().to_string());
        }
        let minutes: u64 = env_or("ARTEMIS_POSTURE_MINUTES", "5").parse().unwrap_or(5);
        cluster::posture::Posture::new(Duration::from_secs(60 * minutes.max(1)), skip)
    });
    log::info("started", &[("cluster", &cfg.cluster), ("role", "cluster")]);
    loop {
        let cycle = Instant::now();
        let mut out = Out::default();
        let mut timings = Vec::new();
        let mut enc = remote_write::Batch::new(
            &identity,
            remote.as_deref(),
            nanos(SystemTime::now()),
            start,
        );
        // `ARTEMIS_KUBE_STATE=off` sends integrations only (a shadow check of
        // them without a second copy of every kube-state series).
        let series = if kube_state {
            cluster::collect(&kube, &mut enc, &mut out, &mut timings)
        } else {
            0
        };
        integrations.collect(&mut out, &mut timings);
        if let Some(p) = posture.as_mut() {
            let t = Instant::now();
            p.collect(&kube, &mut out);
            timings.push(("posture", t.elapsed()));
        }
        selfmon::collect(
            &selfmon::Cycle {
                collect: &timings,
                series,
                export: exporter.stats,
                payload_bytes: last_payload,
            },
            &mut out,
        );
        enc.add(out);
        let bodies = enc.finish();
        last_payload = bodies.iter().map(Vec::len).sum();
        for body in bodies {
            if let Err(err) = exporter.send(body) {
                log::warn("sending to the hub failed", &[("err", &err)]);
            }
        }
        std::thread::sleep(cfg.interval.saturating_sub(cycle.elapsed()));
    }
}

/// `ARTEMIS_LOG_FILES`: space-separated patterns, or `;`-separated when a
/// path has spaces (`C:\Program Files\…`). Commas belong to `{a,b}`.
fn log_file_list(value: &str) -> Vec<String> {
    let parts: Vec<&str> = if value.contains(';') {
        value.split(';').collect()
    } else {
        value.split_whitespace().collect()
    };
    parts
        .into_iter()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod log_file_list_tests {
    #[test]
    fn separators() {
        assert_eq!(
            super::log_file_list("/var/log/a /var/log/b"),
            ["/var/log/a", "/var/log/b"]
        );
        assert_eq!(
            super::log_file_list(r"api=D:\App Logs\api-*.json; C:\x.log"),
            [r"api=D:\App Logs\api-*.json", r"C:\x.log"]
        );
        assert!(super::log_file_list(" ").is_empty());
    }
}

/// Both of rustls's providers are compiled in (ureq and mysql bring ring), so
/// a client that asks for the process default (mysql over TLS) panics unless
/// one is named.
fn name_crypto_provider() {
    let provider = std::sync::Arc::unwrap_or_clone(export::provider());
    let _ = provider.install_default();
}

fn main() {
    name_crypto_provider();
    let arg = std::env::args().nth(1).unwrap_or_else(|| "run".into());
    match arg.as_str() {
        "--version" | "version" => println!("artemis-sensor {}", env!("CARGO_PKG_VERSION")),
        // Docker's runtime on a VM (container APM): first, as every container
        // created waits for it.
        #[cfg(unix)]
        "oci-runtime" => {
            let args: Vec<String> = std::env::args().skip(2).collect();
            docker_apm::runtime_main(&args)
        }
        #[cfg(unix)]
        "oci-inject" => {
            let args: Vec<String> = std::env::args().skip(2).collect();
            if let Err(e) = docker_apm::inject_main(&args) {
                eprintln!("artemis-sensor oci-inject: {e}");
                std::process::exit(1);
            }
        }
        #[cfg(unix)]
        "docker-runtime" => {
            let args: Vec<String> = std::env::args().skip(2).collect();
            if let Err(e) = docker_apm::daemon_main(&args) {
                eprintln!("artemis-sensor docker-runtime: {e}");
                std::process::exit(2);
            }
        }
        command @ ("enroll" | "renew") => {
            let result = if command == "enroll" {
                enroll::enroll()
            } else {
                enroll::renew()
            };
            if let Err(e) = result {
                eprintln!("{command}: {e}");
                std::process::exit(1);
            }
        }
        "control" => {
            if let Err(e) = control::control() {
                eprintln!("control: {e}");
                std::process::exit(1);
            }
        }
        // Gateway tracing, its own container beside the controller (chart
        // value gatewayTracing.enabled): a failure here never stops updates.
        "gateway-tracing" => {
            let result = kube::Kube::in_cluster().and_then(|k| {
                let namespace = enroll::env("POD_NAMESPACE")?;
                log::info("gateway tracing on", &[("namespace", &namespace)]);
                gateway_tracing::run(k, namespace);
                Ok(())
            });
            if let Err(e) = result {
                log::warn("stopped", &[("err", &e)]);
                std::process::exit(1);
            }
        }
        // APM per namespace, its own container beside the controller (chart
        // value apm.enabled): the admission webhook and what it reports.
        "apm" => {
            if let Err(e) = apm::run() {
                log::warn("stopped", &[("err", &e)]);
                std::process::exit(1);
            }
        }
        "gateway-plan" => {
            let dir = std::env::args().nth(2).unwrap_or_else(|| ".".into());
            match gateway_tracing::plan_from_dir(&dir) {
                Ok(out) => print!("{out}"),
                Err(e) => {
                    eprintln!("gateway-plan: {e}");
                    std::process::exit(1);
                }
            }
        }
        "hub-control" => {
            if let Err(e) = hub_control::hub_control() {
                eprintln!("hub-control: {e}");
                std::process::exit(1);
            }
        }
        // The hub's mobile intake: apps' OTLP logs and spans, each app with its
        // own key and workspace (`ARTEMIS_MOBILE_CONFIG`, a JSON file), written
        // to the hub's Loki and trace pipeline in the same namespace.
        "mobile" => {
            let result = (|| -> Result<(), String> {
                let path = env_or("ARTEMIS_MOBILE_CONFIG", "/etc/artemis/mobile.json");
                let raw = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
                let cfg: cluster::mobile::Config =
                    serde_json::from_slice(&raw).map_err(|e| format!("{path}: {e}"))?;
                let logs = env_or(
                    "ARTEMIS_MOBILE_LOGS_URL",
                    "http://artemis-loki:13100/otlp/v1/logs",
                );
                let traces = env_or(
                    "ARTEMIS_MOBILE_TRACES_URL",
                    "http://artemis-alloy-lb:14318/v1/traces",
                );
                // Browser RUM (`/v1/rum`) goes to the same stores as Faro
                // always did: Loki under source="rum", spans to the trace pipeline.
                cluster::mobile::start_hub(
                    cfg,
                    export::Exporter::plain(&logs),
                    export::Exporter::plain(&traces),
                    (
                        export::Exporter::plain(&logs),
                        export::Exporter::plain(&traces),
                    ),
                    // The app list hub-control writes from Artemis Insight.
                    std::env::var("ARTEMIS_MOBILE_APPS_FILE")
                        .ok()
                        .filter(|p| !p.is_empty()),
                )?;
                loop {
                    std::thread::park();
                }
            })();
            if let Err(e) = result {
                log::warn("stopped", &[("err", &e)]);
                std::process::exit(1);
            }
        }
        "contract" => {
            for m in &artemis_contract::Contract::load().metrics {
                println!("{}\t{}\t{}", m.producer, m.name, m.labels.join(","));
            }
        }
        "host" => {
            // Host metrics in the text format, for checking against
            // node_exporter on a node (no cluster access needed).
            let host = host::Host::new(&PathBuf::from(env_or("ARTEMIS_HOST_ROOT", "/host")));
            let mut out = Out::default();
            host::collect(&host, &mut out);
            for (name, family) in &out.families {
                for (labels, value) in &family.points {
                    let l: Vec<String> = labels.iter().map(|(k, v)| format!("{k}={v:?}")).collect();
                    println!("{name}{{{}}} {value}", l.join(","));
                }
            }
        }
        // `sbom <root> [exe]`: one filesystem's packages, for checking the readers.
        "sbom" => {
            let root = std::env::args().nth(2).unwrap_or_else(|| "/".into());
            let exe = std::env::args().nth(3).map(std::path::PathBuf::from);
            let t = std::time::Instant::now();
            let (os, packages, notes) =
                sbom::read_root(std::path::Path::new(&root), exe.as_deref());
            println!("{}", sbom::line("", &root, &os, &packages));
            eprintln!(
                "os={os} packages={} notes={notes:?} took={:?}",
                packages.len(),
                t.elapsed()
            );
        }
        // The node agent's SBOM scan of one container, in a child process.
        "host-apm" => {
            let args: Vec<String> = std::env::args().skip(2).collect();
            if let Err(e) = hostapm::main(&args) {
                eprintln!("artemis-sensor host-apm: {e}");
                std::process::exit(2);
            }
        }
        "sbom-scan" => {
            let root = std::env::args().nth(2).unwrap_or_default();
            let exe = std::env::args().nth(3).unwrap_or_default();
            sbom::scan_main(std::path::Path::new(&root), std::path::Path::new(&exe));
        }
        "vulns" => {
            if let Err(e) = vulns::run() {
                log::warn("stopped", &[("err", &e)]);
                std::process::exit(1);
            }
        }
        "cluster" => {
            let result = Config::from_env().and_then(run_cluster);
            if let Err(e) = result {
                log::warn("stopped", &[("err", &e)]);
                std::process::exit(1);
            }
        }
        #[cfg(windows)]
        "run" | "service" => win::main(arg == "service"),
        #[cfg(not(windows))]
        "run" | "once" => {
            let result = Config::from_env().and_then(|cfg| run(cfg, arg == "once"));
            if let Err(e) = result {
                log::warn("stopped", &[("err", &e)]);
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("usage: artemis-sensor [run | cluster | once | host | version | contract]");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_tls_client_with_the_default_provider_can_be_built() {
        super::name_crypto_provider();
        let _ = rustls::ClientConfig::builder();
    }
}
