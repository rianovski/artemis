use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
};

use promql_parser::parser::{
    BinModifier, LabelModifier, VectorMatchCardinality,
    token::{
        T_ADD, T_ATAN2, T_DIV, T_EQLC, T_GTE, T_GTR, T_LAND, T_LOR, T_LSS, T_LTE, T_LUNLESS, T_MOD,
        T_MUL, T_NEQ, T_POW, T_SUB, TokenType,
    },
};

use super::{Error, Label, Output, Sample, charge};

pub(super) struct Binary {
    op: TokenType,
    modifier: BinModifier,
}

impl Binary {
    pub(super) fn new(op: TokenType, modifier: Option<BinModifier>) -> Result<Self, Error> {
        let modifier = modifier.unwrap_or_default();
        if !(op.is_comparison_operator()
            || op.is_set_operator()
            || matches!(
                op.id(),
                T_ADD | T_SUB | T_MUL | T_DIV | T_MOD | T_POW | T_ATAN2
            ))
        {
            return Err(Error::Invalid("unsupported binary operator"));
        }
        if modifier.fill_values.lhs.is_some() || modifier.fill_values.rhs.is_some() {
            return Err(Error::Invalid(
                "vector matching fill modifiers are unsupported",
            ));
        }
        Ok(Self { op, modifier })
    }

    pub(super) fn evaluate(
        &self,
        lhs: Output,
        rhs: Output,
        work: &mut super::Work,
    ) -> Result<Output, Error> {
        Ok(match (lhs, rhs) {
            (Output::Scalar(lhs), Output::Scalar(rhs)) => {
                let (value, keep) = self.value(lhs, rhs);
                Output::Scalar(if self.modifier.return_bool {
                    f64::from(keep)
                } else {
                    value
                })
            }
            (Output::Vector(samples), Output::Scalar(scalar)) => {
                Output::Vector(self.vector_scalar(samples, scalar, false, work)?)
            }
            (Output::Scalar(scalar), Output::Vector(samples)) => {
                Output::Vector(self.vector_scalar(samples, scalar, true, work)?)
            }
            (Output::Vector(lhs), Output::Vector(rhs)) if self.op.is_set_operator() => {
                Output::Vector(self.set(lhs, rhs, work)?)
            }
            (Output::Vector(lhs), Output::Vector(rhs)) => {
                Output::Vector(self.join(lhs, rhs, work)?)
            }
            _ => {
                return Err(Error::Invalid(
                    "binary operands must be scalars or instant vectors",
                ));
            }
        })
    }

    fn drops_metadata(&self) -> bool {
        !self.op.is_comparison_operator() || self.modifier.return_bool
    }

    fn value(&self, lhs: f64, rhs: f64) -> (f64, bool) {
        match self.op.id() {
            T_ADD => (lhs + rhs, true),
            T_SUB => (lhs - rhs, true),
            T_MUL => (lhs * rhs, true),
            T_DIV => (lhs / rhs, true),
            T_MOD => (lhs % rhs, true),
            T_POW => (lhs.powf(rhs), true),
            T_ATAN2 => (lhs.atan2(rhs), true),
            T_EQLC => (lhs, lhs == rhs),
            T_NEQ => (lhs, lhs != rhs),
            T_LSS => (lhs, lhs < rhs),
            T_LTE => (lhs, lhs <= rhs),
            T_GTR => (lhs, lhs > rhs),
            T_GTE => (lhs, lhs >= rhs),
            _ => unreachable!("set operators evaluate separately"),
        }
    }

    fn vector_scalar(
        &self,
        mut samples: Vec<Sample>,
        scalar: f64,
        scalar_on_left: bool,
        work: &mut super::Work,
    ) -> Result<Vec<Sample>, Error> {
        charge(work, samples.len())?;
        let drops_metadata = self.drops_metadata();
        samples.retain_mut(|sample| {
            let (value, keep) = if scalar_on_left {
                self.value(scalar, sample.value)
            } else {
                self.value(sample.value, scalar)
            };
            if self.modifier.return_bool {
                sample.value = f64::from(keep);
            } else if !self.op.is_comparison_operator() {
                sample.value = value;
            }
            if drops_metadata {
                sample.labels.retain(|label| !is_metadata(label));
            }
            keep || self.modifier.return_bool
        });
        Ok(samples)
    }

