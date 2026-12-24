//! Windows host and IIS metrics under windows_exporter's names, labels and
//! units (the `cpu`, `memory`, `system`, `os`, `cs`, `logical_disk`, `net`,
//! `service` and `iis` collectors), so dashboards made for it read these too.

use super::pdh::Query;
use super::wide;
use crate::labels;
use crate::model::Out;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Counter,
    Gauge,
    /// An elapsed-time counter: its raw value is a FILETIME start.
    StartTime,
    /// APP_POOL_WAS state 1..7, sent one-hot as windows_exporter does.
    PoolState,
}

/// How an instance name becomes labels.
#[derive(Clone, Copy, PartialEq)]
enum Inst {
    Plain,
    Core,
    Volume,
    Nic,
    Site,
    App,
    /// `1234_PoolName` of W3SVC_W3WP: app and pid.
    Worker,
    Queue,
}

struct Spec {
    path: &'static str,
    metric: &'static str,
    kind: Kind,
    scale: f64,
    inst: Inst,
    extra: Option<(&'static str, &'static str)>,
}

const TICKS: f64 = 1e-7;

const fn s(
    path: &'static str,
    metric: &'static str,
    kind: Kind,
    scale: f64,
    inst: Inst,
    extra: Option<(&'static str, &'static str)>,
) -> Spec {
    Spec {
        path,
        metric,
        kind,
        scale,
        inst,
        extra,
    }
}

use Inst::*;
use Kind::*;

