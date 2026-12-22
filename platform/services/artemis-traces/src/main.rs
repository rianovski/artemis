use artemis_traces::{config::Config, server::Traces};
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
            eprintln!("artemis-traces: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let mut path = PathBuf::from("configs/traces.toml");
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
                "artemis-traces [--config PATH] [--check-config | --healthcheck | --compact]\nartemis-traces --hash-token < TOKEN_FILE\nartemis-traces --help | --version\n--compact requires exclusive access to the stopped service's data directory."
            );
            return Ok(());
        }
        Some("--version") => {
            println!("artemis-traces {}", env!("CARGO_PKG_VERSION"));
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
            let mut engine = artemis_traces::engine::Engine::open(
                &config.data_dir,
                &config.tenants(),
                config.limits.clone(),
                config.indexes.clone(),
                config.sampling_ppm,
            )?;
            let retention_secs = artemis_storage::settings::Settings::load(&config.data_dir)?
                .map_or(config.retention_secs, |saved| saved.retention_secs);
            engine.retain_from(
                engine
                    .retention_floor()
                    .max(artemis_traces::server::retention_floor(retention_secs)?),
            )?;
            while let Some(job) = engine.compaction() {
                let merged = job.run()?;
                engine.finish_compaction(job, merged)?;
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
    let traces = Traces::open(config.clone())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(64)
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve(config, traces));
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}
async fn serve(config: Config, traces: Traces) -> Result<(), Box<dyn std::error::Error>> {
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
    let mut apm_stop = data_stop.clone();
    let data_server = std::future::IntoFuture::into_future(
        axum::serve(data, traces.data_router()).with_graceful_shutdown(async move {
            let _ = data_stop.changed().await;
        }),
    );
    let admin_server = std::future::IntoFuture::into_future(
        axum::serve(admin, traces.admin_router()).with_graceful_shutdown(async move {
            let _ = admin_stop.changed().await;
        }),
    );
    let grpc_server = tonic::transport::Server::builder()
        .timeout(Duration::from_millis(config.body_timeout_ms))
        .concurrency_limit_per_connection(config.max_inflight_requests)
        .max_concurrent_streams(config.max_inflight_requests as u32)
        .add_service(traces.grpc_service())
        .serve_with_incoming_shutdown(
            tokio_stream::wrappers::TcpListenerStream::new(grpc),
            async move {
                let _ = grpc_stop.changed().await;
            },
        );
    tokio::pin!(data_server, admin_server, grpc_server);
    let maintenance_traces = traces.clone();
    let interval_secs = config.maintenance_interval_secs;
    let mut maintenance = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(interval_secs));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            tokio::select! {
                _=maintenance_stop.changed()=>return Ok::<(),&'static str>(()),
                _=interval.tick()=>maintenance_traces.maintenance().await?,
            }
        }
    });
    let apm_traces = traces.clone();
    let apm_exporter = artemis_traces::server::ApmExporter::new(&config)?;
    let apm_interval = Duration::from_secs(config.apm.flush_interval_secs.max(1));
    let mut apm = tokio::spawn(async move {
        let Some(exporter) = apm_exporter else {
            let _ = apm_stop.changed().await;
            return;
        };
        let mut interval = tokio::time::interval(apm_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            tokio::select! {
                _=apm_stop.changed()=>{exporter.flush(&apm_traces).await;return;},
                _=interval.tick()=>exporter.flush(&apm_traces).await,
            }
        }
    });
    traces.start_cluster();
    tracing::info!(role=?config.cluster.role,bind=%config.bind,grpc_bind=%config.grpc_bind,admin_bind=%config.admin_bind,"traces started");
    tokio::select! {
        result=&mut data_server=>return result.map_err(Into::into),
        result=&mut admin_server=>return result.map_err(Into::into),
        result=&mut grpc_server=>return result.map_err(Into::into),
        result=&mut maintenance=>{result??;return Err("trace maintenance stopped unexpectedly".into());},
        _=&mut apm=>return Err("span metrics export stopped unexpectedly".into()),
        _=async {
            #[cfg(unix)] {tokio::select!{_=terminate.recv()=>{},_=interrupt.recv()=>{}}}
            #[cfg(not(unix))] {let _=tokio::signal::ctrl_c().await;}
        }=>{},
    }
    traces.begin_shutdown();
    let _ = stop.send(true);
    tokio::time::timeout(Duration::from_secs(config.shutdown_timeout_secs), async {
        let (data, admin, grpc, maintenance, _) =
            tokio::join!(data_server, admin_server, grpc_server, maintenance, apm);
        data?;
        admin?;
        grpc?;
        maintenance??;
        traces.wait_for_drain().await?;
        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await
    .map_err(|_| "trace shutdown deadline exceeded; in-progress delivery may be ambiguous")??;
    tracing::info!("traces stopped");
    Ok(())
}
