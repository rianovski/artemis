use std::{borrow::Cow, collections::BTreeMap};

use regex::Regex;

use crate::{
    model::{self, Label},
    query::MAX_PARSED_FIELDS,
};

pub(crate) struct Extracted<'a> {
    labels: &'a [Label],
    metadata: &'a [Label],
    replace_metadata: bool,
    fields: BTreeMap<String, String>,
    /// Stream labels and metadata a `drop` or `keep` stage removed.
    /// (Names borrowed from them: no copy per event.)
    dropped: Vec<&'a str>,
}

impl<'a> Extracted<'a> {
    pub(crate) fn new(labels: &'a [Label], metadata: &'a [Label], replace_metadata: bool) -> Self {
        Self {
            labels,
            metadata,
            replace_metadata,
            fields: BTreeMap::new(),
            dropped: Vec::new(),
        }
    }

    /// A label as later stages see it: a parsed field, else a stream label
    /// or structured metadata a `drop` or `keep` stage left.
    pub(crate) fn lookup(&self, name: &str) -> Option<String> {
        self.get(name)
            .or_else(|| {
                (!self.dropped.contains(&name))
                    .then(|| {
                        model::find_label(self.labels, name)
                            .or_else(|| model::find_label(self.metadata, name))
                    })
                    .flatten()
            })
            .map(str::to_owned)
    }

    /// Keeps the labels `keep` accepts (by name and the value later stages
    /// see) and removes the rest wherever they come from (`| drop`, `| keep`).
    pub(crate) fn retain(&mut self, keep: impl Fn(&str, Option<&str>) -> bool) {
        let (labels, metadata) = (self.labels, self.metadata);
        for label in labels.iter().chain(metadata) {
            let name = label.name.as_str();
            if self.dropped.contains(&name) {
                continue;
            }
            let value = self
                .fields
                .get(name)
                .map_or(label.value.as_str(), String::as_str);
            if !keep(name, Some(value)) {
                self.fields.remove(name);
                self.dropped.push(name);
            }
        }
        self.fields.retain(|name, value| keep(name, Some(value)));
    }