const SPECS: &[Spec] = &[
    // cpu
    s(
        r"\Processor Information(*)\% Idle Time",
        "windows_cpu_time_total",
        Counter,
        TICKS,
        Core,
        Some(("mode", "idle")),
    ),
    s(
        r"\Processor Information(*)\% User Time",
        "windows_cpu_time_total",
        Counter,
        TICKS,
        Core,
        Some(("mode", "user")),
    ),
    s(
        r"\Processor Information(*)\% Privileged Time",
        "windows_cpu_time_total",
        Counter,
        TICKS,
        Core,
        Some(("mode", "privileged")),
    ),
    s(
        r"\Processor Information(*)\% Interrupt Time",
        "windows_cpu_time_total",
        Counter,
        TICKS,
        Core,
        Some(("mode", "interrupt")),
    ),
    s(
        r"\Processor Information(*)\% DPC Time",
        "windows_cpu_time_total",
        Counter,
        TICKS,
        Core,
        Some(("mode", "dpc")),
    ),
    s(
        r"\Processor Information(*)\Interrupts/sec",
        "windows_cpu_interrupts_total",
        Counter,
        1.0,
        Core,
        None,
    ),
    s(
        r"\Processor Information(*)\DPCs Queued/sec",
        "windows_cpu_dpcs_total",
        Counter,
        1.0,
        Core,
        None,
    ),
    // memory
    s(
        r"\Memory\Available Bytes",
        "windows_memory_available_bytes",
        Gauge,
        1.0,
        Plain,
        None,
    ),
    s(
        r"\Memory\Cache Bytes",
        "windows_memory_cache_bytes",
        Gauge,
        1.0,
        Plain,
        None,
    ),
    s(
        r"\Memory\Committed Bytes",
        "windows_memory_committed_bytes",
        Gauge,
        1.0,
        Plain,
        None,
    ),
    s(
        r"\Memory\Commit Limit",
        "windows_memory_commit_limit",
        Gauge,
        1.0,
        Plain,
        None,
    ),
    s(
        r"\Memory\Pool Nonpaged Bytes",
        "windows_memory_pool_nonpaged_bytes",
        Gauge,
        1.0,
        Plain,
        None,
    ),
    s(
        r"\Memory\Pool Paged Bytes",
        "windows_memory_pool_paged_bytes",
        Gauge,
        1.0,
        Plain,
        None,
    ),
    s(
        r"\Memory\Page Faults/sec",
        "windows_memory_page_faults_total",
        Counter,
        1.0,
        Plain,
        None,
    ),
    s(
        r"\Memory\Pages/sec",
        "windows_memory_swap_page_operations_total",
        Counter,
        1.0,
        Plain,
        None,
    ),
    // system and os
    s(
        r"\System\Context Switches/sec",
        "windows_system_context_switches_total",
        Counter,
        1.0,
        Plain,
        None,
    ),
    s(
        r"\System\System Calls/sec",
        "windows_system_system_calls_total",
        Counter,
        1.0,
        Plain,
        None,
    ),
    s(
        r"\System\Exception Dispatches/sec",
        "windows_system_exception_dispatches_total",
        Counter,
        1.0,
        Plain,
        None,
    ),
    s(
        r"\System\Processor Queue Length",
        "windows_system_processor_queue_length",
        Gauge,
        1.0,
        Plain,
        None,
    ),
    s(
        r"\System\Threads",
        "windows_system_threads",
        Gauge,
        1.0,
        Plain,
        None,
    ),
    s(
        r"\System\Processes",
        "windows_os_processes",
        Gauge,
        1.0,
        Plain,
        None,
    ),
    // logical_disk
    s(
        r"\LogicalDisk(*)\Disk Read Bytes/sec",
        "windows_logical_disk_read_bytes_total",
        Counter,
        1.0,
        Volume,
        None,
    ),
    s(
        r"\LogicalDisk(*)\Disk Write Bytes/sec",
        "windows_logical_disk_write_bytes_total",
        Counter,
        1.0,
        Volume,
        None,
    ),
    s(
        r"\LogicalDisk(*)\Disk Reads/sec",
        "windows_logical_disk_reads_total",
        Counter,
        1.0,
        Volume,
        None,
    ),
    s(
        r"\LogicalDisk(*)\Disk Writes/sec",
        "windows_logical_disk_writes_total",
        Counter,
        1.0,
        Volume,
        None,
    ),
    s(
        r"\LogicalDisk(*)\% Idle Time",
        "windows_logical_disk_idle_seconds_total",
        Counter,
        TICKS,
        Volume,
        None,
    ),
    s(
        r"\LogicalDisk(*)\% Disk Read Time",
        "windows_logical_disk_read_seconds_total",
        Counter,
        TICKS,
        Volume,
        None,
    ),
    s(
        r"\LogicalDisk(*)\% Disk Write Time",
        "windows_logical_disk_write_seconds_total",
        Counter,
        TICKS,
        Volume,
        None,
    ),
    s(
        r"\LogicalDisk(*)\Current Disk Queue Length",
        "windows_logical_disk_requests_queued",
        Gauge,
        1.0,
        Volume,
        None,
    ),
    // net
    s(
        r"\Network Interface(*)\Bytes Received/sec",
        "windows_net_bytes_received_total",
        Counter,
        1.0,
        Nic,
        None,
    ),
    s(
        r"\Network Interface(*)\Bytes Sent/sec",
        "windows_net_bytes_sent_total",
        Counter,
        1.0,
        Nic,
        None,
    ),
    s(
        r"\Network Interface(*)\Packets Received/sec",
        "windows_net_packets_received_total",
        Counter,
        1.0,
        Nic,
        None,
    ),
    s(
        r"\Network Interface(*)\Packets Sent/sec",
        "windows_net_packets_sent_total",
        Counter,
        1.0,
        Nic,
        None,
    ),
    s(
        r"\Network Interface(*)\Packets Received Errors",
        "windows_net_packets_received_errors_total",
        Counter,
        1.0,
        Nic,
        None,
    ),
    s(
        r"\Network Interface(*)\Packets Outbound Errors",
        "windows_net_packets_outbound_errors_total",
        Counter,
        1.0,
        Nic,
        None,
    ),
    s(
        r"\Network Interface(*)\Packets Received Discarded",
        "windows_net_packets_received_discarded_total",
        Counter,
        1.0,
        Nic,
        None,
    ),
    s(
        r"\Network Interface(*)\Packets Outbound Discarded",
        "windows_net_packets_outbound_discarded_total",
        Counter,
        1.0,
        Nic,
        None,
    ),
    s(
        r"\Network Interface(*)\Current Bandwidth",
        "windows_net_current_bandwidth_bytes",
        Gauge,
        0.125,
        Nic,
        None,
    ),
    // iis: sites
    s(
        r"\Web Service(*)\Current Connections",
        "windows_iis_current_connections",
        Gauge,
        1.0,
        Site,
        None,
    ),
    s(
        r"\Web Service(*)\Total Bytes Received",
        "windows_iis_received_bytes_total",
        Counter,
        1.0,
        Site,
        None,
    ),
    s(
        r"\Web Service(*)\Total Bytes Sent",
        "windows_iis_sent_bytes_total",
        Counter,
        1.0,
        Site,
        None,
    ),
    s(
        r"\Web Service(*)\Total Connection Attempts (all instances)",
        "windows_iis_connection_attempts_all_instances_total",
        Counter,
        1.0,
        Site,
        None,
    ),
    s(
        r"\Web Service(*)\Total Get Requests",
        "windows_iis_requests_total",
        Counter,
        1.0,
        Site,
        Some(("method", "GET")),
    ),
    s(
        r"\Web Service(*)\Total Post Requests",
        "windows_iis_requests_total",
        Counter,
        1.0,
        Site,
        Some(("method", "POST")),
    ),
    s(
        r"\Web Service(*)\Total Put Requests",
        "windows_iis_requests_total",
        Counter,
        1.0,
        Site,
        Some(("method", "PUT")),
    ),
    s(
        r"\Web Service(*)\Total Delete Requests",
        "windows_iis_requests_total",
        Counter,
        1.0,
        Site,
        Some(("method", "DELETE")),
    ),
    s(
        r"\Web Service(*)\Total Head Requests",
        "windows_iis_requests_total",
        Counter,
        1.0,
        Site,
        Some(("method", "HEAD")),
    ),
    s(
        r"\Web Service(*)\Total Options Requests",
        "windows_iis_requests_total",
        Counter,
        1.0,
        Site,
        Some(("method", "OPTIONS")),
    ),
    s(
        r"\Web Service(*)\Total Other Request Methods",
        "windows_iis_requests_total",
        Counter,
        1.0,
        Site,
        Some(("method", "other")),
    ),
    s(
        r"\Web Service(*)\Total Not Found Errors",
        "windows_iis_not_found_errors_total",
        Counter,
        1.0,
        Site,
        None,
    ),
    s(
        r"\Web Service(*)\Total Locked Errors",
        "windows_iis_locked_errors_total",
        Counter,
        1.0,
        Site,
        None,
    ),
    s(
        r"\Web Service(*)\Total Rejected Async I/O Requests",
        "windows_iis_rejected_async_io_requests_total",
        Counter,
        1.0,
        Site,
        None,
    ),
    // iis: application pools
    s(
        r"\APP_POOL_WAS(*)\Current Application Pool State",
        "windows_iis_current_application_pool_state",
        PoolState,
        1.0,
        App,
        None,
    ),
    s(
        r"\APP_POOL_WAS(*)\Current Application Pool Uptime",
        "windows_iis_current_application_pool_start_time",
        StartTime,
        1.0,
        App,
        None,
    ),
    s(
        r"\APP_POOL_WAS(*)\Current Worker Processes",
        "windows_iis_current_worker_processes",
        Gauge,
        1.0,
        App,
        None,
    ),
    s(
        r"\APP_POOL_WAS(*)\Total Application Pool Recycles",
        "windows_iis_total_application_pool_recycles",
        Counter,
        1.0,
        App,
        None,
    ),
    s(
        r"\APP_POOL_WAS(*)\Total Worker Process Failures",
        "windows_iis_total_worker_process_failures",
        Counter,
        1.0,
        App,
        None,
    ),
    s(
        r"\APP_POOL_WAS(*)\Total Worker Process Startup Failures",
        "windows_iis_total_worker_process_startup_failures",
        Counter,
        1.0,
        App,
        None,
    ),
    s(
        r"\APP_POOL_WAS(*)\Total Worker Process Ping Failures",
        "windows_iis_total_worker_process_ping_failures",
        Counter,
        1.0,
        App,
        None,
    ),
    // iis: worker processes
    s(
        r"\W3SVC_W3WP(*)\Total HTTP Requests Served",
        "windows_iis_worker_requests_total",
        Counter,
        1.0,
        Worker,
        None,
    ),
    s(
        r"\W3SVC_W3WP(*)\Active Requests",
        "windows_iis_worker_current_requests",
        Gauge,
        1.0,
        Worker,
        None,
    ),
    s(
        r"\W3SVC_W3WP(*)\Active Threads Count",
        "windows_iis_worker_threads",
        Gauge,
        1.0,
        Worker,
        Some(("state", "busy")),
    ),
    s(
        r"\W3SVC_W3WP(*)\Current File Cache Memory Usage",
        "windows_iis_worker_file_cache_memory_bytes",
        Gauge,
        1.0,
        Worker,
        None,
    ),
    // http.sys request queues, one per application pool
    s(
        r"\HTTP Service Request Queues(*)\CurrentQueueSize",
        "windows_iis_request_queue_size",
        Gauge,
        1.0,
        Queue,
        None,
    ),
    s(
        r"\HTTP Service Request Queues(*)\RejectedRequests",
        "windows_iis_request_queue_rejected_requests_total",
        Counter,
        1.0,
        Queue,
        None,
    ),
    s(
        r"\HTTP Service Request Queues(*)\MaxQueueItemAge",
        "windows_iis_request_queue_max_item_age_seconds",
        Gauge,
        1e-3,
        Queue,
        None,
    ),
];

