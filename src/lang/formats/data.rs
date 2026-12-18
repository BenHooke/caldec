//! Configuration: JSON, YAML and TOML.
//!
//! Keys two levels deep, the way they're looked up: a top-level key is a
//! namespace when it holds more keys (`scripts`, `services`, `[package]`)
//! and a variable otherwise; the keys inside are its members
//! (`scripts.build`, `services.db`, `package.version`). Each spans its value.
//! TOML tables keep their dotted name (`[tool.ruff]` is `tool.ruff`).
//!
//! Lockfiles and data files (anything over [`DATA_MAX_BYTES`]) are tracked
//! but give no symbols.

use super::super::{Adapter, ImportResolver, Kind, Parsed, ProjectFiles};
use super::{DATA_MAX_BYTES, PathResolver, cap, symbol, text, valid_name};
use anyhow::{Context, Result};
use tree_sitter::{Node, Parser};

pub struct Data;

/// Generated files that are only ever read by tools.
const SKIPPED: &[&str] = &["package-lock.json", "npm-shrinkwrap.json", "pnpm-lock.yaml", "composer.lock"];

impl Adapter for Data {
    fn name(&self) -> &'static str {
        "config"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["json", "jsonc", "yaml", "yml", "toml"]
    }

    fn parse(&self, path: &str, source: &[u8]) -> Result<Parsed> {
        let mut parsed = Parsed::default();
        let file = path.rsplit('/').next().unwrap_or(path);
        if source.len() > DATA_MAX_BYTES || SKIPPED.contains(&file) {
            return Ok(parsed);
        }
        let ext = file.rsplit('.').next().unwrap_or("");
        let mut parser = Parser::new();
        let lang = match ext {
            "yaml" | "yml" => tree_sitter_yaml::LANGUAGE.into(),
            "toml" => tree_sitter_toml_ng::LANGUAGE.into(),
            _ => tree_sitter_json::LANGUAGE.into(),
        };
        parser.set_language(&lang)?;
        let tree = parser.parse(source, None).context("tree-sitter returned no tree")?;
        let root = tree.root_node();
        match ext {
            "yaml" | "yml" => yaml(root, source, &mut parsed),
            "toml" => toml(root, source, &mut parsed),
            _ => json(root, source, &mut parsed),
        }
        cap(&mut parsed.symbols);
        // Not reported: config files are often JSON with comments and
        // trailing commas, which tools accept and the grammar doesn't.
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

/// The first line of `node`'s text: `"build": "tsc"`, `services:`.
fn first_line(node: Node, src: &[u8]) -> String {
    text(node, src).lines().next().unwrap_or("").to_string()
}

fn push(out: &mut Parsed, kind: Kind, name: String, node: Node, src: &[u8]) {
    if name.split('.').all(valid_name) {
        out.symbols.push(symbol(kind, name, node, &first_line(node, src)));
    }
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches(['"', '\'']).to_string()
}

// ---------------------------------------------------------------- JSON

fn json(root: Node, src: &[u8], out: &mut Parsed) {
    let Some(obj) = root.named_children(&mut root.walk()).find(|c| c.kind() == "object") else {
        return;
    };
    for (key, value, pair) in json_pairs(obj, src) {
        let holds = value.is_some_and(|v| v.kind() == "object");
        push(out, if holds { Kind::Namespace } else { Kind::Variable }, key.clone(), pair, src);
        if let Some(v) = value.filter(|v| v.kind() == "object") {
            for (sub, _, p) in json_pairs(v, src) {
                push(out, Kind::Field, format!("{key}.{sub}"), p, src);
            }
        }
    }
}

fn json_pairs<'a>(obj: Node<'a>, src: &[u8]) -> Vec<(String, Option<Node<'a>>, Node<'a>)> {
    obj.named_children(&mut obj.walk())
        .filter(|c| c.kind() == "pair")
        .filter_map(|p| {
            let key = p.child_by_field_name("key")?;
            Some((unquote(text(key, src)), p.child_by_field_name("value"), p))
        })
        .collect()
}

// ---------------------------------------------------------------- YAML

fn yaml(root: Node, src: &[u8], out: &mut Parsed) {
    // Every document's top mapping (Kubernetes files hold several).
    let mut docs = Vec::new();
    collect(root, "document", &mut docs, 2);
    for doc in docs {
        let Some(map) = yaml_mapping(doc) else { continue };
        for (key, value, pair) in yaml_pairs(map, src) {
            let sub = value.and_then(yaml_mapping);
            push(out, if sub.is_some() { Kind::Namespace } else { Kind::Variable }, key.clone(), pair, src);
            if let Some(m) = sub {
                for (k, _, p) in yaml_pairs(m, src) {
                    push(out, Kind::Field, format!("{key}.{k}"), p, src);
                }
            }
        }
    }
}

/// The block mapping directly under `node` (through `block_node` wrappers).
fn yaml_mapping(node: Node) -> Option<Node> {
    let mut n = node;
    for _ in 0..3 {
        if n.kind() == "block_mapping" {
            return Some(n);
        }
        n = n.named_children(&mut n.walk()).find(|c| matches!(c.kind(), "block_node" | "block_mapping"))?;
    }
    (n.kind() == "block_mapping").then_some(n)
}

fn yaml_pairs<'a>(map: Node<'a>, src: &[u8]) -> Vec<(String, Option<Node<'a>>, Node<'a>)> {
    map.named_children(&mut map.walk())
        .filter(|c| c.kind() == "block_mapping_pair")
        .filter_map(|p| {
            let key = p.child_by_field_name("key")?;
            Some((unquote(text(key, src)), p.child_by_field_name("value"), p))
        })
        .collect()
}

// ---------------------------------------------------------------- TOML

fn toml(root: Node, src: &[u8], out: &mut Parsed) {
    for child in root.named_children(&mut root.walk()) {
        match child.kind() {
            "pair" => {
                if let Some(k) = toml_key(child, src) {
                    push(out, Kind::Variable, k, child, src);
                }
            }
            "table" | "table_array_element" => {
                let Some(name) = toml_key(child, src) else { continue };
                push(out, Kind::Namespace, name.clone(), child, src);
                for pair in child.named_children(&mut child.walk()).filter(|c| c.kind() == "pair") {
                    if let Some(k) = toml_key(pair, src) {
                        push(out, Kind::Field, format!("{name}.{k}"), pair, src);
                    }
                }
            }
            _ => {}
        }
    }
}

/// The key of a pair or table: `name`, `"quoted"`, `a.b`.
fn toml_key(node: Node, src: &[u8]) -> Option<String> {
    let key = node
        .named_children(&mut node.walk())
        .find(|c| matches!(c.kind(), "bare_key" | "quoted_key" | "dotted_key"))?;
    Some(
        text(key, src)
            .split('.')
            .map(unquote)
            .collect::<Vec<_>>()
            .join("."),
    )
}

fn collect<'a>(node: Node<'a>, kind: &str, out: &mut Vec<Node<'a>>, depth: usize) {
    for c in node.named_children(&mut node.walk()) {
        if c.kind() == kind {
            out.push(c);
        } else if depth > 0 {
            collect(c, kind, out, depth - 1);
        }
    }
}
