use std::collections::BTreeMap;

use tonic::Status;

use crate::engine::{Filter, Operator, Scope, TagValue};

pub struct Search {
    pub filters: Vec<Filter>,
    pub start: u64,
    pub end: u64,
    pub limit: usize,
    /// Tempo's `spss`: matched spans returned per span set (default 3).
    pub spans_per_span_set: usize,
    /// Attributes named by `| select(...)`, returned on each matched span.
    pub select: Vec<(Scope, String)>,
}

/// Splits `{ selector } | stage …` at the selector's closing brace,
/// skipping braces inside quoted strings.
/// Splits `{ selector } | stage …` after the selector, skipping braces
/// inside quoted strings. A structural chain `{A} >> {B} > {C}` is one
/// selector.
pub(crate) fn split_selector(expression: &str) -> Result<(&str, &str), Status> {
    let mut quoted = false;
    let mut escaped = false;
    let mut depth = 0_usize;
    for (index, c) in expression.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '{' if !quoted => depth += 1,
            '}' if !quoted => {
                depth = depth.checked_sub(1).ok_or_else(unsupported)?;
                if depth == 0 {
                    let (head, rest) = expression.split_at(index + 1);
                    let next = rest.trim_start();
                    let structural = next
                        .strip_prefix(">>")
                        .or_else(|| next.strip_prefix('>'))
                        .is_some_and(|after| after.trim_start().starts_with('{'));
                    if !structural {
                        return Ok((head, rest));
                    }
                }
            }
            _ => {}
        }
    }
    Err(unsupported())
}

/// The fields of a trailing `| select(a, b)` stage, or none.
fn select_stage(rest: &str) -> Result<Vec<(Scope, String)>, Status> {
    let rest = rest.trim();
    if rest.is_empty() {
        return Ok(Vec::new());
    }
    let inner = rest
        .strip_prefix('|')
        .map(str::trim_start)
        .and_then(|r| r.strip_prefix("select"))
        .map(str::trim_start)
        .and_then(|r| r.strip_prefix('('))
        .and_then(|r| r.strip_suffix(')'))
        .ok_or_else(unsupported)?;
    let mut fields = Vec::new();
    for name in inner.split(',') {
        let (scope, key) = tag_identifier(name.trim())?;
        fields.push((scope.ok_or_else(unsupported)?, key.to_string()));
    }
    if fields.len() > 16 {
        return Err(unsupported());
    }
    Ok(fields)
}

pub struct Discovery {
    pub filters: Vec<Filter>,
    pub start: u64,
    pub end: u64,
    pub limit: usize,
    pub scopes: Vec<Scope>,
    pub max_stale: Option<usize>,
}

/// The window of a tag discovery that names no start.
pub const DISCOVERY_DEFAULT_RANGE_NS: u64 = 3_600_000_000_000;

fn now_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() as u64)
}

pub fn discovery(query: &str) -> Result<Discovery, Status> {
    let mut params = parameters(query)?;
    let end = seconds(&mut params, "end", u64::MAX)?;
    // Without a start, the last hour before `end` (or now), as Tempo reads
    // only its ingesters then: from 0, Grafana's unbounded tag lookups read
    // all history and timed out at 60 s (2026-12-07).
    let start = if params.contains_key("start") {
        seconds(&mut params, "start", 0)?
    } else {
        end.min(now_ns()).saturating_sub(DISCOVERY_DEFAULT_RANGE_NS)
    };
    let limit = params
        .remove("limit")
        .map(|value| value.parse::<usize>())
        .transpose()
        .map_err(|_| Status::invalid_argument("tag limit requires an integer"))?
        .filter(|limit| *limit != 0)
        .unwrap_or(1000);
    let scopes = match params.remove("scope").as_deref().unwrap_or("all") {
        "resource" => vec![Scope::Resource],
        "span" => vec![Scope::Span],
        "intrinsic" => vec![Scope::Intrinsic],
        "all" | "" => vec![Scope::Resource, Scope::Span, Scope::Intrinsic],
        "event" | "link" | "instrumentation" => vec![],
        _ => return Err(Status::invalid_argument("invalid tag scope")),
    };
    let expression = params.remove("q").unwrap_or_default();
    let max_stale = params
        .remove("maxStaleValues")
        .map(|value| value.parse::<u32>())
        .transpose()
        .map_err(|_| Status::invalid_argument("maxStaleValues requires an integer"))?
        .filter(|limit| *limit != 0)
        .map(|limit| limit as usize);
    if start > end || limit > 1000 || !params.is_empty() {
        return Err(Status::invalid_argument(
            "unsupported tag parameter or bounds",
        ));
    }
    let filters = if expression.trim().is_empty() {
        vec![]
    } else {
        selector(&expression)?
    };
    Ok(Discovery {
        filters,
        start,
        end,
        limit,
        scopes,
        max_stale,
    })
}

