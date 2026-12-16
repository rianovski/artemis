use std::sync::Arc;

use artemis_config::{AgentConfig, ConfigError};
use thiserror::Error;
use tokio::sync::watch;

#[derive(Debug, Error)]
pub enum ReloadError {
    #[error(transparent)]
    Invalid(#[from] ConfigError),
    #[error("changes to {0} require restarting the agent")]
    Restart(&'static str),
}

#[derive(Clone)]
pub struct RuntimeConfig(watch::Sender<Arc<AgentConfig>>);

impl RuntimeConfig {
    pub fn new(config: AgentConfig) -> Self {
        Self(watch::Sender::new(Arc::new(config)))
    }

    pub fn snapshot(&self) -> Arc<AgentConfig> {
        self.0.borrow().clone()
    }

    pub fn reload(&self, next: AgentConfig) -> Result<(), ReloadError> {
        next.validate()?;
        let mut result = Ok(());
        self.0.send_if_modified(|current| {
            result = check_reload(current, &next);
            if result.is_ok() {
                *current = Arc::new(next);
            }
            result.is_ok()
        });
        result
    }
}

fn check_reload(current: &AgentConfig, next: &AgentConfig) -> Result<(), ReloadError> {
    if current.server.bind != next.server.bind
        || current.server.allow_remote_metrics != next.server.allow_remote_metrics
    {
        return Err(ReloadError::Restart("server listener settings"));
    }
    if current.logging.level != next.logging.level {
        return Err(ReloadError::Restart("logging.level"));
    }
    if current.profiles != next.profiles {
        return Err(ReloadError::Restart("profile startup settings"));
    }

    // Compare the effective startup configuration after masking the live fields.
    let mut metrics = next.metrics.clone();
    if let (Some(old), Some(new)) = (&current.metrics, &mut metrics) {
        new.filter.clone_from(&old.filter);
        new.process.clone_from(&old.process);
    }
    if current.metrics != metrics {
        return Err(ReloadError::Restart("metrics startup settings"));
    }

    let mut logs = next.logs.clone();
    if let (Some(old), Some(new)) = (&current.logs, &mut logs) {
        for (old, new) in old.file.iter().zip(&mut new.file) {
            new.include.clone_from(&old.include);
            new.exclude.clone_from(&old.exclude);
            new.json_attributes.clone_from(&old.json_attributes);
        }
        for (old, new) in old.journal.iter().zip(&mut new.journal) {
            new.include.clone_from(&old.include);
            new.exclude.clone_from(&old.exclude);
        }
        if let (Some(old), Some(new)) = (&old.kubernetes, &mut new.kubernetes) {
            new.include.clone_from(&old.include);
            new.exclude.clone_from(&old.exclude);
        }
    }
    if current.logs != logs {
        return Err(ReloadError::Restart("log startup settings"));
    }

    let mut traces = next.traces.clone();
    if let (Some(old), Some(new)) = (&current.traces, &mut traces) {
        new.head_sample_ppm = old.head_sample_ppm;
        new.filter.clone_from(&old.filter);
        new.resource.clone_from(&old.resource);
    }
    if current.traces != traces {
        return Err(ReloadError::Restart("trace startup settings"));
    }
    Ok(())
}
