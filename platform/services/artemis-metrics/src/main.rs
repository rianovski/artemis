use std::{io::Read, path::PathBuf, time::Duration};

use artemis_metrics::{config::Config, server::Metrics};

#[cfg(feature = "allocation-stats")]
#[global_allocator]
static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &stats_alloc::INSTRUMENTED_SYSTEM;

// musl's allocator kept freed head and request memory: at the hub the
// process held ~3 GiB beyond a 1.2 GiB live head (M2). mimalloc returns
// freed pages to the system.
#[cfg(not(feature = "allocation-stats"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> std::process::ExitCode {
    artemis_protocol::install_crypto_provider();
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("artemis-metrics: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let mut path = PathBuf::from("configs/metrics.toml");
    let mut has_path = false;
    let mut mode = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--config") if !has_path => {
                path = args.next().ok_or("--config requires a path")?.into();
                has_path = true;
            }
            Some(
                "--check-config" | "--healthcheck" | "--hash-token" | "--help" | "--version"
                | "--compact" | "--ruler" | "--check-ruler",
            ) if mode.is_none() => mode = arg.to_str().map(str::to_owned),
            _ => return Err("unknown, repeated or conflicting arguments; use --help".into()),
        }
    }
    match mode.as_deref() {
        Some("--help") => {
            println!(
                "artemis-metrics [--config PATH] [--check-config | --healthcheck | --compact]\nartemis-metrics --hash-token < TOKEN_FILE\nartemis-metrics --help | --version\n--compact requires exclusive access to the stopped service's data directory."
            );
            return Ok(());
        }
        Some("--version") => {
            println!("artemis-metrics {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("--hash-token") => {
            let mut token = zeroize::Zeroizing::new(Vec::new());
            std::io::stdin().take(258).read_to_end(&mut token)?;
            while token
                .last()
                .is_some_and(|byte| matches!(byte, b'\n' | b'\r'))
            {
                token.pop();
            }
            let digest = artemis_auth::hash_token(&token)
                .ok_or("token requires 32..256 printable non-space ASCII bytes")?;
            println!("{}", artemis_auth::encode_verifier(&digest));
            return Ok(());
        }
        Some("--ruler") => {
            return artemis_metrics::ruler::run(&path).map_err(|e| e.to_string().into());
        }
        Some("--check-ruler") => {
            let groups = artemis_metrics::ruler::check(&path).map_err(|e| e.to_string())?;
            println!("ruler configuration valid: {groups} groups");
            return Ok(());
        }
        _ => (),
    }
    let config = Config::load(path)?;
    let keys = artemis_vault::keys()?;
    match mode.as_deref() {
        Some("--compact") => {
            let replay_start = std::time::Instant::now();
            let replay_cpu = cpu_ticks();
            let mut engine = artemis_metrics::engine::Engine::open(
                &config.data_dir,
                &config.tenants(),
                config.limits.clone(),
            )?;
            let replay_wall_ns = replay_start.elapsed().as_nanos();
            let replay_cpu_ticks = cpu_ticks().zip(replay_cpu).map(|(end, start)| end - start);
            let retention_secs = artemis_storage::settings::Settings::load(&config.data_dir)?
                .map_or(config.retention_secs, |saved| saved.retention_secs);
            let floor = artemis_metrics::query::timestamp(
                artemis_metrics::query::nanos(artemis_metrics::query::now())
                    - i128::from(retention_secs) * 1_000_000_000,
            )?;
            let checkpoint_start = std::time::Instant::now();
            let checkpoint_cpu = cpu_ticks();
            engine.retain_from(
                engine
                    .retention_floor()
                    .map_or(floor, |previous| previous.max(floor)),
            )?;
            let checkpoint_wall_ns = checkpoint_start.elapsed().as_nanos();
            let checkpoint_cpu_ticks = cpu_ticks()
                .zip(checkpoint_cpu)
                .map(|(end, start)| end - start);
            let mut series = 0;
            let mut points = 0;
            for tenant in config.tenants() {
                let counts = engine.accounting(&tenant)?;
                series += counts.series;
                points += counts.points;
            }
            println!(
                "{}",
                serde_json::json!({"status":"compacted","sequence":engine.sequence(),"series":series,"points":points,"replay_wall_ns":replay_wall_ns,"checkpoint_wall_ns":checkpoint_wall_ns,"replay_cpu_ticks":replay_cpu_ticks,"checkpoint_cpu_ticks":checkpoint_cpu_ticks,"process_peak_rss_bytes":peak_rss_bytes()})
            );
            return Ok(());
        }
        Some("--check-config") => {
            println!("configuration valid");
            return Ok(());
        }
        Some("--healthcheck") => {
            artemis_protocol::http_readiness_probe(config.admin_bind)?;
            return Ok(());
        }
        _ => (),
    }
    let level = match config.logging.level {
        artemis_config::LogLevel::Error => tracing::Level::ERROR,
        artemis_config::LogLevel::Warn => tracing::Level::WARN,
        artemis_config::LogLevel::Info => tracing::Level::INFO,
        artemis_config::LogLevel::Debug => tracing::Level::DEBUG,
        artemis_config::LogLevel::Trace => tracing::Level::TRACE,
    };
    tracing_subscriber::fmt()
        .json()
        .with_max_level(level)
        .try_init()
        .map_err(|_| "could not initialize logging")?;
    match keys {
        Some(keys) => tracing::info!(key = keys.id(), "encryption at rest is on"),
        None => tracing::info!("encryption at rest is off"),
    }
    let metrics = Metrics::open(config.clone())?;
    // Blocking threads run queries. A querier's mostly wait on ingesters, so
    // it needs one per admitted request, or 8 queries hold up the other 248
    // with the CPU idle (2026-12-01); an ingester's run reads side by side.
    let blocking = match config.cluster.role {
        artemis_metrics::cluster::Role::Querier => config.max_inflight_requests + 8,
        artemis_metrics::cluster::Role::Ingester => 16,
        // The single-pod store also serves the querier's history reads.
        artemis_metrics::cluster::Role::Single => 32,
        _ => 8,
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(blocking)
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve(config, metrics));
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}

