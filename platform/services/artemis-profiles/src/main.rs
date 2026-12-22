use std::{future::IntoFuture, io::Read, path::PathBuf, time::Duration};

use artemis_config::LogLevel;
use artemis_profiles::{
    config::Config,
    engine::Engine,
    server::{Profiles, retention_floor},
};

// musl's allocator keeps freed request and merge memory: profiles' RSS
// grew to the 4 GiB limit in ~9 h with a 14 MB head and was OOM-killed
// (2026-12-02); the other stores moved to mimalloc for this in v0.2.14.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> std::process::ExitCode {
    artemis_protocol::install_crypto_provider();
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("artemis-profiles: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let mut path = None;
    let mut mode = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--config") if path.is_none() => {
                path = Some(PathBuf::from(
                    args.next().ok_or("--config requires a path")?,
                ))
            }
            Some(
                "--help" | "--version" | "--hash-token" | "--check-config" | "--healthcheck"
                | "--compact",
            ) if mode.is_none() => mode = Some(arg),
            _ => return Err("unknown, repeated or conflicting arguments; use --help".into()),
        }
    }
    let mode = mode.as_ref().and_then(|mode| mode.to_str());
    match mode {
        Some("--help") => {
            println!(
                "artemis-profiles [--config PATH] [--check-config | --healthcheck | --compact]\n\
                      artemis-profiles --hash-token < TOKEN_FILE\n\
                      artemis-profiles --help | --version\n\
                      --compact requires exclusive access to the stopped service's data directory."
            );
            return Ok(());
        }
        Some("--version") => {
            println!("artemis-profiles {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("--hash-token") => {
            let mut token = zeroize::Zeroizing::new(Vec::new());
            std::io::stdin().take(258).read_to_end(&mut token)?;
            while token
                .last()
                .is_some_and(|byte| matches!(byte, b'\r' | b'\n'))
            {
                token.pop();
            }
            let verifier = artemis_auth::hash_token(&token)
                .ok_or("token requires 32..256 printable non-space ASCII bytes")?;
            println!("{}", artemis_auth::encode_verifier(&verifier));
            return Ok(());
        }
        _ => {}
    }
    let config = Config::load(path.unwrap_or_else(|| "configs/profiles.toml".into()))?;
    let keys = artemis_vault::keys()?;
    match mode {
        Some("--check-config") => {
            println!("configuration valid");
            return Ok(());
        }
        Some("--healthcheck") => {
            return Ok(artemis_protocol::http_readiness_probe(config.admin_bind)?);
        }
        Some("--compact") => {
            let mut engine = Engine::open(&config.data_dir, &config.tenants(), config.limits())?;
            let retention_secs = artemis_storage::settings::Settings::load(&config.data_dir)?
                .map_or(config.retention_secs, |saved| saved.retention_secs);
            engine.retain_from(engine.floor().max(retention_floor(retention_secs)?))?;
            println!(r#"{{"status":"compacted"}}"#);
            return Ok(());
        }
        _ => {}
    }
    let level = match config.logging.level {
        LogLevel::Error => tracing::Level::ERROR,
        LogLevel::Warn => tracing::Level::WARN,
        LogLevel::Info => tracing::Level::INFO,
        LogLevel::Debug => tracing::Level::DEBUG,
        LogLevel::Trace => tracing::Level::TRACE,
    };
    tracing_subscriber::fmt()
        .json()
        .with_max_level(level)
        .try_init()
        .map_err(|_| "could not initialize profile logging")?;
    match keys {
        Some(keys) => tracing::info!(key = keys.id(), "encryption at rest is on"),
        None => tracing::info!("encryption at rest is off"),
    }
    let profiles = Profiles::open(config.clone())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(config.max_inflight_requests + 2)
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve(config, profiles));
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}

async fn serve(config: Config, profiles: Profiles) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    #[cfg(unix)]
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let data = tokio::net::TcpListener::bind(config.bind).await?;
    let admin = tokio::net::TcpListener::bind(config.admin_bind).await?;
    let (stop, mut data_stop) = tokio::sync::watch::channel(false);
    let mut admin_stop = data_stop.clone();
    let mut maintenance_stop = data_stop.clone();
    let data = axum::serve(data, profiles.data_router())
        .with_graceful_shutdown(async move {
            let _ = data_stop.changed().await;
        })
        .into_future();
    let admin = axum::serve(admin, profiles.admin_router())
        .with_graceful_shutdown(async move {
            let _ = admin_stop.changed().await;
        })
        .into_future();
    tokio::pin!(data, admin);
    let maintenance_profiles = profiles.clone();
    let mut maintenance = tokio::spawn(async move {
        let mut interval =
            tokio::time::interval(Duration::from_secs(config.maintenance_interval_secs));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            tokio::select! {
                _ = maintenance_stop.changed() => return Ok::<(), &'static str>(()),
                _ = interval.tick() => maintenance_profiles.maintenance().await?,
            }
        }
    });
    profiles.start_cluster();
    tracing::info!(role = ?config.cluster.role, bind = %config.bind, admin_bind = %config.admin_bind, "profiles started");
    tokio::select! {
        result = &mut data => { result?; return Err("profile listener stopped unexpectedly".into()); }
        result = &mut admin => { result?; return Err("profile admin listener stopped unexpectedly".into()); }
        result = &mut maintenance => { result??; return Err("profile maintenance stopped unexpectedly".into()); }
        _ = async {
            #[cfg(unix)] { tokio::select! { _ = terminate.recv() => {}, _ = interrupt.recv() => {} } }
            #[cfg(not(unix))] { let _ = tokio::signal::ctrl_c().await; }
        } => {}
    }
    profiles.begin_shutdown();
    let _ = stop.send(true);
    tokio::time::timeout(Duration::from_secs(config.shutdown_timeout_secs), async {
        tokio::try_join!(data, admin)?;
        maintenance.await??;
        profiles.wait_for_drain().await;
        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await??;
    Ok(())
}
