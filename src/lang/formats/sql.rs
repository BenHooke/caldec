//! SQL: the schema a project's migrations and `.sql` files declare.
//!
//! A small scanner rather than a grammar (a full SQL grammar would more than
//! double Caldec's size): statements are split at `;` outside comments,
//! strings, quoted names and `$$` bodies, and the DDL that defines names is
//! read from each:
//!
//! - `CREATE TABLE t (...)`: the table, and each column as `t.column`
//! - `ALTER TABLE t ADD [COLUMN] c ...` (and `RENAME COLUMN a TO c`): `t.c`
//! - `CREATE VIEW` / `MATERIALIZED VIEW`: a table-like name
//! - `CREATE INDEX name ON t`, `CREATE SEQUENCE`: plain names
//! - `CREATE FUNCTION` / `PROCEDURE` / `TRIGGER`: functions
//! - `CREATE TYPE` (`AS ENUM` is an enum), `CREATE SCHEMA`
//!
//! Schema prefixes are dropped (`public.users` is `users`), quotes removed.

use super::super::{Adapter, ImportResolver, Kind, Parsed, ProjectFiles, Symbol};
use super::{DATA_MAX_BYTES, PathResolver, cap, line_at, signature, valid_name};
use anyhow::Result;

pub struct Sql;

impl Adapter for Sql {
    fn name(&self) -> &'static str {
        "sql"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["sql"]
    }

    fn parse(&self, _path: &str, source: &[u8]) -> Result<Parsed> {
        let mut parsed = Parsed::default();
        if source.len() > DATA_MAX_BYTES * 4 {
            return Ok(parsed);
        }
        for stmt in statements(source) {
            read_statement(source, &stmt, &mut parsed.symbols);
        }
        cap(&mut parsed.symbols);
        Ok(parsed)
    }

    fn resolver<'a>(&self, files: &'a dyn ProjectFiles) -> Box<dyn ImportResolver + 'a> {
        Box::new(PathResolver::new(files))
    }

    fn export_keyword(&self) -> &'static str {
        ""
    }

    fn is_code(&self) -> bool {
        false
    }
}

/// A token: a word (keyword or name, unquoted), or one punctuation byte.
#[derive(Debug, Clone)]
struct Tok {
    text: String,
    /// The word was quoted (`"Order"`): a name, never a keyword.
    quoted: bool,
    start: usize,
    end: usize,
}

impl Tok {
    fn is(&self, kw: &str) -> bool {
        !self.quoted && self.text.eq_ignore_ascii_case(kw)
    }
}

/// One statement's tokens, and where it starts and ends in the source.
struct Stmt {
    toks: Vec<Tok>,
}