fn cpu_ticks() -> Option<u64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let fields: Vec<_> = stat.rsplit_once(") ")?.1.split_whitespace().collect();
    Some(fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?)
}

fn peak_rss_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

async fn serve(config: Config, metrics: Metrics) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    #[cfg(unix)]
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let data = tokio::net::TcpListener::bind(config.bind).await?;
    let admin = tokio::net::TcpListener::bind(config.admin_bind).await?;
    let grpc = match config.grpc_bind {
        Some(address) => Some(tokio::net::TcpListener::bind(address).await?),
        None => None,
    };
    metrics.start_cluster();
    // How late the async workers run a 100 ms tick: selects waited seconds
    // for a free slot with the CPU idle (2026-12-06); a late tick means
    // the workers were held by blocking work.
    tokio::spawn(async {
        let mut worst = Duration::ZERO;
        let mut since = std::time::Instant::now();
        loop {
            let asked = std::time::Instant::now();
            tokio::time::sleep(Duration::from_millis(100)).await;
            let late = asked.elapsed().saturating_sub(Duration::from_millis(100));
            worst = worst.max(late);
            if since.elapsed() >= Duration::from_secs(60) {
                if worst >= Duration::from_millis(250) {
                    tracing::warn!(
                        worst_lag_secs = worst.as_secs_f64(),
                        "async workers ran late"
                    );
                }
                worst = Duration::ZERO;
                since = std::time::Instant::now();
            }
        }
    });
    let (stop, mut data_stop) = tokio::sync::watch::channel(false);
    let mut admin_stop = data_stop.clone();
    let mut maintenance_stop = data_stop.clone();
    let mut grpc_stop = data_stop.clone();
    let data_server = axum::serve(data, metrics.data_router()).with_graceful_shutdown(async move {
        let _ = data_stop.changed().await;
    });
    let admin_server =
        axum::serve(admin, metrics.admin_router()).with_graceful_shutdown(async move {
            let _ = admin_stop.changed().await;
        });
    let data_server = std::future::IntoFuture::into_future(data_server);
    let admin_server = std::future::IntoFuture::into_future(admin_server);
    let grpc_server = async {
        let shutdown = async move {
            let _ = grpc_stop.changed().await;
        };
        let Some(listener) = grpc else {
            shutdown.await;
            return Ok(());
        };
        tonic::transport::Server::builder()
            .timeout(Duration::from_millis(config.body_timeout_ms))
            .max_concurrent_streams(config.max_inflight_requests as u32)
            .add_service(metrics.grpc_service())
            .serve_with_incoming_shutdown(
                tokio_stream::wrappers::TcpListenerStream::new(listener),
                shutdown,
            )
            .await
    };
    tokio::pin!(data_server, admin_server, grpc_server);
    let maintenance_metrics = metrics.clone();
    let maintenance_interval = config.maintenance_interval_secs;
    let mut maintenance = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(maintenance_interval));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            tokio::select! {
                _ = maintenance_stop.changed() => return Ok::<(), &'static str>(()),
                _ = interval.tick() => maintenance_metrics.maintenance().await?,
            }
        }
    });
    tracing::info!(bind=%config.bind,admin_bind=%config.admin_bind,grpc_bind=?config.grpc_bind,"metrics started");
    tokio::select! {
        result=&mut data_server=>return result.map_err(Into::into),
        result=&mut admin_server=>return result.map_err(Into::into),
        result=&mut grpc_server=>return result.map_err(Into::into),
        result=&mut maintenance=>{ result??; return Err("metrics maintenance stopped unexpectedly".into()); },
        _=async {
            #[cfg(unix)]
            { tokio::select! { _=terminate.recv()=>{},_=interrupt.recv()=>{} } }
            #[cfg(not(unix))]
            { let _=tokio::signal::ctrl_c().await; }
        }=>{},
    }
    metrics.begin_shutdown();
    let _ = stop.send(true);
    tokio::time::timeout(Duration::from_secs(config.shutdown_timeout_secs), async {
        let (data, admin, grpc, maintenance) =
            tokio::join!(data_server, admin_server, grpc_server, maintenance);
        data?;
        admin?;
        grpc?;
        maintenance??;
        metrics.wait_for_drain().await?;
        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await
    .map_err(|_| "metrics shutdown deadline exceeded; in-progress delivery may be ambiguous")??;
    tracing::info!("metrics stopped");
    Ok(())
}
