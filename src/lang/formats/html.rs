//! HTML and the templates written in it (Django, Jinja, Nunjucks, Twig).
//!
//! - Elements with an `id` are variables named after it, spanning the
//!   element; forms with a `name` or `action` but no `id` are named after
//!   that. Their signature is the start tag.
//! - Template blocks (`{% block content %}` ... `{% endblock %}`) are
//!   namespaces and macros (`{% macro field(x) %}`) functions, each spanning
//!   its body.
//! - `{% extends %}`, `{% include %}`, `{% import %}` and `{% from ... import %}`
//!   with a literal name, and `<script src>` and `<link href>`, are file imports.

use super::super::{Adapter, Import, ImportResolver, Kind, Parsed, ProjectFiles, Symbol};
use super::{DATA_MAX_BYTES, PathResolver, cap, line_at, signature, symbol, text, valid_name};
use anyhow::{Context, Result};
use tree_sitter::{Node, Parser};

pub struct Html;

impl Adapter for Html {
    fn name(&self) -> &'static str {
        "html"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["html", "htm", "jinja", "jinja2", "j2", "njk", "twig"]
    }

    fn parse(&self, _path: &str, source: &[u8]) -> Result<Parsed> {
        let mut parsed = Parsed::default();
        if source.len() > DATA_MAX_BYTES {
            return Ok(parsed);
        }
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_html::LANGUAGE.into())?;
        let tree = parser.parse(source, None).context("tree-sitter returned no tree")?;
        elements(tree.root_node(), source, &mut parsed);
        template_tags(source, &mut parsed);
        parsed.symbols.sort_by_key(|s| s.bytes.0);
        parsed.imports.sort_by_key(|i| i.line);
        cap(&mut parsed.symbols);
        // Template tags confuse the HTML grammar, so its error lines would
        // mostly be noise: not reported.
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

fn elements(node: Node, src: &[u8], out: &mut Parsed) {
    for child in node.named_children(&mut node.walk()) {
        if matches!(child.kind(), "element" | "script_element" | "style_element")
            && let Some(tag) = child.named_child(0).filter(|t| matches!(t.kind(), "start_tag" | "self_closing_tag")) {
                element(child, tag, src, out);
            }
        elements(child, src, out);
    }
}

fn element(node: Node, tag: Node, src: &[u8], out: &mut Parsed) {
    let tag_name = tag
        .named_children(&mut tag.walk())
        .find(|c| c.kind() == "tag_name")
        .map(|n| text(n, src).to_ascii_lowercase())
        .unwrap_or_default();
    let attr = |want: &str| -> Option<String> {
        tag.named_children(&mut tag.walk()).filter(|c| c.kind() == "attribute").find_map(|a| {
            let name = a.named_child(0).map(|n| text(n, src))?;
            if !name.eq_ignore_ascii_case(want) {
                return None;
            }
            let value = a.named_child(1)?;
            let v = text(value, src).trim_matches(['"', '\'']).trim().to_string();
            Some(v)
        })
    };
    let line = node.start_position().row + 1;
    match tag_name.as_str() {
        "script" => {
            if let Some(src_attr) = attr("src") {
                push_import(out, line, src_attr);
            }
        }
        "link" => {
            if let Some(href) = attr("href") {
                push_import(out, line, href);
            }
        }
        _ => {}
    }
    let name = attr("id").or_else(|| {
        (tag_name == "form").then(|| attr("name").or_else(|| attr("action"))).flatten()
    });
    if let Some(name) = name.filter(|n| valid_name(n) && !n.contains("{{") && !n.contains("{%")) {
        out.symbols.push(symbol(Kind::Variable, name, node, text(tag, src)));
    }
}

fn push_import(out: &mut Parsed, line: usize, source: String) {
    if !source.is_empty() && !source.contains("{{") && !source.contains("{%") {
        out.imports.push(Import { line, source, names: Vec::new(), reexport: false, type_only: false });
    }
}

/// `{% ... %}` tags: blocks, macros and file references.
fn template_tags(src: &[u8], out: &mut Parsed) {
    let s = String::from_utf8_lossy(src);
    let mut open: Vec<(String, Kind, usize, String)> = Vec::new(); // name, kind, start byte, tag text
    let mut at = 0;
    while let Some(i) = s[at..].find("{%") {
        let start = at + i;
        let Some(j) = s[start..].find("%}") else { break };
        let end = start + j + 2;
        at = end;
        let inner = s[start + 2..end - 2].trim_matches(['-', '+', '~']).trim();
        let mut words = inner.split_whitespace();
        let Some(word) = words.next() else { continue };
        let rest: Vec<&str> = words.collect();
        match word {
            "block" | "macro" => {
                let name = rest.first().map(|n| n.split('(').next().unwrap_or("")).unwrap_or("");
                let kind = if word == "block" { Kind::Namespace } else { Kind::Function };
                open.push((name.to_string(), kind, start, inner.to_string()));
            }
            "endblock" | "endmacro" => {
                let want = if word == "endblock" { Kind::Namespace } else { Kind::Function };
                if let Some(pos) = open.iter().rposition(|o| o.1 == want) {
                    let (name, kind, begin, tag) = open.remove(pos);
                    if valid_name(&name) {
                        out.symbols.push(Symbol {
                            kind,
                            name,
                            exported: true,
                            lines: (line_at(src, begin), line_at(src, end - 1)),
                            bytes: (begin, end),
                            signature: signature(&format!("{{% {tag} %}}")),
                        });
                    }
                }
            }
            "extends" | "include" | "import" | "from" | "embed" => {
                if let Some(lit) = rest.first().and_then(|r| quoted(r)) {
                    push_import(out, line_at(src, start), lit);
                }
            }
            _ => {}
        }
    }
}

/// The content of a quoted literal, `"a.html"` or `'a.html'`.
fn quoted(word: &str) -> Option<String> {
    let q = word.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let inner = &word[1..];
    let end = inner.find(q)?;
    Some(inner[..end].to_string())
}