pub(crate) fn valid_key(key: &str) -> bool {
    (1..=256).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}

pub fn tag_identifier(name: &str) -> Result<(Option<Scope>, &str), Status> {
    let (scope, key) = if let Some(key) = name.strip_prefix("resource.") {
        (Some(Scope::Resource), key)
    } else if let Some(key) = name.strip_prefix("span.") {
        (Some(Scope::Span), key)
    } else if let Some(key) = name.strip_prefix('.') {
        (None, key)
    } else {
        let key = name.strip_prefix("span:").unwrap_or(name);
        let scope = matches!(
            key,
            "name" | "duration" | "status" | "statusMessage" | "kind"
        )
        .then_some(Scope::Intrinsic);
        (scope, key)
    };
    if !valid_key(key) {
        return Err(Status::invalid_argument("invalid tag identifier"));
    }
    Ok((scope, key))
}

pub fn parameters(query: &str) -> Result<BTreeMap<String, String>, Status> {
    let mut parameters = BTreeMap::new();
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if parameters
            .insert(key.into_owned(), value.into_owned())
            .is_some()
        {
            return Err(Status::invalid_argument("duplicate query parameter"));
        }
    }
    Ok(parameters)
}

pub fn search(query: &str) -> Result<Search, Status> {
    let mut params = parameters(query)?;
    let start = seconds(&mut params, "start", 0)?;
    let end = seconds(&mut params, "end", u64::MAX)?;
    let limit = params
        .remove("limit")
        .map(|value| value.parse::<usize>())
        .transpose()
        .map_err(|_| Status::invalid_argument("search limit requires an integer"))?
        .unwrap_or(20);
    let spans_per_span_set = params
        .remove("spss")
        .map(|value| value.parse::<usize>())
        .transpose()
        .map_err(|_| Status::invalid_argument("spss requires an integer"))?
        .unwrap_or(3);
    let expression = params.remove("q").unwrap_or_else(|| "{}".into());
    if !params.is_empty()
        || start > end
        || !(1..=1000).contains(&limit)
        || spans_per_span_set > 1000
    {
        return Err(Status::invalid_argument(
            "unsupported search parameter or bounds",
        ));
    }
    let (head, rest) = split_selector(expression.trim())?;
    Ok(Search {
        select: select_stage(rest)?,
        filters: selector(head)?,
        start,
        end,
        limit,
        spans_per_span_set,
    })
}

pub fn seconds(
    params: &mut BTreeMap<String, String>,
    name: &str,
    default: u64,
) -> Result<u64, Status> {
    let Some(value) = params.remove(name) else {
        return Ok(default);
    };
    value
        .parse::<u64>()
        .ok()
        .and_then(|seconds| seconds.checked_mul(1_000_000_000))
        .ok_or_else(|| Status::invalid_argument("search bounds require representable Unix seconds"))
}

fn unsupported() -> Status {
    Status::invalid_argument(
        "search supports comparisons on scoped attributes or span intrinsics joined by &&",
    )
}

pub(crate) fn duration(mut source: &str) -> Option<u64> {
    let mut result = 0_u64;
    while !source.is_empty() {
        let length = source
            .bytes()
            .take_while(|b| b.is_ascii_digit() || *b == b'.')
            .count();
        let (number, suffix) = source.split_at(length);
        let (unit, nanos) = [
            ("ns", 1),
            ("us", 1000),
            ("µs", 1000),
            ("ms", 1_000_000),
            ("s", 1_000_000_000),
            ("m", 60_000_000_000),
            ("h", 3_600_000_000_000),
            ("d", 86_400_000_000_000),
        ]
        .into_iter()
        .find(|(unit, _)| suffix.starts_with(unit))?;
        let (whole, fractional) = number.split_once('.').unwrap_or((number, ""));
        if number.is_empty() || number == "." || fractional.len() > 18 {
            return None;
        }
        let whole = if whole.is_empty() {
            0
        } else {
            whole.parse::<u64>().ok()?
        };
        let mut part = whole.checked_mul(nanos)?;
        if !fractional.is_empty() {
            let fraction = fractional.parse::<u128>().ok()?;
            part = part.checked_add(
                (fraction * u128::from(nanos) / 10_u128.pow(fractional.len() as u32)) as u64,
            )?;
        }
        result = result.checked_add(part)?;
        source = &suffix[unit.len()..];
    }
    Some(result)
}

