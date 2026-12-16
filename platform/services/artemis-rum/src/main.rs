use std::{io::Read, path::PathBuf, time::Duration};

use artemis_rum::{
    config::{Config, TlsConfig},
    server::Rum,
};

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("artemis-rum: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let mut path = PathBuf::from("configs/rum.toml");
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
                | "--init-storage" | "--migrate-storage" | "--verify-storage" | "--verify-restore",
            ) if mode.is_none() => mode = arg.to_str().map(str::to_owned),
            _ => return Err("unknown, repeated or conflicting arguments; use --help".into()),
        }
    }
    match mode.as_deref() {
        Some("--help") => {
            println!(
                "artemis-rum [--config PATH] [--check-config | --healthcheck | --init-storage | --migrate-storage | --verify-storage | --verify-restore]\nartemis-rum --hash-token < TOKEN_FILE\nartemis-rum --help | --version"
            );
            return Ok(());
        }
        Some("--version") => {
            println!("artemis-rum {}", env!("CARGO_PKG_VERSION"));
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
    if mode.as_deref() == Some("--check-config") {
        config.ingest_tls.as_ref().map(load_tls).transpose()?;
        config.query_tls.as_ref().map(load_tls).transpose()?;
        println!("configuration valid");
        return Ok(());
    }
    if mode.as_deref() == Some("--healthcheck") {
        artemis_protocol::http_readiness_probe(config.admin_bind)?;
        return Ok(());
    }
    match mode.as_deref() {
        Some("--init-storage") => {
            artemis_rum::engine::Engine::initialize(
                &config.data_dir,
                config.limits(),
                &config.storage(),
            )?;
            println!("storage initialized");
            return Ok(());
        }
        Some("--migrate-storage") => {
            artemis_rum::engine::Engine::migrate(
                &config.data_dir,
                config.limits(),
                &config.storage(),
            )?;
            println!("storage migrated");
            return Ok(());
        }
        Some("--verify-storage" | "--verify-restore") => {
            let _engine = artemis_rum::engine::Engine::open(
                &config.data_dir,
                config.limits(),
                &config.storage(),
            )?;
            println!("storage verified and reconciled");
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
    let ingest_tls = config.ingest_tls.as_ref().map(load_tls).transpose()?;
    let query_tls = config.query_tls.as_ref().map(load_tls).transpose()?;
    let rum = Rum::open(config.clone())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(16)
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve(config, rum, ingest_tls, query_tls));
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}

async fn serve(
    config: Config,
    rum: Rum,
    ingest_tls: Option<artemis_protocol::tls::Listener>,
    query_tls: Option<artemis_protocol::tls::Listener>,
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    // Bind every socket before accepting traffic.
    let ingest = std::net::TcpListener::bind(config.ingest_bind)?;
    ingest.set_nonblocking(true)?;
    let query = std::net::TcpListener::bind(config.query_bind)?;
    query.set_nonblocking(true)?;
    let admin = std::net::TcpListener::bind(config.admin_bind)?;
    admin.set_nonblocking(true)?;
    let (stop, _) = tokio::sync::watch::channel(false);
    let mut servers = tokio::task::JoinSet::new();
    for (listener, router, tls) in [
        (ingest, rum.ingest_router(), ingest_tls),
        (query, rum.query_router(), query_tls),
        (admin, rum.admin_router(), None),
    ] {
        servers.spawn(serve_listener(
            listener,
            router,
            stop.subscribe(),
            tls,
            Duration::from_millis(config.body_timeout_ms),
        ));
    }
    tracing::info!("RUM listeners ready");
    let interrupted = async {
        #[cfg(unix)]
        tokio::select! {
            _ = terminate.recv() => (),
            _ = tokio::signal::ctrl_c() => (),
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    };
    let failed = tokio::select! {
        _ = interrupted => false,
        _ = servers.join_next() => true,
    };
    rum.begin_shutdown();
    stop.send_replace(true);
    let drained = tokio::time::timeout(Duration::from_secs(config.shutdown_timeout_secs), async {
        while let Some(result) = servers.join_next().await {
            result??;
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await;
    match drained {
        Ok(result) => result?,
        Err(_) => return Err("RUM shutdown deadline exceeded".into()),
    }
    if failed {
        return Err("RUM listener stopped unexpectedly".into());
    }
    tracing::info!("RUM stopped");
    Ok(())
}

fn load_tls(config: &TlsConfig) -> std::io::Result<artemis_protocol::tls::Listener> {
    let cert = artemis_config::read_config(&config.cert_file)
        .map_err(|_| std::io::Error::other("RUM TLS certificate file unreadable"))?;
    let key = zeroize::Zeroizing::new(
        artemis_config::read_config(&config.key_file)
            .map_err(|_| std::io::Error::other("RUM TLS key file unreadable"))?,
    );
    artemis_protocol::tls::load(cert.as_bytes(), key.as_bytes(), config.max_connections)
}

async fn serve_listener(
    listener: std::net::TcpListener,
    router: axum::Router,
    mut stop: tokio::sync::watch::Receiver<bool>,
    tls: Option<artemis_protocol::tls::Listener>,
    timeout: Duration,
) -> std::io::Result<()> {
    match tls {
        Some(tls) => tls.serve(listener, router, stop, timeout).await,
        None => {
            axum::serve(tokio::net::TcpListener::from_std(listener)?, router)
                .with_graceful_shutdown(async move {
                    let _ = stop.changed().await;
                })
                .await
        }
    }
}
