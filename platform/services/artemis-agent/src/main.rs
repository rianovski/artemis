mod probe;

use std::{path::PathBuf, time::Duration};

use artemis_agent::{
    HealthState, LogPipeline, ProfilePipeline, otlp_grpc::Listeners, router,
    runtime_config::RuntimeConfig, telemetry::Pipeline, trace_pipeline::TracePipeline,
};
use artemis_config::{AgentConfig, LogLevel};
use thiserror::Error;
use tokio::net::TcpListener;

#[derive(Debug, Error)]
enum AgentError {
    #[error("{0}")]
    Arguments(&'static str),
    #[error(transparent)]
    Config(#[from] artemis_config::ConfigError),
    #[error("I/O failure: {0}")]
    Io(#[from] std::io::Error),
    #[error("could not initialize logging: {0}")]
    Logging(String),
    #[error("graceful shutdown exceeded configured deadline")]
    ShutdownTimeout,
    #[error(transparent)]
    PipelineInit(#[from] artemis_agent::telemetry::pipeline::InitError),
    #[error("metrics worker stopped unexpectedly")]
    WorkerStopped,
    #[error("log worker stopped unexpectedly")]
    LogWorkerStopped,
    #[error("trace worker stopped unexpectedly")]
    TraceWorkerStopped,
    #[error("profile worker stopped unexpectedly")]
    ProfileWorkerStopped,
    #[error("trace gRPC listener failed")]
    Grpc(#[from] tonic::transport::Error),
    #[error("telemetry task failed during shutdown")]
    TaskFailed(#[from] tokio::task::JoinError),
}

enum Mode {
    Serve,
    Check,
    Probe,
    Help,
    Version,
}

fn arguments() -> Result<(PathBuf, Mode), AgentError> {
    let mut args = std::env::args_os().skip(1);
    let mut path = None;
    let mut mode = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--config") if path.is_none() => {
                path = Some(PathBuf::from(
                    args.next()
                        .ok_or(AgentError::Arguments("--config requires a path"))?,
                ));
            }
            Some("--check-config") if mode.is_none() => mode = Some(Mode::Check),
            Some("--healthcheck") if mode.is_none() => mode = Some(Mode::Probe),
            Some("--help" | "-h") if mode.is_none() => mode = Some(Mode::Help),
            Some("--version" | "-V") if mode.is_none() => mode = Some(Mode::Version),
            _ => {
                return Err(AgentError::Arguments(
                    "unknown, repeated, or conflicting arguments; use --help",
                ));
            }
        }
    }
    Ok((
        path.unwrap_or_else(|| "configs/agent.toml".into()),
        mode.unwrap_or(Mode::Serve),
    ))
}

fn main() -> std::process::ExitCode {
    artemis_protocol::install_crypto_provider();
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("artemis-agent: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), AgentError> {
    let (path, mode) = arguments()?;
    match mode {
        Mode::Help => {
            println!(
                "artemis-agent [--config PATH] [--check-config | --healthcheck]\n\
                artemis-agent --help | --version\n\
                Opt-in metrics scraping, logs, OTLP traces and eBPF profiles.\n\
                On Unix, SIGHUP reloads supported processing rules from --config."
            );
            return Ok(());
        }
        Mode::Version => {
            println!("artemis-agent {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        _ => {}
    }
    let config = AgentConfig::load(&path)?;
    match mode {
        Mode::Check => {
            println!("configuration valid");
            Ok(())
        }
        Mode::Probe => probe::check(config.server.bind).map_err(Into::into),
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
                .map_err(|error| AgentError::Logging(error.to_string()))?;
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?
                .block_on(serve(config, path))
        }
        Mode::Help | Mode::Version => Ok(()),
    }
}

async fn serve(config: AgentConfig, path: PathBuf) -> Result<(), AgentError> {
    let listener = TcpListener::bind(config.server.bind).await?;
    let mut signals = ShutdownSignals::new()?;
    let metrics_grpc = config
        .metrics
        .as_ref()
        .and_then(|metrics| metrics.grpc_bind);
    let traces_grpc = config.traces.as_ref().and_then(|traces| traces.grpc_bind);
    let grpc_listeners = Listeners::bind(metrics_grpc, traces_grpc).await?;
    let runtime = RuntimeConfig::new(config);
    let reload = reload_on_hangup(&runtime, path);
    tokio::pin!(reload);
    let mut pipeline = Pipeline::start_with_runtime(&runtime)?;
    let mut logs = LogPipeline::start_with_runtime(&runtime)?;
    let mut traces = TracePipeline::start_with_runtime(&runtime)?;
    let mut profiles = runtime
        .snapshot()
        .profiles
        .clone()
        .map(ProfilePipeline::start)
        .transpose()?;
    let mut state = match &pipeline {
        Some(pipeline) => HealthState::with_pipeline(pipeline.ingest.clone()),
        None => HealthState::default(),
    };
    if let Some(logs) = &logs {
        state = state.with_logs(logs.status.clone());
    }
    if let Some(traces) = &traces {
        state = state.with_traces(traces.ingest.clone());
    }
    if let Some(profiles) = &profiles {
        state = state.with_profiles(profiles.status.clone());
    }
    let (stop, mut http_stop) = tokio::sync::watch::channel(false);
    let grpc = grpc_listeners.serve(
        pipeline
            .as_ref()
            .filter(|_| metrics_grpc.is_some())
            .map(|pipeline| pipeline.ingest.clone()),
        traces
            .as_ref()
            .filter(|_| traces_grpc.is_some())
            .map(|traces| traces.ingest.clone()),
        stop.subscribe(),
    );
    tokio::pin!(grpc);
    state.set_ready(true);
    tracing::info!(bind = %listener.local_addr()?, milestone = "phase-1", telemetry_enabled = state.telemetry_enabled(), "agent started");
    let server = axum::serve(listener, router(state.clone())).with_graceful_shutdown(async move {
        let _ = http_stop.changed().await;
    });
    let server = std::future::IntoFuture::into_future(server);
    tokio::pin!(server);
    tokio::select! {
        result = &mut server => return result.map_err(Into::into),
        result = &mut grpc => return result.map_err(Into::into),
        result = &mut reload => return result.map_err(Into::into),
        result = signals.wait() => result?,
        _ = async {
            match &pipeline {
                Some(pipeline) => pipeline.worker_stopped().await,
                None => std::future::pending::<()>().await,
            }
        } => return Err(AgentError::WorkerStopped),
        _ = async {
            match &mut logs {
                Some(logs) => logs.wait().await,
                None => std::future::pending().await,
            }
        } => return Err(AgentError::LogWorkerStopped),
        _ = async {
            match &mut traces {
                Some(traces) => traces.wait().await,
                None => std::future::pending().await,
            }
        } => return Err(AgentError::TraceWorkerStopped),
        _ = async {
            match &mut profiles {
                Some(profiles) => profiles.wait().await,
                None => std::future::pending().await,
            }
        } => return Err(AgentError::ProfileWorkerStopped),
    }
    state.set_ready(false);
    if let Some(pipeline) = &pipeline {
        pipeline.begin_shutdown();
    }
    if let Some(logs) = &logs {
        logs.begin_shutdown();
    }
    if let Some(traces) = &traces {
        traces.begin_shutdown();
    }
    if let Some(profiles) = &profiles {
        profiles.begin_shutdown();
    }
    tracing::info!("draining HTTP server and telemetry pipelines");
    stop.send_replace(true);
    let drain = tokio::time::timeout(
        Duration::from_secs(runtime.snapshot().server.shutdown_timeout_secs),
        async {
            let (http, grpc) = tokio::join!(server, grpc);
            http?;
            grpc?;
            if let Some(pipeline) = &mut pipeline {
                pipeline.shutdown().await?;
            }
            if let Some(logs) = &mut logs {
                logs.wait().await?;
            }
            if let Some(traces) = &mut traces {
                traces.wait().await?;
            }
            if let Some(profiles) = &mut profiles {
                profiles.wait().await?;
            }
            Ok::<(), AgentError>(())
        },
    )
    .await;
    match drain {
        Ok(result) => result?,
        Err(_) => {
            if let Some(pipeline) = &mut pipeline {
                tracing::error!(
                    unexported_samples = pipeline
                        .ingest
                        .stats()
                        .buffered_samples
                        .load(std::sync::atomic::Ordering::Relaxed),
                    metrics_spool_configured = pipeline.ingest.config().spool_dir.is_some(),
                    "shutdown deadline exceeded with pending telemetry"
                );
                pipeline.abort().await;
            }
            if let Some(logs) = &mut logs {
                logs.abort();
            }
            if let Some(traces) = &traces {
                traces.abort();
            }
            if let Some(profiles) = &profiles {
                profiles.abort();
            }
            return Err(AgentError::ShutdownTimeout);
        }
    }
    tracing::info!("agent stopped");
    Ok(())
}

#[cfg(unix)]
fn reload_on_hangup(
    runtime: &RuntimeConfig,
    path: PathBuf,
) -> impl Future<Output = std::io::Result<()>> + use<'_> {
    use tokio::signal::unix::{SignalKind, signal};

    let signals = signal(SignalKind::hangup());
    async move {
        let mut signals = signals?;
        while signals.recv().await.is_some() {
            let path = path.clone();
            match tokio::task::spawn_blocking(move || load_reload_config(&path)).await {
                Ok(Ok(next)) => match runtime.reload(next) {
                    Ok(()) => tracing::info!("agent configuration reloaded"),
                    Err(error) => tracing::warn!(%error, "agent configuration reload rejected"),
                },
                Ok(Err(error)) => tracing::warn!(%error, "agent configuration reload rejected"),
                Err(error) => tracing::warn!(%error, "agent configuration reload failed"),
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
fn load_reload_config(path: &std::path::Path) -> Result<AgentConfig, artemis_config::ConfigError> {
    use rustix::fs::{Mode, OFlags};
    use std::{fs::File, io};

    let file = File::from(
        rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io::Error::from)?,
    );
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "reload requires a regular file",
        )
        .into());
    }
    AgentConfig::read(file)
}

#[cfg(not(unix))]
async fn reload_on_hangup(_: &RuntimeConfig, _: PathBuf) -> std::io::Result<()> {
    std::future::pending().await
}

struct ShutdownSignals {
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
}

impl ShutdownSignals {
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
            tokio::select! {
                _ = self.terminate.recv() => {},
                _ = self.interrupt.recv() => {},
            }
            Ok(())
        }
        #[cfg(not(unix))]
        tokio::signal::ctrl_c().await
    }
}
