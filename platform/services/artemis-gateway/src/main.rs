use std::{io::Read, path::PathBuf, time::Duration};

use artemis_config::{GatewayConfig, LogLevel};
use artemis_gateway::{Gateway, auth};
use thiserror::Error;

mod tls;

#[derive(Debug, Error)]
enum Error {
    #[error("{0}")]
    Arguments(&'static str),
    #[error(transparent)]
    Config(#[from] artemis_config::ConfigError),
    #[error(transparent)]
    Gateway(#[from] artemis_gateway::GatewayError),
    #[error("gateway I/O failure: {0}")]
    Io(#[from] std::io::Error),
    #[error("could not initialize logging")]
    Logging,
    #[error("gateway shutdown deadline exceeded; uncompleted requests may have ambiguous delivery")]
    Shutdown,
    #[error("gateway worker stopped unexpectedly")]
    WorkerStopped,
}

enum Mode {
    Serve,
    Check,
    Probe,
    Hash,
    Help,
    Version,
}

fn arguments() -> Result<(PathBuf, Mode), Error> {
    let mut args = std::env::args_os().skip(1);
    let mut path = None;
    let mut mode = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--config") if path.is_none() => {
                path = Some(PathBuf::from(
                    args.next()
                        .ok_or(Error::Arguments("--config requires a path"))?,
                ))
            }
            Some("--check-config") if mode.is_none() => mode = Some(Mode::Check),
            Some("--healthcheck") if mode.is_none() => mode = Some(Mode::Probe),
            Some("--hash-token") if mode.is_none() => mode = Some(Mode::Hash),
            Some("--help" | "-h") if mode.is_none() => mode = Some(Mode::Help),
            Some("--version" | "-V") if mode.is_none() => mode = Some(Mode::Version),
            _ => {
                return Err(Error::Arguments(
                    "unknown, repeated, or conflicting arguments; use --help",
                ));
            }
        }
    }
    Ok((
        path.unwrap_or_else(|| "configs/gateway.toml".into()),
        mode.unwrap_or(Mode::Serve),
    ))
}

fn main() -> std::process::ExitCode {
    artemis_protocol::install_crypto_provider();
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("artemis-gateway: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Error> {
    let (path, mode) = arguments()?;
    match mode {
        Mode::Help => {
            println!(
                "artemis-gateway [--config PATH] [--check-config | --healthcheck]\nartemis-gateway --hash-token < TOKEN_FILE\nartemis-gateway --help | --version\nCreate at least 32 random bytes for bearer credentials; the server stores SHA-256 verifiers only."
            );
            return Ok(());
        }
        Mode::Version => {
            println!("artemis-gateway {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Mode::Hash => {
            let mut token = zeroize::Zeroizing::new(Vec::new());
            std::io::stdin().take(258).read_to_end(&mut token)?;
            while token
                .last()
                .is_some_and(|byte| matches!(byte, b'\n' | b'\r'))
            {
                token.pop();
            }
            let digest = auth::hash_token(&token).ok_or(Error::Arguments(
                "token must contain 32..256 printable non-space ASCII bytes",
            ))?;
            println!("{}", auth::encode_verifier(&digest));
            return Ok(());
        }
        _ => {}
    }
    let config = GatewayConfig::load(path)?;
    match mode {
        Mode::Check => {
            config.tls.as_ref().map(tls::load).transpose()?;
            println!("configuration valid");
            Ok(())
        }
        Mode::Probe => {
            artemis_protocol::http_readiness_probe(config.admin_bind)?;
            Ok(())
        }
        Mode::Serve => {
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
                .map_err(|_| Error::Logging)?;
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?
                .block_on(serve(config))
        }
        _ => Ok(()),
    }
}

async fn serve(config: GatewayConfig) -> Result<(), Error> {
    let mut signals = Signals::new()?;
    let tls = config.tls.as_ref().map(tls::load).transpose()?;
    let data = std::net::TcpListener::bind(config.bind)?;
    data.set_nonblocking(true)?;
    let admin = tokio::net::TcpListener::bind(config.admin_bind).await?;
    let mut gateway = Gateway::start(config.clone())?;
    let (stop, data_stop) = tokio::sync::watch::channel(false);
    let mut admin_stop = data_stop.clone();
    let data_server = serve_data(
        data,
        gateway.data_router(),
        data_stop,
        tls,
        Duration::from_millis(config.limits.body_timeout_ms),
    );
    let admin_server =
        axum::serve(admin, gateway.admin_router()).with_graceful_shutdown(async move {
            let _ = admin_stop.changed().await;
        });
    let admin_server = std::future::IntoFuture::into_future(admin_server);
    tokio::pin!(data_server, admin_server);
    tracing::info!(bind=%config.bind,admin_bind=%config.admin_bind,tenants=config.tenants.len(),tls=config.tls.is_some(),"gateway started");
    tokio::select! {
        result=&mut data_server=>return result.map_err(Into::into),
        result=&mut admin_server=>return result.map_err(Into::into),
        result=signals.wait()=>result?,
        _=gateway.worker_stopped()=>return Err(Error::WorkerStopped),
    }
    gateway.begin_shutdown();
    let _ = stop.send(true);
    tracing::info!("gateway draining");
    let drained = tokio::time::timeout(Duration::from_secs(config.shutdown_timeout_secs), async {
        tokio::try_join!(
            async { data_server.await.map_err(Error::from) },
            async { admin_server.await.map_err(Error::from) },
            async { gateway.shutdown().await.map_err(Error::from) }
        )?;
        Ok::<(), Error>(())
    })
    .await;
    match drained {
        Ok(result) => result?,
        Err(_) => {
            tracing::error!("gateway deadline exceeded; aborting outstanding work");
            gateway.abort().await;
            return Err(Error::Shutdown);
        }
    }
    tracing::info!("gateway stopped");
    Ok(())
}

async fn serve_data(
    listener: std::net::TcpListener,
    router: axum::Router,
    mut stop: tokio::sync::watch::Receiver<bool>,
    tls: Option<tls::Listener>,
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

struct Signals {
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
}
impl Signals {
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            #[cfg(unix)]
            terminate: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?,
            #[cfg(unix)]
            interrupt: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?,
        })
    }
    async fn wait(&mut self) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            tokio::select! {_=self.terminate.recv()=>{},_=self.interrupt.recv()=>{}};
            Ok(())
        }
        #[cfg(not(unix))]
        tokio::signal::ctrl_c().await
    }
}
