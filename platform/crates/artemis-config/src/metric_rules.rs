use std::collections::BTreeSet;

use serde::Deserialize;

use super::ConfigError;

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MetricRule {
    pub name: String,
    pub rename_to: Option<String>,
    pub unit: Option<String>,
    pub scale: Option<f64>,
    pub aggregate: Option<MetricReducer>,
    #[serde(default)]
    pub group_by: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MetricReducer {
    Sum,
    Min,
    Max,
    Mean,
}

pub(super) fn validate(rules: &[MetricRule]) -> Result<(), ConfigError> {
    let sources: BTreeSet<_> = rules.iter().map(|rule| rule.name.as_str()).collect();
    if rules.len() > 32 || sources.len() != rules.len() {
        return Err(ConfigError::Metrics);
    }
    let mut targets = BTreeSet::new();
    for rule in rules {
        if rule.name.is_empty()
            || rule.name.len() > 256
            || rule.rename_to.as_deref().is_some_and(|name| {
                name.is_empty()
                    || name.len() > 256
                    || sources.contains(name)
                    || !targets.insert(name)
            })
            || rule.unit.as_ref().is_some_and(|unit| unit.len() > 64)
            || rule
                .scale
                .is_some_and(|scale| !scale.is_finite() || scale <= 0.0)
            || (rule.aggregate.is_some() && rule.rename_to.is_none())
            || (rule.aggregate.is_none() && !rule.group_by.is_empty())
            || (rule.rename_to.is_none() && rule.unit.is_none() && rule.scale.is_none())
            || rule.group_by.len() > 32
        {
            return Err(ConfigError::Metrics);
        }
        let mut labels = BTreeSet::new();
        if rule
            .group_by
            .iter()
            .any(|label| label.is_empty() || label.len() > 256 || !labels.insert(label))
        {
            return Err(ConfigError::Metrics);
        }
    }
    Ok(())
}
