//! The Go text/template subset Loki's `line_format` and `label_format`
//! stages use in Artemis Insight' queries: `{{.name}}`, `or`, `and`, `eq`, `ne`,
//! `not`, parentheses, string literals and `if` / `else if` / `else` /
//! `end`. Anything else is refused when the query is parsed.
//!
//! Artemis Insight' web replay index (`line_format`), its log level from HTTP
//! status (`label_format detected_level=…if and (eq …)…`) and mobile
//! queries (`{{ or .a .b }}`) were refused with 400 (2026-12-03).

use crate::query::Error;

/// Most nodes (text, actions and branches) one template holds.
const MAX_NODES: usize = 256;

#[derive(Debug)]
pub(crate) struct Template(Vec<Node>);

#[derive(Debug)]
enum Node {
    Text(String),
    Value(Expr),
    If(Vec<(Expr, Vec<Node>)>, Vec<Node>),
}

#[derive(Debug)]
enum Expr {
    Label(String),
    Text(String),
    Call(Function, Vec<Expr>),
}

#[derive(Debug, Clone, Copy)]
enum Function {
    Or,
    And,
    Eq,
    Ne,
    Not,
}

/// A value while evaluating: Go's string or bool.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    Text(String),
    Bool(bool),
}

impl Value {
    fn truthy(&self) -> bool {
        match self {
            Self::Text(text) => !text.is_empty(),
            Self::Bool(value) => *value,
        }
    }

    fn write(self, out: &mut String) {
        match self {
            Self::Text(text) => out.push_str(&text),
            Self::Bool(value) => out.push_str(if value { "true" } else { "false" }),
        }
    }
}

enum Item<'a> {
    Text(&'a str),
    Action(&'a str),
}

impl Template {
    pub(crate) fn parse(source: &str) -> Result<Self, Error> {
        let mut items = Vec::new();
        let mut rest = source;
        while let Some(open) = rest.find("{{") {
            if open > 0 {
                items.push(Item::Text(&rest[..open]));
            }
            let after = &rest[open + 2..];
            let close = after.find("}}").ok_or(Error("unclosed template action"))?;
            items.push(Item::Action(after[..close].trim()));
            rest = &after[close + 2..];
        }
        if !rest.is_empty() {
            items.push(Item::Text(rest));
        }
        if items.len() > MAX_NODES {
            return Err(Error("template too long"));
        }
        let mut items = items.into_iter().peekable();
        let (nodes, end) = parse_nodes(&mut items)?;
        if end.is_some() {
            return Err(Error("template else or end without if"));
        }
        Ok(Self(nodes))
    }

    pub(crate) fn render(&self, lookup: &dyn Fn(&str) -> Option<String>) -> String {
        let mut out = String::new();
        render(&self.0, lookup, &mut out);
        out
    }
}

/// How a block of nodes ended: `else`, `else if <expr>` or `end`.
enum Close {
    Else(Option<Expr>),
    End,
}

fn parse_nodes<'a>(
    items: &mut std::iter::Peekable<impl Iterator<Item = Item<'a>>>,
) -> Result<(Vec<Node>, Option<Close>), Error> {
    let mut nodes = Vec::new();
    while let Some(item) = items.next() {
        let action = match item {
            Item::Text(text) => {
                nodes.push(Node::Text(text.to_owned()));
                continue;
            }
            Item::Action(action) => action,
        };
        if action == "end" {
            return Ok((nodes, Some(Close::End)));
        }
        if action == "else" {
            return Ok((nodes, Some(Close::Else(None))));
        }
        if let Some(condition) = action.strip_prefix("else if ") {
            return Ok((nodes, Some(Close::Else(Some(expression(condition)?)))));
        }
        if let Some(condition) = action.strip_prefix("if ") {
            let mut branches = Vec::new();
            let mut condition = expression(condition)?;
            loop {
                let (body, close) = parse_nodes(items)?;
                match close {
                    Some(Close::Else(Some(next))) => {
                        branches.push((condition, body));
                        condition = next;
                    }
                    Some(Close::Else(None)) => {
                        branches.push((condition, body));
                        let (otherwise, close) = parse_nodes(items)?;
                        if !matches!(close, Some(Close::End)) {
                            return Err(Error("template if without end"));
                        }
                        nodes.push(Node::If(branches, otherwise));
                        break;
                    }
                    Some(Close::End) => {
                        branches.push((condition, body));
                        nodes.push(Node::If(branches, Vec::new()));
                        break;
                    }
                    None => return Err(Error("template if without end")),
                }
            }
            continue;
        }
        nodes.push(Node::Value(expression(action)?));
    }
    Ok((nodes, None))
}

