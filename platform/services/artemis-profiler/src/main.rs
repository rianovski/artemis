#[cfg(target_os = "linux")]
mod linux;

fn main() -> std::process::ExitCode {
    let args: Vec<String> = match std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect()
    {
        Ok(args) => args,
        Err(_) => {
            eprintln!("artemis-profiler: arguments require UTF-8");
            return std::process::ExitCode::FAILURE;
        }
    };
    if args == ["--version"] {
        println!("artemis-profiler {}", env!("CARGO_PKG_VERSION"));
        return std::process::ExitCode::SUCCESS;
    }
    if args == ["--help"] {
        println!(
            "artemis-profiler --check-kernel\nartemis-profiler --pid PID [--object PATH] [--frequency HZ] [--duration SECONDS] [--kernel-stacks] [--notify-ready] [--max-rows N] [--stack-entries N] [--pprof]\nartemis-profiler --pid PID --off-cpu [--off-cpu-sample-ppm PPM] [--max-pending-threads N] [--object PATH] [--duration SECONDS] [--kernel-stacks] [--notify-ready] [--max-rows N] [--stack-entries N] [--pprof]\nartemis-profiler --pid PID --process-events [--process-cgroup] [--ring-bytes N] [--max-events N] [--object PATH] [--duration SECONDS] [--notify-ready]\nartemis-profiler --pid PID --tcp-connect [--tcp-cgroup] [--tcp-sample-ppm PPM] [--max-pending-connections N] [--ring-bytes N] [--max-events N] [--object PATH] [--duration SECONDS] [--notify-ready]\nartemis-profiler --pid PID --network-io [--network-cgroup] [--object PATH] [--duration SECONDS] [--notify-ready]\nartemis-profiler --pid PID --dns [--dns-cgroup] [--dns-port PORT] [--dns-max-age-ms MS] [--max-pending-dns N] [--ring-bytes N] [--max-events N] [--object PATH] [--duration SECONDS] [--notify-ready]\nWith --pprof, write a gzip pprof profile to stdout and its capture summary to stderr.\n--socket-activated requires --expect-start-ticks TICKS and an inherited Unix stream. It accepts pprof or a bounded event frame.\nCapture requires Linux and BPF/perf permissions. --notify-ready writes a readiness event to stderr after attach and privilege drop."
        );
        return std::process::ExitCode::SUCCESS;
    }
    #[cfg(target_os = "linux")]
    let result = linux::run(args);
    #[cfg(not(target_os = "linux"))]
    let result: Result<(), Box<dyn std::error::Error>> = if args == ["--check-kernel"] {
        println!(
            "{}",
            serde_json::json!({"supported":false,"reason":"Linux required"})
        );
        Ok(())
    } else {
        Err("Linux required for eBPF capture".into())
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("artemis-profiler: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
