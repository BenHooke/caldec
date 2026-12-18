//! Stylesheets: CSS and SCSS.
//!
//! - Each rule is named after the class or id it styles: the rightmost one in
//!   each of its selectors (`.card .btn:hover` is `btn`). A rule with several
//!   selectors is listed under each name; its signature is the selector text.
//!   Rules inside `@media`, `@supports` and SCSS nesting count too.
//! - Custom properties (`--accent: red`) and SCSS variables (`$gap: 4px`) are
//!   variables named without their sigil; `@keyframes`, SCSS mixins and
//!   functions are functions.
//! - `@import`, `@use` and `@forward` are file imports.

use super::super::{Adapter, Import, ImportResolver, Kind, Parsed, ProjectFiles};
use super::{DATA_MAX_BYTES, PathResolver, cap, symbol, text, valid_name};
use anyhow::{Context, Result};
use std::collections::BTreeSet;
use tree_sitter::{Node, Parser};

pub struct Css;

impl Adapter for Css {
    fn name(&self) -> &'static str {
        "css"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["css", "scss"]
    }

    fn parse(&self, path: &str, source: &[u8]) -> Result<Parsed> {
        let mut parsed = Parsed::default();
        if source.len() > DATA_MAX_BYTES || path.ends_with(".min.css") {
            return Ok(parsed);
        }
        let mut parser = Parser::new();
        if path.ends_with(".scss") {
            parser.set_language(&tree_sitter_scss::language())?;
        } else {
            parser.set_language(&tree_sitter_css::LANGUAGE.into())?;
        }
        let tree = parser.parse(source, None).context("tree-sitter returned no tree")?;
        let root = tree.root_node();
        walk(root, source, &mut parsed);
        cap(&mut parsed.symbols);
        // Not reported: newer CSS (nesting, `@layer`, vendor hacks) trips the
        // grammar in files that browsers read fine.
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

fn walk(node: Node, src: &[u8], out: &mut Parsed) {
    for child in node.named_children(&mut node.walk()) {
        match child.kind() {
            "rule_set" => {
                rule(child, src, out);
                // Nested rules (SCSS) and declarations inside.
                if let Some(block) = child.child_by_field_name("block").or_else(|| last_named(child, "block")) {
                    walk(block, src, out);
                }
            }
            "declaration" => declaration(child, src, out),
            "keyframes_statement" => {
                if let Some(name) = first_named(child, "keyframes_name") {
                    let n = text(name, src).to_string();
                    if valid_name(&n) {
                        out.symbols.push(symbol(Kind::Function, n, child, &head(child, src)));
                    }
                }
            }
            "mixin_statement" | "function_statement" => {
                let name = child
                    .child_by_field_name("name")
                    .or_else(|| first_named(child, "identifier"))
                    .map(|n| text(n, src).to_string());
                if let Some(n) = name.filter(|n| valid_name(n)) {
                    out.symbols.push(symbol(Kind::Function, n, child, &head(child, src)));
                }
            }
            "import_statement" | "use_statement" | "forward_statement" => import(child, src, out),
            _ => walk(child, src, out),
        }
    }
}

/// A name of a pseudo-class rather than a class: `:root`, or the `.b` of
/// `.a:not(.b)`, which the rule doesn't style.
fn in_pseudo(n: Node, selector: Node) -> bool {
    if n.kind() == "class_name" && n.parent().is_some_and(|p| p.kind() == "pseudo_class_selector") {
        return true;
    }
    let mut at = n.parent();
    while let Some(p) = at {
        if p.kind() == "arguments" {
            return true;
        }
        if p.id() == selector.id() {
            break;
        }
        at = p.parent();
    }
    false
}

fn rule(node: Node, src: &[u8], out: &mut Parsed) {
    let Some(selectors) = first_named(node, "selectors") else { return };
    let mut names = BTreeSet::new();
    for sel in selectors.named_children(&mut selectors.walk()) {
        let mut last = None;
        visit(sel, &mut |n| {
            if matches!(n.kind(), "class_name" | "id_name" | "placeholder") && !in_pseudo(n, sel) {
                last = Some(text(n, src).trim_start_matches('%').to_string());
            }
        });
        if let Some(name) = last.filter(|n| valid_name(n)) {
            names.insert(name);
        }
    }
    let sig = text(selectors, src);
    for name in names {
        out.symbols.push(symbol(Kind::Rule, name, node, sig));
    }
}

fn declaration(node: Node, src: &[u8], out: &mut Parsed) {
    let Some(prop) = first_named(node, "property_name").or_else(|| first_named(node, "variable")) else {
        return;
    };
    let p = text(prop, src);
    let name = if let Some(n) = p.strip_prefix("--") {
        n
    } else if let Some(n) = p.strip_prefix('$') {
        n
    } else {
        return;
    };
    if valid_name(name) {
        out.symbols.push(symbol(Kind::Variable, name.to_string(), node, text(node, src)));
    }
}

fn import(node: Node, src: &[u8], out: &mut Parsed) {
    let mut found = None;
    visit(node, &mut |n| {
        if found.is_none() && matches!(n.kind(), "string_value" | "string_content" | "plain_value") {
            found = Some(text(n, src).trim_matches(['"', '\'']).to_string());
        }
    });
    if let Some(source) = found.filter(|s| !s.is_empty()) {
        out.imports.push(Import {
            line: node.start_position().row + 1,
            source,
            names: Vec::new(),
            reexport: false,
            type_only: false,
        });
    }
}

/// The statement up to its block.
fn head(node: Node, src: &[u8]) -> String {
    let end = last_named(node, "block").map_or(node.end_byte(), |b| b.start_byte());
    String::from_utf8_lossy(&src[node.start_byte()..end]).into_owned()
}

fn first_named<'a>(node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    node.named_children(&mut node.walk()).find(|c| c.kind() == kind)
}

fn last_named<'a>(node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    node.named_children(&mut node.walk()).filter(|c| c.kind() == kind).last()
}

fn visit<'a>(node: Node<'a>, f: &mut impl FnMut(Node<'a>)) {
    f(node);
    for c in node.named_children(&mut node.walk()) {
        visit(c, f);
    }
}