const POOL_STATES: [&str; 7] = [
    "Uninitialized",
    "Initialized",
    "Running",
    "Disabling",
    "Disabled",
    "Shutdown Pending",
    "Delete Pending",
];

/// windows_exporter's `nic` label: everything but letters and digits is `_`.
fn nic(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn labels_of(inst: Inst, name: &str) -> Option<crate::model::Labels> {
    let total = name.contains("_Total");
    Some(match inst {
        Plain => Vec::new(),
        Core if !total => labels!("core" => name),
        Volume if !total && !name.starts_with("HarddiskVolume") => labels!("volume" => name),
        Nic => labels!("nic" => nic(name)),
        Site if !total => labels!("site" => name),
        App | Queue if !total => labels!("app" => name),
        Worker if !total => {
            let (pid, app) = name.split_once('_')?;
            labels!("app" => app, "pid" => pid)
        }
        _ => return Option::None,
    })
}

pub struct Collector {
    query: Option<Query>,
    retried: Instant,
    services: Vec<String>,
}

/// The machine's own IPv4 addresses (see `host/net.rs`).
fn addresses() -> std::collections::BTreeSet<std::net::Ipv4Addr> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetIpAddrTable, MIB_IPADDRROW_XP, MIB_IPADDRTABLE,
    };
    let mut out = std::collections::BTreeSet::new();
    let mut size = 0u32;
    // SAFETY: with no buffer it only writes the size it needs.
    unsafe { GetIpAddrTable(std::ptr::null_mut(), &mut size, 0) };
    // u32s, so the buffer is aligned for the table.
    let mut buf = vec![0u32; (size as usize).div_ceil(4) + 1];
    let mut size = (buf.len() * 4) as u32;
    // SAFETY: the buffer is as long as `size` says.
    if unsafe { GetIpAddrTable(buf.as_mut_ptr().cast(), &mut size, 0) } != 0 {
        return out;
    }
    let table = buf.as_ptr().cast::<MIB_IPADDRTABLE>();
    // SAFETY: the call succeeded, so the table and its dwNumEntries rows are
    // in the buffer.
    let rows = unsafe {
        let first = std::ptr::addr_of!((*table).table).cast::<MIB_IPADDRROW_XP>();
        std::slice::from_raw_parts(first, (*table).dwNumEntries as usize)
    };
    for row in rows {
        // In network order, as it lies in memory.
        let ip = std::net::Ipv4Addr::from(row.dwAddr.to_ne_bytes());
        if !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() {
            out.insert(ip);
        }
    }
    out
}