#[derive(Debug, PartialEq)]
enum Token {
    Open,
    Close,
    Label(String),
    Text(String),
    Word(String),
}

fn tokens(source: &str) -> Result<Vec<Token>, Error> {
    let mut tokens = Vec::new();
    let mut chars = source.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        match ch {
            ch if ch.is_whitespace() => {}
            '(' => tokens.push(Token::Open),
            ')' => tokens.push(Token::Close),
            '"' => {
                let mut text = String::new();
                loop {
                    match chars.next() {
                        Some((_, '"')) => break,
                        Some((_, '\\')) => match chars.next() {
                            Some((_, 'n')) => text.push('\n'),
                            Some((_, 't')) => text.push('\t'),
                            Some((_, other)) => text.push(other),
                            None => return Err(Error("unterminated template string")),
                        },
                        Some((_, other)) => text.push(other),
                        None => return Err(Error("unterminated template string")),
                    }
                }
                tokens.push(Token::Text(text));
            }
            '`' => {
                let mut text = String::new();
                loop {
                    match chars.next() {
                        Some((_, '`')) => break,
                        Some((_, other)) => text.push(other),
                        None => return Err(Error("unterminated template string")),
                    }
                }
                tokens.push(Token::Text(text));
            }
            _ => {
                let mut end = at + ch.len_utf8();
                while let Some(&(next, ch)) = chars.peek() {
                    if ch.is_whitespace() || matches!(ch, '(' | ')' | '"' | '`') {
                        break;
                    }
                    end = next + ch.len_utf8();
                    chars.next();
                }
                let word = &source[at..end];
                if let Some(name) = word.strip_prefix('.') {
                    if !crate::model::valid_name(name) {
                        return Err(Error("template supports only .label fields"));
                    }
                    tokens.push(Token::Label(name.to_owned()));
                } else {
                    tokens.push(Token::Word(word.to_owned()));
                }
            }
        }
    }
    Ok(tokens)
}

fn expression(source: &str) -> Result<Expr, Error> {
    let tokens = tokens(source)?;
    let mut at = 0;
    let expr = pipeline(&tokens, &mut at)?;
    if at != tokens.len() {
        return Err(Error("unexpected template token"));
    }
    Ok(expr)
}

/// A function call or a single operand, up to a `)` or the end.
fn pipeline(tokens: &[Token], at: &mut usize) -> Result<Expr, Error> {
    match tokens.get(*at) {
        Some(Token::Word(word)) => {
            let function = match word.as_str() {
                "or" => Function::Or,
                "and" => Function::And,
                "eq" => Function::Eq,
                "ne" => Function::Ne,
                "not" => Function::Not,
                _ => return Err(Error("unsupported template function")),
            };
            *at += 1;
            let mut arguments = Vec::new();
            while !matches!(tokens.get(*at), None | Some(Token::Close)) {
                arguments.push(operand(tokens, at)?);
            }
            let arity_ok = match function {
                Function::Not => arguments.len() == 1,
                Function::Ne => arguments.len() == 2,
                Function::Eq => arguments.len() >= 2,
                Function::Or | Function::And => !arguments.is_empty(),
            };
            if !arity_ok {
                return Err(Error("wrong number of template function arguments"));
            }
            Ok(Expr::Call(function, arguments))
        }
        _ => operand(tokens, at),
    }
}