/// Splits `src` into statements of tokens, skipping comments, string
/// literals and dollar-quoted bodies.
fn statements(src: &[u8]) -> Vec<Stmt> {
    let mut out = Vec::new();
    let mut toks: Vec<Tok> = Vec::new();
    let mut i = 0;
    let n = src.len();
    while i < n {
        let c = src[i];
        match c {
            b'-' if src.get(i + 1) == Some(&b'-') => {
                while i < n && src[i] != b'\n' {
                    i += 1;
                }
            }
            b'#' => {
                // MySQL comment
                while i < n && src[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if src.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < n && !(src[i] == b'*' && src[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
            }
            b'\'' => {
                let start = i;
                i += 1;
                while i < n {
                    if src[i] == b'\'' {
                        if src.get(i + 1) == Some(&b'\'') {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    if src[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
                toks.push(Tok { text: "'".into(), quoted: false, start, end: i.min(n) });
            }
            b'"' | b'`' | b'[' => {
                let close = if c == b'[' { b']' } else { c };
                let start = i;
                i += 1;
                let s = i;
                while i < n && src[i] != close {
                    i += 1;
                }
                let name = String::from_utf8_lossy(&src[s..i.min(n)]).into_owned();
                i += 1;
                toks.push(Tok { text: name, quoted: true, start, end: i.min(n) });
            }
            b'$' => {
                // `$tag$ ... $tag$` (PostgreSQL bodies) or a `$1` parameter.
                let s = i;
                let mut j = i + 1;
                while j < n && (src[j].is_ascii_alphanumeric() || src[j] == b'_') {
                    j += 1;
                }
                if j < n && src[j] == b'$' && !src[i + 1..j].iter().all(u8::is_ascii_digit) {
                    let tag = &src[s..=j];
                    let mut k = j + 1;
                    while k + tag.len() <= n && &src[k..k + tag.len()] != tag {
                        k += 1;
                    }
                    i = (k + tag.len()).min(n);
                    toks.push(Tok { text: "$$".into(), quoted: false, start: s, end: i });
                } else {
                    i = j.max(i + 1);
                }
            }
            b';' => {
                if !toks.is_empty() {
                    out.push(Stmt { toks: std::mem::take(&mut toks) });
                }
                i += 1;
            }
            c if c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80 => {
                let s = i;
                while i < n && (src[i].is_ascii_alphanumeric() || src[i] == b'_' || src[i] >= 0x80) {
                    i += 1;
                }
                toks.push(Tok {
                    text: String::from_utf8_lossy(&src[s..i]).into_owned(),
                    quoted: false,
                    start: s,
                    end: i,
                });
            }
            c if c.is_ascii_whitespace() => i += 1,
            _ => {
                toks.push(Tok { text: (c as char).to_string(), quoted: false, start: i, end: i + 1 });
                i += 1;
            }
        }
    }
    if !toks.is_empty() {
        out.push(Stmt { toks });
    }
    out
}

/// A cursor over one statement's tokens.
struct Cur<'a> {
    toks: &'a [Tok],
    at: usize,
}

impl<'a> Cur<'a> {
    fn peek(&self) -> Option<&'a Tok> {
        self.toks.get(self.at)
    }
    fn eat(&mut self, kw: &str) -> bool {
        if self.peek().is_some_and(|t| t.is(kw)) {
            self.at += 1;
            true
        } else {
            false
        }
    }
    fn eat_all(&mut self, kws: &[&str]) -> bool {
        let save = self.at;
        if kws.iter().all(|k| self.eat(k)) {
            true
        } else {
            self.at = save;
            false
        }
    }
    /// A possibly schema-qualified name (`a.b.c`): its last part, and the
    /// index just past it.
    fn name(&mut self) -> Option<(String, &'a Tok)> {
        let mut last = self.peek().filter(|t| is_name(t))?;
        self.at += 1;
        while self.peek().is_some_and(|t| t.text == ".") {
            match self.toks.get(self.at + 1).filter(|t| is_name(t)) {
                Some(t) => {
                    last = t;
                    self.at += 2;
                }
                None => break,
            }
        }
        Some((last.text.clone(), last))
    }
}

fn is_name(t: &Tok) -> bool {
    t.quoted || t.text.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_')
}

fn read_statement(src: &[u8], stmt: &Stmt, out: &mut Vec<Symbol>) {
    let toks = &stmt.toks;
    let Some(first) = toks.first() else { return };
    let mut c = Cur { toks, at: 1 };
    let whole = (first.start, toks.last().map_or(first.end, |t| t.end));
    if first.is("CREATE") {
        c.eat_all(&["OR", "REPLACE"]);
        for kw in ["GLOBAL", "LOCAL", "TEMP", "TEMPORARY", "UNLOGGED", "UNIQUE", "MATERIALIZED", "CONSTRAINT", "RECURSIVE"] {
            c.eat(kw);
        }
        let Some(what) = c.peek() else { return };
        c.at += 1;
        let what = what.text.to_ascii_uppercase();
        if what == "INDEX" {
            c.eat("CONCURRENTLY");
        }
        c.eat_all(&["IF", "NOT", "EXISTS"]);
        let Some((name, _)) = c.name() else { return };
        if !valid_name(&name) {
            return;
        }
        let kind = match what.as_str() {
            "TABLE" | "VIEW" => Kind::Class,
            "INDEX" | "SEQUENCE" => Kind::Variable,
            "FUNCTION" | "PROCEDURE" | "TRIGGER" => Kind::Function,
            "TYPE" | "DOMAIN" => {
                if toks[c.at..].windows(2).any(|w| w[0].is("AS") && w[1].is("ENUM")) {
                    Kind::Enum
                } else {
                    Kind::TypeAlias
                }
            }
            "SCHEMA" => Kind::Namespace,
            _ => return,
        };
        let head_end = match kind {
            // The header: up to the column list or the body.
            Kind::Class if what == "TABLE" => c.peek().map_or(whole.1, |t| t.start),
            Kind::Function => toks[c.at..]
                .iter()
                .find(|t| t.is("AS") || t.is("BEGIN") || t.text == "$$" || t.is("LANGUAGE"))
                .map_or(whole.1, |t| t.start),
            _ => whole.1,
        };
        out.push(sym(src, kind, name.clone(), whole, &String::from_utf8_lossy(&src[whole.0..head_end])));
        if what == "TABLE" && c.peek().is_some_and(|t| t.text == "(") {
            columns(src, &name, &toks[c.at + 1..], out);
        }
    } else if first.is("ALTER") && c.eat("TABLE") {
        c.eat_all(&["IF", "EXISTS"]);
        c.eat("ONLY");
        let Some((table, _)) = c.name() else { return };
        // Actions, separated by top-level commas.
        for action in split_top(&toks[c.at..]) {
            let mut a = Cur { toks: action, at: 0 };
            if a.eat("ADD") {
                if a.peek().is_some_and(|t| {
                    ["CONSTRAINT", "PRIMARY", "FOREIGN", "UNIQUE", "CHECK", "INDEX", "KEY", "EXCLUDE"]
                        .iter()
                        .any(|k| t.is(k))
                }) {
                    continue;
                }
                a.eat("COLUMN");
                a.eat_all(&["IF", "NOT", "EXISTS"]);
                if let Some(col) = a.peek().filter(|t| is_name(t)) {
                    let end = action.last().map_or(col.end, |t| t.end);
                    let start = action[0].start;
                    push_column(src, &table, &col.text, (start, end), out);
                }
            } else if a.eat("RENAME") {
                a.eat("COLUMN");
                if let (Some(_), true) = (a.name(), a.eat("TO"))
                    && let Some(col) = a.peek().filter(|t| is_name(t)) {
                        push_column(src, &table, &col.text, (action[0].start, col.end), out);
                    }
            }
        }
    }
}

/// The column definitions in a `CREATE TABLE`'s list (`toks` starts just
/// inside the opening parenthesis).
fn columns(src: &[u8], table: &str, toks: &[Tok], out: &mut Vec<Symbol>) {
    // Up to the matching close.
    let mut depth = 0;
    let mut end = toks.len();
    for (i, t) in toks.iter().enumerate() {
        match t.text.as_str() {
            "(" if !t.quoted => depth += 1,
            ")" if !t.quoted => {
                if depth == 0 {
                    end = i;
                    break;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    for item in split_top(&toks[..end]) {
        let Some(first) = item.first() else { continue };
        let constraint = ["CONSTRAINT", "PRIMARY", "FOREIGN", "UNIQUE", "CHECK", "EXCLUDE", "KEY", "INDEX", "LIKE", "PERIOD"]
            .iter()
            .any(|k| first.is(k));
        if constraint || !is_name(first) {
            continue;
        }
        let last = item.last().map_or(first.end, |t| t.end);
        push_column(src, table, &first.text, (first.start, last), out);
    }
}

fn push_column(src: &[u8], table: &str, col: &str, bytes: (usize, usize), out: &mut Vec<Symbol>) {
    if valid_name(col) && valid_name(table) && !col.contains('.') {
        let text = String::from_utf8_lossy(&src[bytes.0..bytes.1]).into_owned();
        out.push(sym(src, Kind::Field, format!("{table}.{col}"), bytes, &text));
    }
}

/// `toks` split at commas outside parentheses.
fn split_top(toks: &[Tok]) -> Vec<&[Tok]> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, t) in toks.iter().enumerate() {
        if t.quoted {
            continue;
        }
        match t.text.as_str() {
            "(" => depth += 1,
            ")" => depth -= 1,
            "," if depth == 0 => {
                out.push(&toks[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < toks.len() {
        out.push(&toks[start..]);
    }
    out.into_iter().filter(|s| !s.is_empty()).collect()
}

fn sym(src: &[u8], kind: Kind, name: String, bytes: (usize, usize), sig: &str) -> Symbol {
    Symbol {
        kind,
        name,
        exported: true,
        lines: (line_at(src, bytes.0), line_at(src, bytes.1.saturating_sub(1).max(bytes.0))),
        bytes,
        signature: signature(sig),
    }
}
