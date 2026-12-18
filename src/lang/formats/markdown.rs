//! Markdown: each heading is a namespace spanning its section, named by its
//! link anchor (`## Install the CLI` is `install-the-cli`), so an agent can
//! read one section instead of the whole document. Links to local files are
//! file imports.

use super::super::{Adapter, Import, ImportResolver, Kind, Parsed, ProjectFiles};
use super::{DATA_MAX_BYTES, PathResolver, cap, symbol, text, valid_name};
use anyhow::{Context, Result};
use tree_sitter::{Node, Parser};

pub struct Markdown;

impl Adapter for Markdown {
    fn name(&self) -> &'static str {
        "markdown"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["md", "markdown"]
    }

    fn parse(&self, _path: &str, source: &[u8]) -> Result<Parsed> {
        let mut parsed = Parsed::default();
        if source.len() > DATA_MAX_BYTES {
            return Ok(parsed);
        }
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_md::LANGUAGE.into())?;
        let tree = parser.parse(source, None).context("tree-sitter returned no tree")?;
        sections(tree.root_node(), source, &mut parsed);
        links(source, &mut parsed);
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

    fn is_prose(&self) -> bool {
        true
    }
}

fn sections(node: Node, src: &[u8], out: &mut Parsed) {
    for child in node.named_children(&mut node.walk()) {
        if child.kind() == "section"
            && let Some(h) = child
                .named_children(&mut child.walk())
                .find(|c| matches!(c.kind(), "atx_heading" | "setext_heading"))
            {
                let heading = text(h, src).lines().next().unwrap_or("").to_string();
                let title = heading.trim_start_matches('#').trim();
                let name = anchor(title);
                if valid_name(&name) {
                    out.symbols.push(symbol(Kind::Namespace, name, child, &heading));
                }
            }
        sections(child, src, out);
    }
}

/// GitHub's anchor for a heading: lower case, spaces to `-`, punctuation
/// other than `-` and `_` dropped.
pub(crate) fn anchor(title: &str) -> String {
    title
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

/// `[text](path)` links to local files (not URLs, anchors or mail).
fn links(src: &[u8], out: &mut Parsed) {
    let s = String::from_utf8_lossy(src);
    let mut in_fence = false;
    for (i, line) in s.lines().enumerate() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let mut rest = line;
        while let Some(at) = rest.find("](") {
            let after = &rest[at + 2..];
            let Some(end) = after.find(')') else { break };
            let target = after[..end].split_whitespace().next().unwrap_or("");
            rest = &after[end..];
            if target.is_empty() || target.starts_with('#') || target.contains(':') {
                continue;
            }
            out.imports.push(Import {
                line: i + 1,
                source: target.to_string(),
                names: Vec::new(),
                reexport: false,
                type_only: false,
            });
        }
    }
}