pub(crate) fn selector(expression: &str) -> Result<Vec<Filter>, Status> {
    // `{A} >> {B} > {C}`: the spans are C's, with structural conditions.
    let mut parts = Vec::new();
    let mut rest = expression.trim();
    loop {
        let (head, tail) = split_one(rest)?;
        let tail = tail.trim_start();
        if tail.is_empty() {
            parts.push((false, head));
            break;
        }
        let (direct, after) = match tail.strip_prefix(">>") {
            Some(after) => (false, after),
            None => (true, tail.strip_prefix('>').ok_or_else(unsupported)?),
        };
        parts.push((direct, head));
        rest = after.trim_start();
        if parts.len() > 8 {
            return Err(Status::invalid_argument(
                "at most 8 structural selectors are supported",
            ));
        }
    }
    let (_, last) = parts.pop().expect("one selector");
    let mut filters = single_selector(last)?;
    if !parts.is_empty() {
        // Nearest ancestor first; each relation is the one written after
        // that selector.
        let mut chain = Vec::with_capacity(parts.len());
        for (direct, head) in parts.into_iter().rev() {
            chain.push((direct, single_selector(head)?));
        }
        let mut structural =
            Filter::new(Scope::Intrinsic, "", Operator::Equal, TagValue::Bool(true));
        structural.ancestors = Some(std::sync::Arc::new(chain));
        filters.push(structural);
    }
    Ok(filters)
}

/// The first `{ … }` of an expression and what follows it.
fn split_one(expression: &str) -> Result<(&str, &str), Status> {
    let mut quoted = false;
    let mut escaped = false;
    for (index, c) in expression.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '}' if !quoted => return Ok(expression.split_at(index + 1)),
            _ => {}
        }
    }
    Err(unsupported())
}

fn single_selector(expression: &str) -> Result<Vec<Filter>, Status> {
    let expression = expression.trim();
    let inner = expression
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .ok_or_else(unsupported)?
        .trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    let mut count = 0;
    // The braces group like parentheses, so `{ a || b }` is one group; a
    // plain conjunction stays a list so each condition can use an index.
    let wrapped = format!("({inner})");
    let (mut filter, rest) = term(&wrapped, &mut count)?;
    if !rest.trim().is_empty() {
        return Err(unsupported());
    }
    if filter.any.is_empty() && !filter.all.is_empty() {
        return Ok(std::mem::take(&mut filter.all));
    }
    Ok(vec![filter])
}

/// `term && term && …`
fn conjunction<'a>(
    mut source: &'a str,
    count: &mut usize,
) -> Result<(Vec<Filter>, &'a str), Status> {
    let mut filters = Vec::new();
    loop {
        let (filter, rest) = term(source, count)?;
        filters.push(filter);
        let rest = rest.trim_start();
        match rest.strip_prefix("&&") {
            Some(rest) => source = rest.trim_start(),
            None => return Ok((filters, rest)),
        }
    }
}

/// A comparison, or a parenthesised group: `(a || b || …)` whose
/// alternatives may themselves be `&&` conjunctions, or `(a && b)`.
fn term<'a>(source: &'a str, count: &mut usize) -> Result<(Filter, &'a str), Status> {
    let Some(inner) = source.strip_prefix('(') else {
        return comparison(source, count);
    };
    let group = |mut filters: Vec<Filter>| {
        if filters.len() == 1 {
            return filters.pop().expect("one filter");
        }
        let mut group = Filter::new(Scope::Intrinsic, "", Operator::Equal, TagValue::Bool(true));
        group.all = filters;
        group
    };
    let (first, mut rest) = conjunction(inner.trim_start(), count)?;
    let mut any = vec![group(first)];
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("||") {
            let (next, after) = conjunction(after.trim_start(), count)?;
            any.push(group(next));
            rest = after;
        } else if let Some(after) = rest.strip_prefix(')') {
            if any.len() == 1 {
                return Ok((any.pop().expect("one filter"), after));
            }
            let mut group =
                Filter::new(Scope::Intrinsic, "", Operator::Equal, TagValue::Bool(true));
            group.any = any;
            return Ok((group, after));
        } else {
            return Err(unsupported());
        }
    }
}

