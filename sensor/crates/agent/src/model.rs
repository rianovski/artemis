//! What collectors produce: metric families of labelled values, gathered in
//! one `Out` per collection cycle and encoded to OTLP once.

use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A monotonic counter. Sent as a cumulative sum, like today's agent does,
    /// so the hub's Prometheus sees the same series. Names end in `_total`.
    Counter,
    Gauge,
    /// Prometheus histogram: sent as an OTLP histogram, so the hub exposes
    /// `_bucket`, `_sum` and `_count` exactly as for today's agent.
    Histogram,
    /// Prometheus summary: sent as an OTLP summary.
    Summary,
}

/// Cumulative bucket counts by upper bound (the +Inf bucket is `count`).
#[derive(Debug, Clone, Default)]
pub struct Hist {
    pub count: f64,
    pub sum: f64,
    pub buckets: Vec<(f64, f64)>,
}

#[derive(Debug, Clone, Default)]
pub struct Summ {
    pub count: f64,
    pub sum: f64,
    pub quantiles: Vec<(f64, f64)>,
}

pub type Labels = Vec<(&'static str, String)>;

#[derive(Debug, Default)]
pub struct Family {
    pub kind: Option<Kind>,
    pub points: Vec<(Labels, f64)>,
    pub histograms: Vec<(Labels, Hist)>,
    pub summaries: Vec<(Labels, Summ)>,
}

/// One cycle's samples, by metric name.
#[derive(Debug, Default)]
pub struct Out {
    pub families: BTreeMap<String, Family>,
}

impl Out {
    pub fn gauge(&mut self, name: impl Into<String>, labels: Labels, value: f64) {
        self.push(name.into(), Kind::Gauge, labels, value);
    }

    pub fn counter(&mut self, name: impl Into<String>, labels: Labels, value: f64) {
        self.push(name.into(), Kind::Counter, labels, value);
    }

    /// Counter when the name ends in `_total`, otherwise gauge: the rule
    /// node_exporter and cAdvisor follow for everything the agent sends.
    pub fn sample(&mut self, name: impl Into<String>, labels: Labels, value: f64) {
        let name = name.into();
        let kind = if name.ends_with("_total") {
            Kind::Counter
        } else {
            Kind::Gauge
        };
        self.push(name, kind, labels, value);
    }

    fn push(&mut self, name: String, kind: Kind, labels: Labels, value: f64) {
        // NaN is a value Prometheus keeps (an exporter's "no data"); infinities are not sent.
        if value.is_infinite() {
            return;
        }
        let family = self.families.entry(name).or_default();
        family.kind.get_or_insert(kind);
        family.points.push((labels, value));
    }

    pub fn histogram(&mut self, name: impl Into<String>, labels: Labels, h: Hist) {
        let family = self.families.entry(name.into()).or_default();
        family.kind.get_or_insert(Kind::Histogram);
        family.histograms.push((labels, h));
    }

    pub fn summary(&mut self, name: impl Into<String>, labels: Labels, s: Summ) {
        let family = self.families.entry(name.into()).or_default();
        family.kind.get_or_insert(Kind::Summary);
        family.summaries.push((labels, s));
    }

    /// Histograms and summaries as plain gauges (`_bucket` with `le`,
    /// `_sum`, `_count`, `quantile`), the way today's agent delivers them:
    /// the hub keeps one type per name, so while both agents send, the new
    /// one must match.
    pub fn flattened(self) -> Out {
        let mut out = Out::default();
        for (name, family) in self.families {
            match family.kind {
                Some(Kind::Histogram) => {
                    for (labels, h) in family.histograms {
                        for (le, n) in &h.buckets {
                            let mut l = labels.clone();
                            l.push(("le", label_float(*le)));
                            out.gauge(format!("{name}_bucket"), l, *n);
                        }
                        let mut l = labels.clone();
                        l.push(("le", "+Inf".into()));
                        out.gauge(format!("{name}_bucket"), l, h.count);
                        out.gauge(format!("{name}_sum"), labels.clone(), h.sum);
                        out.gauge(format!("{name}_count"), labels, h.count);
                    }
                }
                Some(Kind::Summary) => {
                    for (labels, s) in family.summaries {
                        for (q, v) in &s.quantiles {
                            let mut l = labels.clone();
                            l.push(("quantile", label_float(*q)));
                            out.gauge(name.clone(), l, *v);
                        }
                        out.gauge(format!("{name}_sum"), labels.clone(), s.sum);
                        out.gauge(format!("{name}_count"), labels, s.count);
                    }
                }
                _ => {
                    let into = out.families.entry(name).or_default();
                    into.kind = into.kind.or(family.kind);
                    into.points.extend(family.points);
                }
            }
        }
        out
    }

    /// Series as Prometheus counts them (a histogram is one per bucket,
    /// plus `_sum` and `_count`).
    pub fn series(&self) -> usize {
        self.families
            .values()
            .map(|f| {
                f.points.len()
                    + f.histograms
                        .iter()
                        .map(|(_, h)| h.buckets.len() + 3)
                        .sum::<usize>()
                    + f.summaries
                        .iter()
                        .map(|(_, s)| s.quantiles.len() + 2)
                        .sum::<usize>()
            })
            .sum()
    }
}

/// A bound as the hub shows it today: "1.0", "99.9", "0.5".
pub fn label_float(v: f64) -> String {
    format!("{v:?}")
}

/// Shorthand for building label lists.
#[macro_export]
macro_rules! labels {
    () => { Vec::new() };
    ($($k:literal => $v:expr),+ $(,)?) => { vec![$(($k, $v.to_string())),+] };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_follows_the_suffix_and_infinities_are_dropped() {
        let mut out = Out::default();
        out.sample("a_total", labels!(), 1.0);
        out.sample("b", labels!("x" => "1"), 2.0);
        out.sample("b", labels!(), f64::INFINITY);
        out.sample("c", labels!(), f64::NAN);
        assert_eq!(out.families["a_total"].kind, Some(Kind::Counter));
        assert_eq!(out.families["b"].kind, Some(Kind::Gauge));
        assert_eq!(out.series(), 3);
    }

    #[test]
    fn histograms_and_summaries_flatten_like_todays_agent() {
        let mut out = Out::default();
        out.histogram(
            "h",
            labels!("cmd" => "get"),
            Hist {
                count: 5.0,
                sum: 9.0,
                buckets: vec![(1.0, 2.0), (33.0, 4.0)],
            },
        );
        out.summary(
            "s",
            labels!(),
            Summ {
                count: 4.0,
                sum: 10.0,
                quantiles: vec![(50.0, 3.0), (99.9, 7.0)],
            },
        );
        let f = out.flattened();
        let le: Vec<String> = f.families["h_bucket"]
            .points
            .iter()
            .map(|(l, _)| l.iter().find(|(k, _)| *k == "le").unwrap().1.clone())
            .collect();
        assert_eq!(le, ["1.0", "33.0", "+Inf"]);
        assert_eq!(f.families["h_count"].points[0].1, 5.0);
        let q: Vec<String> = f.families["s"]
            .points
            .iter()
            .map(|(l, _)| l[0].1.clone())
            .collect();
        assert_eq!(q, ["50.0", "99.9"]);
        assert_eq!(f.families["s_sum"].points[0].1, 10.0);
    }
}