    fn matching_key<'a>(
        &self,
        labels: &'a [Label],
        work: &mut super::Work,
    ) -> Result<Vec<&'a Label>, Error> {
        let matching = &self.modifier.matching;
        let names = match matching {
            Some(LabelModifier::Include(names) | LabelModifier::Exclude(names)) => {
                names.labels.len()
            }
            None => 0,
        };
        charge(work, 1 + labels.len() * (1 + names))?;
        Ok(labels
            .iter()
            .filter(|label| match matching {
                Some(LabelModifier::Include(names)) => names.labels.contains(&label.name),
                Some(LabelModifier::Exclude(names)) => {
                    label.name != "__name__" && !names.labels.contains(&label.name)
                }
                None => label.name != "__name__",
            })
            .collect())
    }

    fn set(
        &self,
        lhs: Vec<Sample>,
        rhs: Vec<Sample>,
        work: &mut super::Work,
    ) -> Result<Vec<Sample>, Error> {
        if lhs.is_empty() || rhs.is_empty() {
            return Ok(match self.op.id() {
                T_LAND => Vec::new(),
                T_LOR if lhs.is_empty() => rhs,
                _ => lhs,
            });
        }
        let mut result = Vec::with_capacity(lhs.len());
        match self.op.id() {
            T_LAND | T_LUNLESS => {
                let keys = rhs
                    .iter()
                    .map(|sample| self.matching_key(&sample.labels, work))
                    .collect::<Result<HashSet<_>, _>>()?;
                let keep_matches = self.op.id() == T_LAND;
                for sample in lhs {
                    if keys.contains(&self.matching_key(&sample.labels, work)?) == keep_matches {
                        result.push(sample);
                    }
                }
            }
            T_LOR => {
                let keys = lhs
                    .iter()
                    .map(|sample| self.matching_key(&sample.labels, work))
                    .collect::<Result<HashSet<_>, _>>()?;
                for sample in rhs {
                    if !keys.contains(&self.matching_key(&sample.labels, work)?) {
                        result.push(sample);
                    }
                }
                result.extend(lhs);
            }
            _ => unreachable!("only set operators use set matching"),
        }
        Ok(result)
    }

    fn join(
        &self,
        lhs: Vec<Sample>,
        rhs: Vec<Sample>,
        work: &mut super::Work,
    ) -> Result<Vec<Sample>, Error> {
        if lhs.is_empty() || rhs.is_empty() {
            return Ok(Vec::new());
        }
        let (many, one, include, swap) = match &self.modifier.card {
            VectorMatchCardinality::OneToOne => (lhs, rhs, None, false),
            VectorMatchCardinality::ManyToOne(labels) => (lhs, rhs, Some(&labels.labels), false),
            VectorMatchCardinality::OneToMany(labels) => (rhs, lhs, Some(&labels.labels), true),
            VectorMatchCardinality::ManyToMany => unreachable!("set operators evaluate separately"),
        };
        let mut index = HashMap::with_capacity(one.len());
        for sample in &one {
            let key = self.matching_key(&sample.labels, work)?;
            if index.insert(key, (sample, Cell::new(false))).is_some() {
                return Err(Error::Invalid(
                    "vector matching requires unique series on the one side",
                ));
            }
        }

        let mut candidates = Vec::with_capacity(many.len());
        for mut sample in many {
            let other = {
                let key = self.matching_key(&sample.labels, work)?;
                let Some((other, matched)) = index.get(&key) else {
                    continue;
                };
                if include.is_none() && matched.replace(true) {
                    return Err(Error::Invalid(
                        "multiple matches require group_left or group_right",
                    ));
                }
                *other
            };
            let (value, keep) = if swap {
                self.value(other.value, sample.value)
            } else {
                self.value(sample.value, other.value)
            };
            sample.value = if self.modifier.return_bool {
                f64::from(keep)
            } else {
                value
            };
            if self.drops_metadata() {
                sample.labels.retain(|label| !is_metadata(label));
            }
            if let Some(names) = include {
                charge(
                    work,
                    names.len() * (1 + sample.labels.len() + other.labels.len()),
                )?;
                for name in names {
                    copy_label(&mut sample.labels, &other.labels, name, work)?;
                }
            } else {
                match &self.modifier.matching {
                    Some(LabelModifier::Include(names)) => {
                        sample
                            .labels
                            .retain(|label| names.labels.contains(&label.name));
                    }
                    Some(LabelModifier::Exclude(names)) => {
                        sample
                            .labels
                            .retain(|label| !names.labels.contains(&label.name));
                    }
                    None => {}
                }
            }
            candidates.push((sample, keep || self.modifier.return_bool));
        }
        let mut seen = HashSet::with_capacity(candidates.len());
        for (sample, keep) in &candidates {
            if (include.is_some() || *keep) && !seen.insert(&sample.labels) {
                return Err(Error::Invalid(
                    "vector matching produces duplicate label sets",
                ));
            }
        }
        Ok(candidates
            .into_iter()
            .filter_map(|(sample, keep)| keep.then_some(sample))
            .collect())
    }
}

fn is_metadata(label: &Label) -> bool {
    matches!(label.name.as_str(), "__name__" | "__type__" | "__unit__")
}

fn copy_label(
    target: &mut Vec<Label>,
    source: &[Label],
    name: &str,
    work: &mut super::Work,
) -> Result<(), Error> {
    let position = target.binary_search_by(|label| label.name.as_str().cmp(name));
    if let Ok(index) = source.binary_search_by(|label| label.name.as_str().cmp(name)) {
        let label = &source[index];
        charge(work, 1 + (label.name.len() + label.value.len()) / 8)?;
        match position {
            Ok(position) => target[position].value.clone_from(&label.value),
            Err(position) => target.insert(position, label.clone()),
        }
    } else if let Ok(position) = position {
        target.remove(position);
    }
    Ok(())
}