impl Collector {
    pub fn new(services: Vec<String>) -> Collector {
        let paths: Vec<String> = SPECS.iter().map(|s| s.path.to_string()).collect();
        let query = match Query::new(&paths) {
            Ok(q) => Some(q),
            Err(e) => {
                crate::log::warn("performance counters are off", &[("err", &e)]);
                Option::None
            }
        };
        Collector {
            query,
            retried: Instant::now(),
            services,
        }
    }

    pub fn collect(&mut self, out: &mut Out) {
        if let Some(q) = self.query.as_mut() {
            if self.retried.elapsed().as_secs() > 300 {
                q.add_missing();
                self.retried = Instant::now();
            }
            if q.collect() {
                let mut cores = 0usize;
                for (i, spec) in SPECS.iter().enumerate() {
                    for (name, raw) in q.read(i) {
                        let Some(mut l) = labels_of(spec.inst, &name) else {
                            continue;
                        };
                        if i == 0 {
                            cores += 1;
                        }
                        if let Some((k, v)) = spec.extra {
                            l.push((k, v.to_string()));
                        }
                        let value = raw as f64 * spec.scale;
                        match spec.kind {
                            Counter => out.counter(spec.metric, l, value),
                            Gauge => out.gauge(spec.metric, l, value),
                            StartTime => {
                                // 100 ns since 1601 → seconds since 1970.
                                let secs = raw as f64 * TICKS - 11_644_473_600.0;
                                if secs > 0.0 {
                                    out.gauge(spec.metric, l, secs);
                                }
                            }
                            PoolState => {
                                for (k, state) in POOL_STATES.iter().enumerate() {
                                    let mut sl = l.clone();
                                    sl.push(("state", state.to_string()));
                                    out.gauge(
                                        spec.metric,
                                        sl,
                                        if raw == k as i64 + 1 { 1.0 } else { 0.0 },
                                    );
                                }
                            }
                        }
                    }
                }
                if cores > 0 {
                    out.gauge("windows_cs_logical_processors", Vec::new(), cores as f64);
                }
            }
        }
        memory(out);
        disks(out);
        self.service_states(out);
        let boot = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or_default()
            // SAFETY: no arguments.
            - unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() } as f64 / 1e3;
        out.gauge("windows_system_system_up_time", Vec::new(), boot.round());
        let (product, version, build) = super::os_info();
        out.gauge(
            "windows_os_info",
            labels!("product" => product, "version" => version, "build_number" => build),
            1.0,
        );
        for ip in addresses().into_iter().take(32) {
            out.gauge(
                "artemis_host_address",
                labels!("address" => ip.to_string()),
                1.0,
            );
        }
    }

    fn service_states(&self, out: &mut Out) {
        use windows_sys::Win32::System::Services::*;
        const STATES: [&str; 7] = [
            "stopped",
            "start pending",
            "stop pending",
            "running",
            "continue pending",
            "pause pending",
            "paused",
        ];
        // SAFETY: the local service manager, connect rights only.
        let scm = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) };
        if scm.is_null() {
            return;
        }
        for name in &self.services {
            let wname = wide(name);
            // SAFETY: an open manager and a NUL-terminated name.
            let svc = unsafe { OpenServiceW(scm, wname.as_ptr(), SERVICE_QUERY_STATUS) };
            if svc.is_null() {
                continue;
            }
            // SAFETY: zeroed POD out-parameter.
            let mut status: SERVICE_STATUS = unsafe { std::mem::zeroed() };
            // SAFETY: an open service handle.
            let ok = unsafe { QueryServiceStatus(svc, &mut status) } != 0;
            // SAFETY: closing what was opened above.
            unsafe { CloseServiceHandle(svc) };
            if !ok {
                continue;
            }
            for (k, state) in STATES.iter().enumerate() {
                out.gauge(
                    "windows_service_state",
                    labels!("name" => name.to_lowercase(), "state" => state),
                    if status.dwCurrentState == k as u32 + 1 {
                        1.0
                    } else {
                        0.0
                    },
                );
            }
        }
        // SAFETY: closing the manager.
        unsafe { CloseServiceHandle(scm) };
    }
}

