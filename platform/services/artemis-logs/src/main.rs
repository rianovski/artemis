use artemis_logs::{config::Config, server::Logs};
use std::{io::Read, path::PathBuf, time::Duration};

// musl's allocator keeps freed request and merge memory; mimalloc returns
// it (metrics went from ~4.5 to ~1.2 GiB at the hub, v0.2.11).
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> std::process::ExitCode {
    artemis_protocol::install_crypto_provider();
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("artemis-logs: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let mut path = PathBuf::from("configs/logs.toml");
    let mut has_path = false;
    let mut mode = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--config") if !has_path => {
                path = args.next().ok_or("--config requires a path")?.into();
                has_path = true;
            }
            Some(
                "--help" | "--version" | "--check-config" | "--hash-token" | "--healthcheck"
                | "--compact",
            ) if mode.is_none() => mode = arg.to_str().map(str::to_owned),
            _ => return Err("unknown, repeated or conflicting arguments; use --help".into()),
        }
    }
    match mode.as_deref() {
        Some("--help") => {
            println!(
                "artemis-logs [--config PATH] [--check-config | --healthcheck | --compact]\nartemis-logs --hash-token < TOKEN_FILE\nartemis-logs --help | --version\n--compact requires exclusive access to the stopped service's data directory."
            );
            return Ok(());
        }
        Some("--version") => {
            println!("artemis-logs {}", env!("CARGO_PKG_VERSION"));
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
        _ => (),
    }
    let config = Config::load(path)?;
    let keys = artemis_vault::keys()?;
    match mode.as_deref() {
        Some("--check-config") => {
            println!("configuration valid");
            return Ok(());
        }
        Some("--healthcheck") => {
            artemis_protocol::http_readiness_probe(config.admin_bind)?;
            return Ok(());
        }
        Some("--compact") => {
            let mut engine = artemis_logs::engine::Engine::open(
                &config.data_dir,
                &config.tenants(),
                config.limits.clone(),
            )?;
            let retention_secs = artemis_storage::settings::Settings::load(&config.data_dir)?
                .map_or(config.retention_secs, |saved| saved.retention_secs);
            engine.retain_from(
                engine
                    .retention_floor()
                    .max(artemis_logs::server::retention_floor(retention_secs)?),
            )?;
            while let Some(job) = engine.compaction() {
                let path = job.run()?;
                engine.finish_compaction(job, &path)?;
            }
            println!(
                "{}",
                serde_json::json!({"status":"compacted","sequence":engine.sequence()})
            );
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
    let logs = Logs::open(config.clone())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(48)
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve(config, logs));
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}
async fn serve(config: Config, logs: Logs) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    #[cfg(unix)]
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let data = tokio::net::TcpListener::bind(config.bind).await?;
    let grpc = tokio::net::TcpListener::bind(config.grpc_bind).await?;
    let admin = tokio::net::TcpListener::bind(config.admin_bind).await?;
    let (stop, mut data_stop) = tokio::sync::watch::channel(false);
    let mut grpc_stop = data_stop.clone();
    let mut admin_stop = data_stop.clone();
    let mut maintenance_stop = data_stop.clone();
    let data_server = std::future::IntoFuture::into_future(
        axum::serve(data, logs.data_router()).with_graceful_shutdown(async move {
            let _ = data_stop.changed().await;
        }),
    );
    let admin_server = std::future::IntoFuture::into_future(
        axum::serve(admin, logs.admin_router()).with_graceful_shutdown(async move {
            let _ = admin_stop.changed().await;
        }),
    );
    let grpc_server = tonic::transport::Server::builder()
        .timeout(Duration::from_millis(config.body_timeout_ms))
        .concurrency_limit_per_connection(config.max_inflight_requests)
        .max_concurrent_streams(config.max_inflight_requests as u32)
        .add_service(logs.grpc_service())
        .serve_with_incoming_shutdown(
            tokio_stream::wrappers::TcpListenerStream::new(grpc),
            async move {
                let _ = grpc_stop.changed().await;
            },
        );
    tokio::pin!(data_server, admin_server, grpc_server);
    let maintenance_logs = logs.clone();
    let interval_secs = config.maintenance_interval_secs;
    let mut maintenance = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(interval_secs));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            tokio::select! {
                _=maintenance_stop.changed()=>return Ok::<(),tonic::Status>(()),
                _=interval.tick()=>maintenance_logs.maintenance().await?,
            }
        }
    });
    logs.start_cluster();
    logs.start_counting();
    tracing::info!(role=?config.cluster.role,bind=%config.bind,grpc_bind=%config.grpc_bind,admin_bind=%config.admin_bind,"logs started");
    tokio::select! {
        result=&mut data_server=>return result.map_err(Into::into),
        result=&mut admin_server=>return result.map_err(Into::into),
        result=&mut grpc_server=>return result.map_err(Into::into),
        result=&mut maintenance=>{result??;return Err("log maintenance stopped unexpectedly".into());},
        _=logs.spool_failed()=>return Err("the distributor's spool disk takes no writes".into()),
        _=async {
            #[cfg(unix)] {tokio::select!{_=terminate.recv()=>{},_=interrupt.recv()=>{}}}
            #[cfg(not(unix))] {let _=tokio::signal::ctrl_c().await;}
        }=>{},
    }
    logs.begin_shutdown();
    let _ = stop.send(true);
    tokio::time::timeout(Duration::from_secs(config.shutdown_timeout_secs), async {
        let (data, admin, grpc, maintenance) =
            tokio::join!(data_server, admin_server, grpc_server, maintenance);
        data?;
        admin?;
        grpc?;
        maintenance??;
        logs.wait_for_drain().await?;
        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await
    .map_err(|_| "log shutdown deadline exceeded; in-progress delivery may be ambiguous")??;
    tracing::info!("logs stopped");
    Ok(())
}
