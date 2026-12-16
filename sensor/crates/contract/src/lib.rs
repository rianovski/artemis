//! The metric contract: every series Artemis Insight' Observability reads that
//! the agent produces, with the labels it must carry. The data lives in
//! `contract/metrics.json` at the repository root and is compiled in, so the
//! agent's tests and the compare tool read the same list.

use serde::Deserialize;

pub const METRICS_JSON: &str = include_str!("../../../contract/metrics.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Counter,
    Gauge,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Metric {
    pub name: String,
    /// Which part of the agent sends it: `node`, `node:flows`, `cluster`,
    /// `integrations` or `module:<name>`.
    pub producer: String,
    pub kind: Kind,
    /// Labels every series of the metric must have.
    pub labels: Vec<String>,
    /// Labels the compare tool groups both sides by.
    pub key: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Contract {
    pub metrics: Vec<Metric>,
}

impl Contract {
    pub fn load() -> Contract {
        Self::parse(METRICS_JSON).expect("contract/metrics.json is valid")
    }

    pub fn parse(json: &str) -> Result<Contract, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// The metrics one producer is responsible for; `node` also matches
    /// `node:flows`.
    pub fn produced_by<'a>(&'a self, producer: &'a str) -> impl Iterator<Item = &'a Metric> + 'a {
        self.metrics.iter().filter(move |m| {
            m.producer == producer || m.producer.starts_with(&format!("{producer}:"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_contract_loads_and_is_consistent() {
        let c = Contract::load();
        assert!(c.metrics.len() > 100, "{} metrics", c.metrics.len());
        for m in &c.metrics {
            assert!(
                !m.producer.is_empty() && m.producer != "unknown",
                "{} has no producer",
                m.name
            );
            assert!(
                m.labels.iter().any(|l| l == "cluster"),
                "{} lacks cluster",
                m.name
            );
            for k in &m.key {
                assert!(
                    m.labels.contains(k),
                    "{}: key {k} is not a required label",
                    m.name
                );
            }
            assert_eq!(
                m.kind == Kind::Counter,
                m.name.ends_with("_total"),
                "{}",
                m.name
            );
        }
        assert!(c.produced_by("node").any(|m| m.producer == "node:flows"));
    }
}
