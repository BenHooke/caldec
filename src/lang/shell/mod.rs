//! Bash / shell scripts.
//!
//! Functions and top-level variables are symbols; every one is visible to a
//! script that sources the file, so all count as exported. `source f` and
//! `. f` import every name of `f` (a glob). A command whose name is a
//! function is a call to it.

use super::{Adapter, Call, Import, ImportName, ImportResolver, Kind, Parsed, ProjectFiles, Resolved, Symbol};
use anyhow::{Context, Result};
use std::collections::HashSet;
use tree_sitter::{Node, Parser};

const SIGNATURE_MAX: usize = 200;

pub struct Shell;

impl Adapter for Shell {
    fn name(&self) -> &'static str {
        "shell"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["sh", "bash"]
    }

    fn parse(&self, _path: &str, source: &[u8]) -> Result<Parsed> {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_bash::LANGUAGE.into())?;
        let tree = parser.parse(source, None).context("tree-sitter returned no tree")?;
        let root = tree.root_node();
        let mut ex = Extractor { src: source, symbols: Vec::new(), imports: Vec::new(), bodies: Vec::new() };
        for node in root.named_children(&mut root.walk()) {
            ex.top_level(node);
        }
        let calls = ex.calls(root);
        Ok(Parsed {
            symbols: ex.symbols,
            imports: ex.imports,
            calls,
            error_lines: super::error_lines(root),
            ..Parsed::default()
        })
    }

    fn resolver<'a>(&self, files: &'a dyn ProjectFiles) -> Box<dyn ImportResolver + 'a> {
        Box::new(ShellResolver { files })
    }

    fn export_keyword(&self) -> &'static str {
        ""
    }
}

struct Extractor<'s> {
    src: &'s [u8],
    symbols: Vec<Symbol>,
    imports: Vec<Import>,
    /// Function bodies, for attributing calls: `(start, end, name)`.
    bodies: Vec<(usize, usize, String)>,
}

impl Extractor<'_> {
    fn top_level(&mut self, node: Node) {
        match node.kind() {
            "function_definition" => {
                let Some(name) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name);
                let body = node.child_by_field_name("body");
                let end = body.map_or(node.end_byte(), |b| b.start_byte());
                if let Some(b) = body {
                    self.bodies.push((b.start_byte(), b.end_byte(), name.clone()));
                }
                let sig = self.slice(node.start_byte(), end);
                self.push(node, Kind::Function, name, sig);
            }
            "variable_assignment" => self.variable(node, node),
            // `export A=1`, `readonly B=2`, `declare -r C=3`
            "declaration_command" => {
                for child in node.named_children(&mut node.walk()) {
                    if child.kind() == "variable_assignment" {
                        self.variable(node, child);
                    }
                }
            }
            "command" => self.source(node),
            // `if`, `&&` chains and the like may still source files.
            "list" | "if_statement" | "redirected_statement" => {
                for child in node.named_children(&mut node.walk()) {
                    if matches!(child.kind(), "command" | "list") {
                        self.top_level(child);
                    }
                }
            }
            _ => {}
        }
    }

    fn variable(&mut self, stmt: Node, assignment: Node) {
        let Some(name) = assignment.child_by_field_name("name") else {
            return;
        };
        let name = self.text(name);
        if self.symbols.iter().any(|s| s.name == name) {
            return; // reassigned: the first definition is the one to show
        }
        let sig = self.slice(stmt.start_byte(), assignment.child_by_field_name("value").map_or(assignment.end_byte(), |v| v.start_byte()));
        self.push(stmt, Kind::Variable, name, sig);
    }

    /// `source lib.sh` / `. "$DIR/lib.sh"`: an import of every name.
    fn source(&mut self, cmd: Node) {
        let Some(name) = cmd.child_by_field_name("name") else {
            return;
        };
        if !matches!(self.text(name).as_str(), "source" | ".") {
            return;
        }
        let Some(arg) = cmd.child_by_field_name("argument") else {
            return;
        };
        let Some(path) = sourced_path(&self.text(arg)) else {
            return;
        };
        self.imports.push(Import {
            line: cmd.start_position().row + 1,
            source: path,
            names: vec![ImportName { imported: "*".into(), local: "*".into() }],
            reexport: false,
            type_only: false,
        });
    }

    /// Every command named like a word: a call, attributed to its function.
    fn calls(&self, root: Node) -> Vec<Call> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if node.kind() == "command"
                && let Some(name) = node.child_by_field_name("name")
            {
                let callee = self.text(name);
                if !callee.is_empty() && callee.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ':' | '.')) && callee != "." {
                    let byte = node.start_byte();
                    let caller = self
                        .bodies
                        .iter()
                        .filter(|(s, e, _)| *s <= byte && byte < *e)
                        .min_by_key(|(s, e, _)| e - s)
                        .map(|(_, _, n)| n.clone());
                    let line = node.start_position().row + 1;
                    if seen.insert((caller.clone(), callee.clone(), line)) {
                        out.push(Call { line, caller, callee });
                    }
                }
            }
            for i in (0..node.child_count()).rev() {
                if let Some(child) = node.child(i) {
                    stack.push(child);
                }
            }
        }
        out
    }

    fn push(&mut self, node: Node, kind: Kind, name: String, signature: String) {
        self.symbols.push(Symbol {
            kind,
            name,
            exported: true,
            lines: (node.start_position().row + 1, node.end_position().row + 1),
            bytes: (node.start_byte(), node.end_byte()),
            signature: truncate(signature),
        });
    }

    fn text(&self, node: Node) -> String {
        String::from_utf8_lossy(&self.src[node.start_byte()..node.end_byte()]).into_owned()
    }

    fn slice(&self, start: usize, end: usize) -> String {
        let raw = String::from_utf8_lossy(&self.src[start..end]);
        raw.split_whitespace().collect::<Vec<_>>().join(" ").trim_end_matches(['=', ' ']).to_string()
    }
}

/// The file a `source` argument names, as a relative path: quotes removed,
/// and a leading directory variable (`$DIR/`, `${BASH_SOURCE%/*}/`,
/// `$(dirname "$0")/`) read as the script's own directory. `None` when the
/// path is built some other way.
fn sourced_path(arg: &str) -> Option<String> {
    let unquoted: String = arg.chars().filter(|c| !matches!(c, '"' | '\'')).collect();
    let path = if unquoted.starts_with('$') {
        let close = if unquoted.starts_with("$(") {
            unquoted.find(")/")? + 1
        } else if unquoted.starts_with("${") {
            unquoted.find("}/")? + 1
        } else {
            unquoted.find('/')?
        };
        format!("./{}", &unquoted[close + 1..])
    } else {
        unquoted
    };
    (!path.contains('$') && !path.is_empty() && !path.starts_with('/')).then_some(path)
}

struct ShellResolver<'a> {
    files: &'a dyn ProjectFiles,
}

impl ImportResolver for ShellResolver<'_> {
    /// Relative to the sourcing script, then to the project root (scripts
    /// are often run from there).
    fn resolve(&self, from: &str, specifier: &str) -> Resolved {
        let dir = from.rfind('/').map_or("", |i| &from[..i]);
        for base in [dir, ""] {
            if let Some(path) = normalize(base, specifier)
                && self.files.exists(&path)
            {
                return Resolved::File(path);
            }
        }
        Resolved::Unresolved
    }
}

fn normalize(dir: &str, spec: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for part in spec.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

fn truncate(mut s: String) -> String {
    if s.len() > SIGNATURE_MAX {
        let mut cut = SIGNATURE_MAX;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push_str("...");
    }
    s
}
