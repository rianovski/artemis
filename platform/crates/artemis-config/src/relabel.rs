use std::collections::BTreeMap;

use regex::{Regex, RegexBuilder};
use serde::Deserialize;

const MAX_LABELS: usize = 32;
const MAX_LABEL_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Action {
    #[default]
    Replace,
    Keep,
    Drop,
    LabelKeep,
    LabelDrop,
    LabelMap,
    KeepEqual,
    DropEqual,
    HashMod,
    Lowercase,
    Uppercase,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Rule {
    action: Action,
    source_labels: Vec<String>,
    separator: String,
    regex: String,
    target_label: Option<String>,
    replacement: Option<String>,
    modulus: u64,
}

impl Default for Rule {
    fn default() -> Self {
        Self {
            action: Action::Replace,
            source_labels: Vec::new(),
            separator: ";".into(),
            regex: "(.*)".into(),
            target_label: None,
            replacement: None,
            modulus: 0,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "Rule")]
pub struct MetricRelabel {
    action: Action,
    source_labels: Vec<String>,
    separator: String,
    regex: Regex,
    target_label: Option<String>,
    replacement: String,
    modulus: u64,
}

impl PartialEq for MetricRelabel {
    fn eq(&self, other: &Self) -> bool {
        self.action == other.action
            && self.source_labels == other.source_labels
            && self.separator == other.separator
            && self.regex.as_str() == other.regex.as_str()
            && self.target_label == other.target_label
            && self.replacement == other.replacement
            && self.modulus == other.modulus
    }
}

fn valid_label(name: &str) -> bool {
    if name == "__name__" {
        return true;
    }
    let mut bytes = name.bytes();
    name.len() <= MAX_LABEL_BYTES
        && !name.starts_with("__")
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn valid_target_template(template: &str) -> bool {
    static VARIABLES: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let variables = VARIABLES.get_or_init(|| {
        Regex::new(r"\$([A-Za-z0-9_]+|\{[A-Za-z0-9_]+\})").expect("constant capture template")
    });
    template.len() <= MAX_LABEL_BYTES && valid_label(&variables.replace_all(template, "x"))
}

impl TryFrom<Rule> for MetricRelabel {
    type Error = &'static str;

    fn try_from(rule: Rule) -> Result<Self, Self::Error> {
        if rule.source_labels.len() > MAX_LABELS
            || rule.source_labels.iter().any(|name| !valid_label(name))
            || rule.separator.len() > 32
            || rule.regex.len() > MAX_LABEL_BYTES
            || rule
                .replacement
                .as_ref()
                .is_some_and(|value| value.len() > MAX_LABEL_BYTES)
        {
            return Err("invalid relabel rule bounds");
        }
        if rule.modulus != 0 && rule.action != Action::HashMod {
            return Err("modulus requires hashmod");
        }
        match rule.action {
            Action::HashMod
                if rule.modulus > 0
                    && rule.target_label.as_deref().is_some_and(valid_label)
                    && rule.replacement.is_none() => {}
            Action::Lowercase | Action::Uppercase
                if rule.target_label.as_deref().is_some_and(valid_label)
                    && rule
                        .replacement
                        .as_deref()
                        .is_none_or(|value| value == "$1") => {}
            Action::KeepEqual | Action::DropEqual
                if rule.target_label.as_deref().is_some_and(valid_label)
                    && rule.regex == "(.*)"
                    && rule.separator == ";"
                    && rule.replacement.is_none() => {}
            Action::LabelMap
                if rule.target_label.is_none()
                    && rule.source_labels.is_empty()
                    && rule.separator == ";" => {}
            Action::Replace
                if rule
                    .target_label
                    .as_deref()
                    .is_some_and(valid_target_template) => {}
            Action::Keep | Action::Drop
                if rule.target_label.is_none() && rule.replacement.is_none() => {}
            Action::LabelKeep | Action::LabelDrop
                if rule.source_labels.is_empty()
                    && rule.separator == ";"
                    && rule.target_label.is_none()
                    && rule.replacement.is_none() => {}
            _ => return Err("invalid fields for relabel action"),
        }
        let regex = RegexBuilder::new(&format!("^(?s:{})$", rule.regex))
            .size_limit(1 << 18)
            .dfa_size_limit(1 << 16)
            .build()
            .map_err(|_| "invalid relabel regular expression")?;
        Ok(Self {
            action: rule.action,
            modulus: rule.modulus,
            source_labels: rule.source_labels,
            separator: rule.separator,
            regex,
            target_label: rule.target_label,
            replacement: rule.replacement.unwrap_or_else(|| "$1".into()),
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RelabelLimit;

impl MetricRelabel {
    pub fn apply(&self, labels: &mut BTreeMap<String, String>) -> Result<bool, RelabelLimit> {
        if matches!(self.action, Action::LabelKeep | Action::LabelDrop) {
            labels
                .retain(|name, _| self.regex.is_match(name) == (self.action == Action::LabelKeep));
            return Ok(true);
        }
        if self.action == Action::LabelMap {
            let mut updates = Vec::new();
            for (name, value) in labels.iter() {
                if let Some(captures) = self.regex.captures(name) {
                    let mut target = String::new();
                    captures.expand(&self.replacement, &mut target);
                    if !valid_label(&target) {
                        return Err(RelabelLimit);
                    }
                    updates.push((target, value.clone()));
                }
            }
            for (target, value) in updates {
                set_label(labels, &target, value)?;
            }
            return Ok(true);
        }
        let value = self
            .source_labels
            .iter()
            .map(|label| labels.get(label).map_or("", String::as_str))
            .collect::<Vec<_>>()
            .join(&self.separator);
        if let Some(target) = &self.target_label {
            match self.action {
                Action::Lowercase | Action::Uppercase => {
                    let mapper = icu_casemap::CaseMapperBorrowed::new();
                    let replacement = value
                        .chars()
                        .map(|ch| {
                            if self.action == Action::Lowercase {
                                mapper.simple_lowercase(ch)
                            } else {
                                mapper.simple_uppercase(ch)
                            }
                        })
                        .collect();
                    set_label(labels, target, replacement)?;
                    return Ok(true);
                }
                Action::KeepEqual | Action::DropEqual => {
                    let equal = labels.get(target).map_or("", String::as_str) == value;
                    return Ok(equal == (self.action == Action::KeepEqual));
                }
                Action::HashMod => {
                    let digest = md5::compute(value.as_bytes());
                    let hash =
                        u64::from_be_bytes(digest.0[8..].try_into().expect("eight MD5 bytes"));
                    set_label(labels, target, (hash % self.modulus).to_string())?;
                    return Ok(true);
                }
                _ => {}
            }
            if let Some(captures) = self.regex.captures(&value) {
                let mut expanded_target = String::new();
                captures.expand(target, &mut expanded_target);
                if expanded_target.len() > MAX_LABEL_BYTES {
                    return Err(RelabelLimit);
                }
                if !valid_label(&expanded_target) {
                    return Ok(true);
                }
                let mut replacement = String::new();
                captures.expand(&self.replacement, &mut replacement);
                set_label(labels, &expanded_target, replacement)?;
            }
            return Ok(true);
        }
        Ok(self.regex.is_match(&value) == (self.action == Action::Keep))
    }
}

fn set_label(
    labels: &mut BTreeMap<String, String>,
    target: &str,
    value: String,
) -> Result<(), RelabelLimit> {
    if value.is_empty() {
        labels.remove(target);
    } else {
        if value.len() > MAX_LABEL_BYTES
            || (labels.len() > MAX_LABELS && !labels.contains_key(target))
        {
            return Err(RelabelLimit);
        }
        labels.insert(target.into(), value);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equality_missing_labels_and_mapping_snapshot_follow_rule_order() {
        let mut labels = BTreeMap::from([("a".into(), "x".into()), ("copy_a".into(), "y".into())]);
        let mapping: MetricRelabel =
            toml::from_str("action='labelmap'\nregex='(.*)'\nreplacement='copy_$1'").unwrap();
        mapping.apply(&mut labels).unwrap();
        assert_eq!(labels["copy_a"], "x");
        assert_eq!(labels["copy_copy_a"], "y");
        assert!(!labels.contains_key("copy_copy_copy_a"));
        for (action, expected) in [("keepequal", true), ("dropequal", false)] {
            let rule: MetricRelabel = toml::from_str(&format!(
                "action='{action}'\nsource_labels=['missing']\ntarget_label='absent'"
            ))
            .unwrap();
            assert_eq!(rule.apply(&mut labels).unwrap(), expected);
        }
        let rule: MetricRelabel = toml::from_str(
            "action='hashmod'\nsource_labels=['a']\ntarget_label='shard'\nmodulus=17",
        )
        .unwrap();
        rule.apply(&mut labels).unwrap();
        assert_eq!(labels["shard"], "5");
    }

    #[test]
    fn unicode_case_mapping_and_dynamic_targets_preserve_prometheus_semantics() {
        let mut labels = BTreeMap::from([
            ("text".into(), "İΣßᾀﬃ".into()),
            ("rack".into(), "west".into()),
        ]);
        for (action, expected) in [("lowercase", "iσßᾀﬃ"), ("uppercase", "İΣßᾈﬃ")] {
            let rule: MetricRelabel = toml::from_str(&format!(
                "action='{action}'\nsource_labels=['text']\ntarget_label='result'"
            ))
            .unwrap();
            rule.apply(&mut labels).unwrap();
            assert_eq!(labels["result"], expected);
        }
        let rule: MetricRelabel = toml::from_str(
            "source_labels=['rack']\ntarget_label='rack_${1}'\nreplacement='value-$1'",
        )
        .unwrap();
        rule.apply(&mut labels).unwrap();
        assert_eq!(labels["rack_west"], "value-west");
        labels.insert("rack".into(), "invalid-name".into());
        let before = labels.clone();
        rule.apply(&mut labels).unwrap();
        assert_eq!(labels, before);
        labels.insert("rack".into(), "x".repeat(MAX_LABEL_BYTES));
        assert!(rule.apply(&mut labels).is_err());
        let remove: MetricRelabel =
            toml::from_str("action='lowercase'\nsource_labels=['absent']\ntarget_label='text'")
                .unwrap();
        remove.apply(&mut labels).unwrap();
        assert!(!labels.contains_key("text"));
    }

    #[test]
    fn new_relabel_actions_validate_bounds_and_fields() {
        for source in [
            "action='hashmod'\ntarget_label='shard'\nmodulus=0",
            "action='keepequal'\ntarget_label='a'\nregex='x'",
            "action='dropequal'\ntarget_label='a'\nseparator=':'",
            "action='labelmap'\ntarget_label='a'",
            "action='uppercase'\ntarget_label='a'\nreplacement='custom'",
            "target_label='invalid-${1}'",
            "target_label='${}'",
            "target_label='$'",
        ] {
            assert!(toml::from_str::<MetricRelabel>(source).is_err(), "{source}");
        }
        let rule: MetricRelabel =
            toml::from_str("action='labelmap'\nregex='(.*)'\nreplacement='copy_$1'").unwrap();
        let mut labels = (0..32)
            .map(|n| (format!("label_{n}"), "x".into()))
            .collect();
        assert!(rule.apply(&mut labels).is_err());
    }
}