fn operand(tokens: &[Token], at: &mut usize) -> Result<Expr, Error> {
    let token = tokens.get(*at).ok_or(Error("missing template operand"))?;
    *at += 1;
    match token {
        Token::Label(name) => Ok(Expr::Label(name.clone())),
        Token::Text(text) => Ok(Expr::Text(text.clone())),
        Token::Open => {
            let inner = pipeline(tokens, at)?;
            if tokens.get(*at) != Some(&Token::Close) {
                return Err(Error("unclosed template parenthesis"));
            }
            *at += 1;
            Ok(inner)
        }
        Token::Close | Token::Word(_) => Err(Error("unexpected template token")),
    }
}

fn evaluate(expr: &Expr, lookup: &dyn Fn(&str) -> Option<String>) -> Value {
    match expr {
        Expr::Label(name) => Value::Text(lookup(name).unwrap_or_default()),
        Expr::Text(text) => Value::Text(text.clone()),
        Expr::Call(function, arguments) => {
            let mut values = arguments.iter().map(|argument| evaluate(argument, lookup));
            match function {
                Function::Or => {
                    let mut last = Value::Text(String::new());
                    for value in values {
                        if value.truthy() {
                            return value;
                        }
                        last = value;
                    }
                    last
                }
                Function::And => {
                    let mut last = Value::Bool(true);
                    for value in values {
                        if !value.truthy() {
                            return value;
                        }
                        last = value;
                    }
                    last
                }
                Function::Eq => {
                    let first = values.next().expect("checked arity");
                    Value::Bool(values.any(|value| value == first))
                }
                Function::Ne => {
                    let first = values.next().expect("checked arity");
                    Value::Bool(values.next() != Some(first))
                }
                Function::Not => Value::Bool(!values.next().expect("checked arity").truthy()),
            }
        }
    }
}

fn render(nodes: &[Node], lookup: &dyn Fn(&str) -> Option<String>, out: &mut String) {
    for node in nodes {
        match node {
            Node::Text(text) => out.push_str(text),
            Node::Value(expr) => evaluate(expr, lookup).write(out),
            Node::If(branches, otherwise) => {
                let chosen = branches
                    .iter()
                    .find(|(condition, _)| evaluate(condition, lookup).truthy())
                    .map_or(otherwise, |(_, body)| body);
                render(chosen, lookup, out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(template: &str, labels: &[(&str, &str)]) -> String {
        let lookup = |name: &str| {
            labels
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
        };
        Template::parse(template).unwrap().render(&lookup)
    }

    #[test]
    fn renders_console_templates() {
        let level = r#"{{ if and (eq .status_class "5") (eq .detected_level "" "unknown" "trace" "debug" "info" "notice" "warn" "warning") }}error{{ else if and (eq .status_class "4") (eq .detected_level "" "unknown" "trace" "debug" "info" "notice") }}warn{{ else }}{{ .detected_level }}{{ end }}"#;
        assert_eq!(
            run(level, &[("status_class", "5"), ("detected_level", "info")]),
            "error"
        );
        assert_eq!(run(level, &[("status_class", "4")]), "warn");
        assert_eq!(
            run(level, &[("status_class", "4"), ("detected_level", "warn")]),
            "warn"
        );
        assert_eq!(
            run(level, &[("status_class", "5"), ("detected_level", "error")]),
            "error"
        );
        assert_eq!(
            run(level, &[("status_class", "2"), ("detected_level", "debug")]),
            "debug"
        );
        assert_eq!(run("{{ or .a .custom_a }}", &[("custom_a", "x")]), "x");
        assert_eq!(
            run("{{ or .a .custom_a }}", &[("a", "y"), ("custom_a", "x")]),
            "y"
        );
        assert_eq!(
            run("{{.seq}} {{ .page }}", &[("seq", "3"), ("page", "/a b")]),
            "3 /a b"
        );
        assert_eq!(run("{{ if not .a }}none{{ end }}", &[]), "none");
        for refused in [
            "{{ .a | upper }}",
            "{{ if .a }}x",
            "{{ end }}",
            "{{ printf \"%s\" .a }}",
            "{{ .a",
        ] {
            assert!(Template::parse(refused).is_err(), "{refused}");
        }
    }
}
