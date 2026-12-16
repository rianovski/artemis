//! IIS request logs (phase 18.9): W3C extended files, one line per request.
//! Each line becomes logfmt (`method=GET path=/api status=200
//! duration_ms=15 …`) so Loki's `| logfmt` reads it, whatever fields the site
//! logs; the `#Fields:` header names them. Values are space-separated with
//! spaces inside a value written as `+`, and `-` means empty.
//!
//! The server's own address (`s-ip`) and name are left out: no address of the
//! host leaves the agent.

/// The fields a `#Fields:` header names, or None for another line.
pub fn fields_of(line: &str) -> Option<Vec<String>> {
    let rest = line.trim_end().strip_prefix("#Fields:")?;
    Some(rest.split_whitespace().map(str::to_string).collect())
}

/// One request.
#[derive(Debug, PartialEq)]
pub struct Entry {
    pub time_ns: u64,
    pub status: u16,
    pub level: &'static str,
    pub line: String,
}

fn key_of(field: &str) -> Option<String> {
    Some(
        match field {
            "date" | "time" | "s-ip" | "s-computername" | "s-sitename" => return None,
            "cs-method" => "method",
            "cs-uri-stem" => "path",
            "cs-uri-query" => "query",
            "s-port" => "port",
            "cs-username" => "user",
            "c-ip" => "client_ip",
            "cs-version" => "protocol",
            "cs(User-Agent)" => "user_agent",
            "cs(Referer)" => "referer",
            "cs(Cookie)" => return None,
            "cs-host" => "host",
            "sc-status" => "status",
            "sc-substatus" => "substatus",
            "sc-win32-status" => "win32_status",
            "sc-bytes" => "bytes_sent",
            "cs-bytes" => "bytes_received",
            "time-taken" => "duration_ms",
            other => {
                let k: String = other
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() {
                            c.to_ascii_lowercase()
                        } else {
                            '_'
                        }
                    })
                    .collect();
                return Some(k.trim_matches('_').to_string());
            }
        }
        .to_string(),
    )
}

/// `key=value`, quoted when the value needs it.
pub fn logfmt_pair(out: &mut String, key: &str, value: &str) {
    if !out.is_empty() {
        out.push(' ');
    }
    out.push_str(key);
    out.push('=');
    if !value.is_empty()
        && !value
            .chars()
            .any(|c| c == ' ' || c == '=' || c == '"' || c == '\\' || c.is_control())
    {
        out.push_str(value);
        return;
    }
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A request line under `fields`, or None for a comment or a short line.
pub fn parse(fields: &[String], line: &str) -> Option<Entry> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let values: Vec<&str> = line.split(' ').collect();
    if values.len() != fields.len() {
        return None;
    }
    let (mut date, mut time) = ("", "");
    let mut status = 0u16;
    let mut out = String::with_capacity(line.len() + 64);
    for (field, value) in fields.iter().zip(&values) {
        match field.as_str() {
            "date" => date = value,
            "time" => time = value,
            "sc-status" => status = value.parse().unwrap_or(0),
            _ => {}
        }
        let Some(key) = key_of(field) else { continue };
        if *value == "-" {
            continue;
        }
        let shown = if field.starts_with("cs(") {
            value.replace('+', " ")
        } else {
            (*value).to_string()
        };
        logfmt_pair(&mut out, &key, &shown);
    }
    // W3C times are UTC.
    let time_ns = crate::logs::parse_time(&format!("{date}T{time}Z")).unwrap_or(0);
    Some(Entry {
        time_ns,
        status,
        level: match status {
            500.. => "error",
            400..=499 => "warn",
            _ => "info",
        },
        line: out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "#Fields: date time s-ip cs-method cs-uri-stem cs-uri-query s-port cs-username c-ip cs(User-Agent) cs(Referer) sc-status sc-substatus sc-win32-status time-taken";

    #[test]
    fn a_request_becomes_logfmt() {
        let fields = fields_of(HEADER).unwrap();
        assert_eq!(fields.len(), 15);
        let e = parse(
            &fields,
            "2026-11-24 03:15:02 10.1.2.3 GET /api/orders id=7 443 - 10.9.8.7 Mozilla/5.0+(Windows+NT+10.0) - 500 0 0 1532\r",
        )
        .unwrap();
        assert_eq!(e.status, 500);
        assert_eq!(e.level, "error");
        assert_eq!(
            e.line,
            r#"method=GET path=/api/orders query="id=7" port=443 client_ip=10.9.8.7 user_agent="Mozilla/5.0 (Windows NT 10.0)" status=500 substatus=0 win32_status=0 duration_ms=1532"#
        );
        assert_eq!(e.time_ns, 1_795_490_102_000_000_000);
        assert!(!e.line.contains("10.1.2.3"), "the server address stays");
    }

    #[test]
    fn comments_and_odd_lines_are_skipped() {
        let fields = fields_of(HEADER).unwrap();
        assert!(parse(
            &fields,
            "#Software: Microsoft Internet Information Services 10.0"
        )
        .is_none());
        assert!(parse(&fields, "2026-11-24 03:15:02 short").is_none());
        assert!(fields_of("#Date: 2026-11-24").is_none());
    }

    #[test]
    fn unknown_fields_keep_a_tidy_name() {
        let fields = fields_of("#Fields: date time cs-method X-Forwarded-For sc-status").unwrap();
        let e = parse(&fields, "2026-11-24 00:00:00 POST 1.2.3.4 404").unwrap();
        assert_eq!(e.line, "method=POST x_forwarded_for=1.2.3.4 status=404");
        assert_eq!(e.level, "warn");
    }
}