fn memory(out: &mut Out) {
    use windows_sys::Win32::System::SystemInformation::*;
    // SAFETY: zeroed POD with its length set, as the call requires.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: m is a valid MEMORYSTATUSEX.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return;
    }
    out.gauge(
        "windows_cs_physical_memory_bytes",
        Vec::new(),
        m.ullTotalPhys as f64,
    );
    out.gauge(
        "windows_os_visible_memory_bytes",
        Vec::new(),
        m.ullTotalPhys as f64,
    );
    out.gauge(
        "windows_os_physical_memory_free_bytes",
        Vec::new(),
        m.ullAvailPhys as f64,
    );
    out.gauge(
        "windows_os_virtual_memory_bytes",
        Vec::new(),
        m.ullTotalPageFile as f64,
    );
    out.gauge(
        "windows_os_virtual_memory_free_bytes",
        Vec::new(),
        m.ullAvailPageFile as f64,
    );
}

/// Size and free space of every fixed drive.
fn disks(out: &mut Out) {
    use windows_sys::Win32::Storage::FileSystem::*;
    const DRIVE_FIXED: u32 = 3;
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    for k in 0..26u32 {
        if mask & (1 << k) == 0 {
            continue;
        }
        let volume = format!("{}:", (b'A' + k as u8) as char);
        let root = wide(&format!("{volume}\\"));
        // SAFETY: NUL-terminated root path.
        if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
            continue;
        }
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        // SAFETY: NUL-terminated path, writable outputs.
        if unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut avail, &mut total, &mut free) } == 0 {
            continue;
        }
        out.gauge(
            "windows_logical_disk_size_bytes",
            labels!("volume" => volume.clone()),
            total as f64,
        );
        out.gauge(
            "windows_logical_disk_free_bytes",
            labels!("volume" => volume),
            free as f64,
        );
    }
}