fn comparison<'a>(remaining: &'a str, count: &mut usize) -> Result<(Filter, &'a str), Status> {
    *count += 1;
    if *count > 16 {
        return Err(Status::invalid_argument(
            "at most 16 search predicates are supported",
        ));
    }
    let key_len = remaining
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || b"._:-".contains(b))
        .count();
    let (name, suffix) = remaining.split_at(key_len);
    let (scope, key) = tag_identifier(name)?;
    let scope = scope.ok_or_else(unsupported)?;
    let suffix = suffix.trim_start();
    let (literal, operator) = [
        ("!=", Operator::NotEqual),
        ("=~", Operator::Match),
        ("!~", Operator::NotMatch),
        (">=", Operator::GreaterEqual),
        ("<=", Operator::LessEqual),
        ("=", Operator::Equal),
        (">", Operator::Greater),
        ("<", Operator::Less),
    ]
    .into_iter()
    .find_map(|(token, operator)| {
        suffix
            .strip_prefix(token)
            .map(|literal| (literal.trim_start(), operator))
    })
    .ok_or_else(unsupported)?;
    if let Some(after) = literal.strip_prefix("nil")
        && !after.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
    {
        let operator = match operator {
            Operator::NotEqual => Operator::Exists,
            Operator::Equal => Operator::Missing,
            _ => return Err(unsupported()),
        };
        return Ok((
            Filter::new(scope, key, operator, TagValue::Bool(true)),
            after,
        ));
    }
    let (value, suffix) = literal_value(literal, scope, key)?;
    let regex = matches!(operator, Operator::Match | Operator::NotMatch);
    if (regex && !matches!(value, TagValue::String(_)))
        || (matches!(
            &value,
            TagValue::String(_) | TagValue::Bool(_) | TagValue::Status(_) | TagValue::Kind(_)
        ) && !matches!(
            operator,
            Operator::Equal | Operator::NotEqual | Operator::Match | Operator::NotMatch
        ))
    {
        return Err(unsupported());
    }
    let mut filter = Filter::new(scope, key, operator, value);
    if regex {
        let TagValue::String(pattern) = &filter.value else {
            unreachable!()
        };
        // Tempo anchors regular expressions to the whole value.
        let pattern = regex::RegexBuilder::new(&format!("^(?:{pattern})$"))
            .size_limit(1 << 20)
            .build()
            .map_err(|_| Status::invalid_argument("invalid regular expression"))?;
        filter.pattern = Some(std::sync::Arc::new(pattern));
    }
    Ok((filter, suffix))
}

fn literal_value<'a>(
    source: &'a str,
    scope: Scope,
    key: &str,
) -> Result<(TagValue<'static>, &'a str), Status> {
    if source.starts_with('"') {
        if scope == Scope::Intrinsic && !matches!(key, "name" | "statusMessage") {
            return Err(unsupported());
        }
        let mut values = serde_json::Deserializer::from_str(source).into_iter::<String>();
        let value = values
            .next()
            .transpose()
            .map_err(|_| unsupported())?
            .ok_or_else(unsupported)?;
        if value.len() > 4096 {
            return Err(Status::invalid_argument(
                "search literal exceeds 4096 bytes",
            ));
        }
        return Ok((
            TagValue::String(value.into()),
            &source[values.byte_offset()..],
        ));
    }
    let end = source
        .find(|c: char| c.is_whitespace() || matches!(c, '&' | '|' | ')'))
        .unwrap_or(source.len());
    let (value, suffix) = source.split_at(end);
    let value = if scope == Scope::Intrinsic {
        match (key, value) {
            ("status", "ok") => TagValue::Status("ok"),
            ("status", "error") => TagValue::Status("error"),
            ("status", "unset") => TagValue::Status("unset"),
            ("kind", "server") => TagValue::Kind("server"),
            ("kind", "client") => TagValue::Kind("client"),
            ("kind", "producer") => TagValue::Kind("producer"),
            ("kind", "consumer") => TagValue::Kind("consumer"),
            ("kind", "internal") => TagValue::Kind("internal"),
            ("kind", "unspecified") => TagValue::Kind("unspecified"),
            ("duration", value) if !value.is_empty() => {
                TagValue::Duration(duration(value).ok_or_else(unsupported)?)
            }
            _ => return Err(unsupported()),
        }
    } else if let Ok(value) = value.parse::<bool>() {
        TagValue::Bool(value)
    } else if let Ok(value) = value.parse::<i64>() {
        TagValue::Int(value)
    } else if value.contains(['.', 'e', 'E'])
        && let Ok(value) = value.parse::<f64>()
        && value.is_finite()
    {
        TagValue::Float(value)
    } else {
        return Err(unsupported());
    };
    Ok((value, suffix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_without_a_start_reads_the_hour_before_its_end() {
        let bounded = discovery("start=10&end=7200").unwrap();
        assert_eq!(
            (bounded.start, bounded.end),
            (10_000_000_000, 7_200_000_000_000)
        );
        let ended = discovery("end=7200").unwrap();
        assert_eq!(ended.start, 3_600_000_000_000);
        let open = discovery("").unwrap();
        assert_eq!(open.end, u64::MAX);
        let age = now_ns() - open.start;
        assert!(
            (DISCOVERY_DEFAULT_RANGE_NS..DISCOVERY_DEFAULT_RANGE_NS + 60_000_000_000)
                .contains(&age)
        );
    }
}
