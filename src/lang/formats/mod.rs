//! Adapters for the formats around the code: SQL, stylesheets, HTML
//! templates, configuration (JSON, YAML, TOML) and Markdown.
//!
//! They give the declarations an agent looks for in these files (tables and
//! columns, rules, template blocks, keys, headings) with line ranges, so the
//! files can be queried and edited like code. They have no calls; their
//! imports are file references (`{% include %}`, `@import`, links), resolved
//! as paths by [`PathResolver`].

mod css;
mod data;
mod html;
mod markdown;
mod sql;

pub use css::Css;
pub use data::Data;
pub use html::Html;
pub use markdown::Markdown;
pub use sql::Sql;

use super::{ImportResolver, Kind, ProjectFiles, Resolved, Symbol};
use tree_sitter::Node;

/// Signatures longer than this are cut with `...`.
const SIGNATURE_MAX: usize = 160;

/// Files bigger than this are data, not something to navigate: they're
/// tracked, but no symbols are taken from them.
pub(crate) const DATA_MAX_BYTES: usize = 256 * 1024;

/// At most this many symbols per file (large configs, long docs).
const SYMBOLS_MAX: usize = 500;

/// `text` on one line, whitespace collapsed, cut at [`SIGNATURE_MAX`].
fn signature(text: &str) -> String {
    let mut out = String::new();
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    if out.chars().count() > SIGNATURE_MAX {
        out = out.chars().take(SIGNATURE_MAX).collect::<String>() + "...";
    }
    out
}

/// 1-based line of byte offset `at` in `src`.
fn line_at(src: &[u8], at: usize) -> usize {
    src[..at.min(src.len())].iter().filter(|&&b| b == b'\n').count() + 1
}

fn text<'a>(node: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[node.byte_range()]).unwrap_or("")
}

/// A symbol spanning `node`, with `sig` as its signature.
fn symbol(kind: Kind, name: String, node: Node, sig: &str) -> Symbol {
    Symbol {
        kind,
        name,
        exported: true,
        lines: lines(node),
        bytes: (node.start_byte(), node.end_byte()),
        signature: signature(sig),
    }
}

/// A node's first and last line, 1-based. A node that ends at the start of
/// a line (a Markdown section, up to the next heading) ends on the one before.
fn lines(node: Node) -> (usize, usize) {
    let (start, end) = (node.start_position(), node.end_position());
    let last = if end.column == 0 && end.row > start.row { end.row } else { end.row + 1 };
    (start.row + 1, last)
}

/// A usable symbol name: no `#` (the `path#Name` separator), no path or
/// whitespace characters, not empty.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 120
        && !name.contains(|c: char| c.is_whitespace() || matches!(c, '#' | '/' | '\\' | '"' | '\''))
}

/// Keeps the first [`SYMBOLS_MAX`] symbols.
fn cap(symbols: &mut Vec<Symbol>) {
    symbols.truncate(SYMBOLS_MAX);
}

/// Resolves file references as paths: relative to the referring file, from
/// the project root for `/x`, and in each `templates/` directory above it
/// (Django and Jinja look templates up by name there). Stylesheet partials
/// (`_x.scss`) and a missing extension are tried too. Anything else (URLs,
/// files outside the project) is unresolved.
pub(crate) struct PathResolver<'a> {
    files: &'a dyn ProjectFiles,
}

impl<'a> PathResolver<'a> {
    pub(crate) fn new(files: &'a dyn ProjectFiles) -> Self {
        PathResolver { files }
    }

    fn candidates(&self, from: &str, spec: &str) -> Vec<String> {
        let dir = parent(from);
        let mut out = Vec::new();
        if let Some(abs) = spec.strip_prefix('/') {
            out.push(normalize(abs));
        } else {
            out.push(normalize(&join(dir, spec)));
            let mut d = dir.to_string();
            loop {
                out.push(normalize(&join(&join(&d, "templates"), spec)));
                if d.is_empty() {
                    break;
                }
                d = parent(&d).to_string();
            }
            out.push(normalize(spec));
        }
        // Stylesheet forms: `@use "a/b"` is `a/_b.scss`, `a/b.scss` or `a/b.css`.
        let mut more = Vec::new();
        for c in &out {
            let (d, f) = c.rsplit_once('/').map_or(("", c.as_str()), |(d, f)| (d, f));
            for ext in ["scss", "css"] {
                more.push(join(d, &format!("{f}.{ext}")));
                more.push(join(d, &format!("_{f}.{ext}")));
            }
            more.push(join(d, &format!("_{f}")));
        }
        out.extend(more);
        out
    }
}

impl ImportResolver for PathResolver<'_> {
    fn resolve(&self, from: &str, specifier: &str) -> Resolved {
        let spec = specifier.split(['?', '#']).next().unwrap_or("").trim();
        if spec.is_empty() || spec.contains("://") || spec.starts_with("//") || spec.contains(':') {
            return Resolved::Unresolved;
        }
        self.candidates(from, spec)
            .into_iter()
            .find(|c| !c.is_empty() && !c.starts_with("..") && self.files.exists(c))
            .map_or(Resolved::Unresolved, Resolved::File)
    }
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

fn join(dir: &str, rel: &str) -> String {
    if dir.is_empty() { rel.to_string() } else { format!("{dir}/{rel}") }
}

/// Resolves `.` and `..` segments; a path climbing above the root keeps a
/// leading `..`, which [`PathResolver`] rejects.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|p| *p != "..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_resolves_dots() {
        assert_eq!(normalize("a/./b/../c"), "a/c");
        assert_eq!(normalize("../x"), "../x");
        assert_eq!(normalize("a/../../x"), "../x");
    }

    #[test]
    fn signature_collapses_and_cuts() {
        assert_eq!(signature("a\n   b\tc"), "a b c");
        assert!(signature(&"x ".repeat(200)).ends_with("..."));
    }
}