    pub(crate) fn empty(&self) -> Self {
        Self::new(self.labels, self.metadata, self.replace_metadata)
    }

    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        self.fields.get(name).map(String::as_str)
    }

    /// A stream label always renames a parsed field to `<name>_extracted`;
    /// structured metadata does so unless parsed fields replace it (Loki 3.6).
    fn collides(&self, name: &str) -> bool {
        model::find_label(self.labels, name).is_some()
            || (!self.replace_metadata && model::find_label(self.metadata, name).is_some())
    }

    pub(crate) fn insert(&mut self, name: &str, value: &str) -> Result<(), &'static str> {
        if name.is_empty() || name.starts_with("__") {
            return Ok(());
        }
        let name = if self.collides(name) {
            Cow::Owned(format!("{name}_extracted"))
        } else {
            Cow::Borrowed(name)
        };
        if self.fields.contains_key(name.as_ref()) {
            return Ok(());
        }
        if self.fields.len() >= MAX_PARSED_FIELDS
            || !model::valid_name(&name)
            || value.len() > model::MAX_METADATA_VALUE_BYTES
        {
            return Err("parsed field limit");
        }
        self.fields.insert(name.into_owned(), value.into());
        Ok(())
    }

    /// Sets a label from `label_format`, replacing any value it had.
    pub(crate) fn set(&mut self, name: &str, value: String) -> Result<(), &'static str> {
        if !self.fields.contains_key(name) && self.fields.len() >= MAX_PARSED_FIELDS {
            return Err("parsed field limit");
        }
        if value.len() > model::MAX_METADATA_VALUE_BYTES {
            return Err("parsed field limit");
        }
        self.fields.insert(name.to_owned(), value);
        Ok(())
    }

    pub(crate) fn remove(&mut self, name: &str) {
        self.fields.remove(name);
    }

    pub(crate) fn merge(&mut self, other: Self) -> Result<(), &'static str> {
        let additional = other
            .fields
            .keys()
            .filter(|key| !self.fields.contains_key(*key))
            .count();
        if self.fields.len() + additional > MAX_PARSED_FIELDS {
            return Err("parsed field limit");
        }
        for (name, value) in other.fields {
            self.fields.entry(name).or_insert(value);
        }
        Ok(())
    }

    pub(crate) fn error(&mut self, code: &str) {
        self.fields
            .entry("__error__".into())
            .or_insert_with(|| code.into());
    }

    fn logfmt_error(&mut self, position: usize, detail: &str) {
        if self.get("__error__").is_none() {
            self.error("LogfmtParserErr");
            self.fields.insert(
                "__error_details__".into(),
                format!("logfmt syntax error at pos {position} : {detail}"),
            );
        }
    }

    /// A `model::dropped` marker for each stream label or metadata a stage
    /// removed, then the parsed fields.
    pub(crate) fn into_labels(self) -> Vec<Label> {
        // Markers sort before every valid name, so the labels stay sorted.
        let mut dropped = self.dropped;
        dropped.sort_unstable();
        dropped
            .into_iter()
            .map(|name| Label {
                name: model::dropped(name),
                value: String::new(),
            })
            .chain(
                self.fields
                    .into_iter()
                    .map(|(name, value)| Label { name, value }),
            )
            .collect()
    }

    pub(crate) fn regexp(&mut self, regex: &Regex, line: &str) {
        let Some(captures) = regex.captures(line) else {
            return;
        };
        for (index, name) in regex.capture_names().enumerate() {
            if let Some(name) = name {
                let value = captures.get(index).map_or("", |matched| matched.as_str());
                if self.insert(name, value).is_err() {
                    self.error("RegexpParserErr");
                    break;
                }
            }
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Logfmt {
    pub(crate) strict: bool,
    pub(crate) keep_empty: bool,
    pub(crate) fields: BTreeMap<String, Vec<String>>,
}

impl Logfmt {
    pub(crate) fn parse(&self, line: &str, output: &mut Extracted<'_>) {
        let mut tail = line;
        while !tail.is_empty() {
            tail = tail.trim_start_matches(separator);
            if tail.is_empty() {
                break;
            }
            let start = line.len() - tail.len();
            let (name, value) = match logfmt_pair(&mut tail) {
                Ok(pair) => pair,
                Err((offset, detail)) if self.strict => {
                    output.logfmt_error(start + offset + 1, detail);
                    break;
                }
                Err(_) => continue,
            };
            let name = sanitize(name);
            if name.is_empty() {
                continue;
            }
            let result = if self.fields.is_empty() {
                if !value.is_empty() || self.keep_empty {
                    output.insert(&name, &value)
                } else {
                    Ok(())
                }
            } else if let Some(destinations) = self.fields.get(name.as_ref()) {
                destinations
                    .iter()
                    .try_for_each(|destination| output.insert(destination, &value))
            } else {
                Ok(())
            };
            if result.is_err() {
                output.error("LogfmtParserErr");
                return;
            }
        }
        for name in self.fields.values().flatten() {
            if !output.collides(name) && output.insert(name, "").is_err() {
                output.error("LogfmtParserErr");
                break;
            }
        }
    }
}

fn separator(ch: char) -> bool {
    ch <= ' '
}

fn logfmt_pair<'a>(tail: &mut &'a str) -> Result<(&'a str, Cow<'a, str>), (usize, &'static str)> {
    let line = *tail;
    let key_end = line
        .find(|ch| separator(ch) || matches!(ch, '=' | '"'))
        .unwrap_or(line.len());
    let (name, rest) = line.split_at(key_end);
    if name.is_empty() || rest.starts_with('"') {
        *tail = line.trim_start_matches(|ch| !separator(ch));
        return Err((key_end, unexpected_delimiter(rest.as_bytes()[0])));
    }
    let Some(rest) = rest.strip_prefix('=') else {
        *tail = rest;
        return Ok((name, Cow::Borrowed("")));
    };
    if let Some(quoted) = rest.strip_prefix('"') {
        let mut escaped = false;
        let mut has_escape = false;
        for (index, byte) in quoted.bytes().enumerate() {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
                has_escape = true;
            } else if byte == b'"' {
                *tail = &quoted[index + 1..];
                let value = if has_escape {
                    decode_quoted(&rest[..index + 2])
                        .map(Cow::Owned)
                        .ok_or((key_end + index + 3, "invalid quoted value"))?
                } else {
                    Cow::Borrowed(&quoted[..index])
                };
                return Ok((name, value));
            }
        }
        *tail = "";
        return Err((line.len(), "unterminated quoted value"));
    }
    let end = rest.find(separator).unwrap_or(rest.len());
    let (value, rest) = rest.split_at(end);
    *tail = rest;
    if let Some(index) = value.find(['=', '"']) {
        return Err((
            key_end + 1 + index,
            unexpected_delimiter(value.as_bytes()[index]),
        ));
    }
    Ok((name, Cow::Borrowed(value)))
}

fn unexpected_delimiter(delimiter: u8) -> &'static str {
    if delimiter == b'=' {
        "unexpected '='"
    } else {
        "unexpected '\"'"
    }
}

fn decode_quoted(value: &str) -> Option<String> {
    if let Ok(decoded) = serde_json::from_str(value) {
        return Some(decoded);
    }
    // Logfmt also accepts escaped apostrophes inside double quotes.
    let mut normalized = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let next = chars.next()?;
            if next != '\'' {
                normalized.push(ch);
            }
            normalized.push(next);
        } else {
            normalized.push(ch);
        }
    }
    serde_json::from_str(&normalized).ok()
}

fn sanitize(name: &str) -> Cow<'_, str> {
    let name = name.trim();
    if name.is_empty() || model::valid_name(name) {
        return Cow::Borrowed(name);
    }
    let mut result = String::with_capacity(name.len() + 1);
    if name.as_bytes()[0].is_ascii_digit() {
        result.push('_');
    }
    result.extend(name.chars().map(|ch| {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            ch
        } else {
            '_'
        }
    }));
    Cow::Owned(result)
}
