//! Language adapters: turn a source file into symbols and raw facts
//! (imports, call sites) that the graph is later resolved from.
//!
//! Each language lives in its own module and implements [`Adapter`].
//! Everything outside this module is language-independent.

use anyhow::Result;
use std::collections::HashMap;
use std::path::Path;
use tree_sitter::Node;

pub mod c;
pub mod csharp;
pub mod formats;
pub mod java;
pub mod python;
pub mod rust;
pub mod shell;
pub mod typescript;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Function,
    Class,
    Interface,
    TypeAlias,
    Enum,
    Variable,
    Namespace,
    Method,
    Field,
    /// A stylesheet rule, named after the class or id it styles.
    Rule,
}

impl Kind {
    const ALL: [Kind; 10] = [
        Kind::Function,
        Kind::Class,
        Kind::Interface,
        Kind::TypeAlias,
        Kind::Enum,
        Kind::Variable,
        Kind::Namespace,
        Kind::Method,
        Kind::Field,
        Kind::Rule,
    ];

    /// Short, stable code used in the on-disk index.
    pub fn code(self) -> &'static str {
        match self {
            Kind::Function => "fn",
            Kind::Class => "class",
            Kind::Interface => "iface",
            Kind::TypeAlias => "type",
            Kind::Enum => "enum",
            Kind::Variable => "var",
            Kind::Namespace => "ns",
            Kind::Method => "method",
            Kind::Field => "field",
            Kind::Rule => "rule",
        }
    }

    pub fn from_code(code: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.code() == code)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub kind: Kind,
    /// Members are qualified with their container: `Class.method`.
    pub name: String,
    pub exported: bool,
    /// 1-based, inclusive.
    pub lines: (usize, usize),
    /// Byte offsets into the source, end exclusive.
    pub bytes: (usize, usize),
    /// Declaration header without the body, whitespace collapsed.
    pub signature: String,
}

/// One name brought in by an import or re-export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportName {
    /// Name in the source module. `default` for default imports, `*` for
    /// namespace imports and `export * from`.
    pub imported: String,
    /// Name it is bound to here (for re-exports: the name it is exported as).
    pub local: String,
}

/// An import or re-export statement, unresolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    pub line: usize,
    /// Module specifier exactly as written, e.g. `./user` or `@nestjs/common`.
    pub source: String,
    /// Empty for side-effect imports (`import './x.css'`).
    pub names: Vec<ImportName>,
    /// `export ... from`: re-exports instead of binding locally.
    pub reexport: bool,
    /// `import type` / `export type`.
    pub type_only: bool,
}

/// A call site, unresolved. Deduplicated per (caller, callee); `line` is the first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub line: usize,
    /// Enclosing symbol name, or `None` for module-level code.
    pub caller: Option<String>,
    /// Callee as a dotted path: `foo`, `ns.foo`, `this.m`, `this.a.b`,
    /// prefixed with `new ` for constructor calls. At most three parts.
    /// Languages with module paths may instead give a `::` path of any
    /// length (`Type::new`, `crate::a::f`), resolved through
    /// [`ImportResolver::module`].
    pub callee: String,
}

/// `export { local as exported }` without `from` (also `export { a }`, where
/// both are `a`). `local` may be a symbol or an imported binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportAlias {
    pub local: String,
    pub exported: String,
}

/// The declared type of a class member, used to resolve `this.member.method()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberType {
    /// Qualified member, `Class.member`.
    pub member: String,
    /// Type name as written (`UsersService`), generic arguments dropped.
    pub type_name: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    pub symbols: Vec<Symbol>,
    pub imports: Vec<Import>,
    pub calls: Vec<Call>,
    pub export_aliases: Vec<ExportAlias>,
    pub member_types: Vec<MemberType>,
    /// Name of the module's default export: a symbol or an imported binding.
    pub default_export: Option<String>,
    /// 1-based lines where Tree-sitter found syntax errors and recovered.
    /// Non-empty means symbols may be incomplete. Not persisted.
    pub error_lines: Vec<usize>,
}

/// What resolving *other* files reads from a file's facts: its symbols
/// (names, kinds, exports, signatures for base classes), imports and
/// re-exports, export aliases, member types and default export. Not line
/// numbers, byte offsets or calls. Two parses with the same interface resolve
/// every dependent identically, so an edit that keeps it (a changed function
/// body) only needs the edited file itself re-resolved.
#[derive(Debug, PartialEq, Eq)]
pub struct Interface<'a> {
    symbols: Vec<(&'a str, Kind, bool, &'a str)>,
    imports: Vec<(&'a str, &'a [ImportName], bool, bool)>,
    export_aliases: &'a [ExportAlias],
    member_types: &'a [MemberType],
    default_export: Option<&'a str>,
}

impl Parsed {
    pub fn interface(&self) -> Interface<'_> {
        Interface {
            symbols: self
                .symbols
                .iter()
                .map(|s| (s.name.as_str(), s.kind, s.exported, s.signature.as_str()))
                .collect(),
            imports: self
                .imports
                .iter()
                .map(|i| {
                    (
                        i.source.as_str(),
                        i.names.as_slice(),
                        i.reexport,
                        i.type_only,
                    )
                })
                .collect(),
            export_aliases: &self.export_aliases,
            member_types: &self.member_types,
            default_export: self.default_export.as_deref(),
        }
    }
}

/// Where an import specifier points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// A tracked file in this project (project-relative path).
    File(String),
    /// Several tracked files that make up one module: a Java package or a
    /// C# namespace. Only a glob (`*`) or names found in one of them import
    /// from it, and only the files actually used get import edges.
    Files(Vec<String>),
    /// An external package, by package name (`react`, `@nestjs/common`).
    Package(String),
    /// Couldn't be resolved: missing file, path alias, outside the project.
    Unresolved,
}

/// Read-only access to the project's tracked files, for import resolution.
/// Only tracked files exist and can be read, which keeps resolvers inside the
/// project boundary.
pub trait ProjectFiles {
    fn exists(&self, path: &str) -> bool;
    fn read(&self, path: &str) -> Option<String>;
    /// Tracked files called `file_name` (e.g. every `package.json`), sorted.
    /// A change to such a file must be a config change (`is_config_file`),
    /// since what this returns isn't recorded as a dependency.
    fn named(&self, _file_name: &str) -> Vec<String> {
        Vec::new()
    }
    /// True if some tracked file lives under `dir` (Python's namespace
    /// packages are directories without an `__init__.py`).
    fn is_dir(&self, _dir: &str) -> bool {
        false
    }
    /// Tracked files directly in `dir` (not in its subdirectories), sorted.
    /// Recorded as a dependency on the directory: adding or removing a file
    /// in it re-resolves the caller.
    fn files_in(&self, _dir: &str) -> Vec<String> {
        Vec::new()
    }
    /// Directories whose last component is `name`, sorted. Like `named`,
    /// not recorded as a dependency.
    fn dirs_named(&self, _name: &str) -> Vec<String> {
        Vec::new()
    }
}

/// Resolves import specifiers for one language during one graph build.
/// May cache configuration (e.g. tsconfig) between calls.
pub trait ImportResolver {
    /// Resolve `specifier` as written in `from` (project-relative).
    fn resolve(&self, from: &str, specifier: &str) -> Resolved;
    /// Problems found along the way (e.g. an unreadable config file).
    fn warnings(&self) -> Vec<String> {
        Vec::new()
    }
    /// The file of the module at `path` (every segment a module), as seen
    /// from `from`, for languages with module paths (Rust's `crate::a::b`).
    fn module(&self, _from: &str, _path: &[&str]) -> Option<String> {
        None
    }
}

pub trait Adapter {
    fn name(&self) -> &'static str;
    /// File extensions handled, without the dot.
    fn extensions(&self) -> &'static [&'static str];
    /// `path` is project-relative; adapters may use it to pick a dialect.
    fn parse(&self, path: &str, source: &[u8]) -> Result<Parsed>;
    /// True for configuration files that change how imports resolve
    /// (e.g. `tsconfig.json`). Adding or removing one forces a full graph rebuild.
    fn is_config_file(&self, _path: &str) -> bool {
        false
    }
    /// A resolver for this language over `files`. Create one per graph build.
    fn resolver<'a>(&self, files: &'a dyn ProjectFiles) -> Box<dyn ImportResolver + 'a>;
    /// Shown before exported symbols in views, when the signature doesn't
    /// already say it (TypeScript signatures leave out `export`).
    fn export_keyword(&self) -> &'static str {
        "export "
    }
    /// Prose (documentation): its sections are indexed, but a word search
    /// lists it with the files that only mention the word, not as source.
    fn is_prose(&self) -> bool {
        false
    }
    /// A programming language: its symbols are used through imports and
    /// calls. The formats around code (SQL, templates, stylesheets, config,
    /// docs) aren't: theirs are used by being mentioned.
    fn is_code(&self) -> bool {
        true
    }
}

static ADAPTERS: &[&(dyn Adapter + Sync)] = &[
    &typescript::TypeScript,
    &typescript::JavaScript,
    &rust::Rust,
    &python::Python,
    &shell::Shell,
    &java::Java,
    &c::C,
    &csharp::CSharp,
    &formats::Sql,
    &formats::Css,
    &formats::Html,
    &formats::Data,
    &formats::Markdown,
];

/// The adapter for `path`, if any language handles it.
pub fn adapter_for(path: &str) -> Option<&'static dyn Adapter> {
    // Agent settings and instructions (Caldec's own among them), not the project.
    if path.starts_with(".claude/") {
        return None;
    }
    let ext = Path::new(path).extension()?.to_str()?;
    let adapter = ADAPTERS.iter().find(|a| a.extensions().contains(&ext)).map(|a| *a as &dyn Adapter)?;
    // In hidden directories, the formats around code are tools' own state
    // (`.sqlx/` query caches, `.next/` builds), except CI and editor setup.
    if !adapter.is_code() && in_hidden_dir(path) {
        return None;
    }
    Some(adapter)
}

/// Whether a mention of a name in `path` can be a use of it: not docs,
/// tools' own state (`.sqlx/`, `.next/`), lock files or minified code.
pub fn may_use_names(path: &str) -> bool {
    let file = path.rsplit('/').next().unwrap_or(path);
    !is_prose(path)
        && !in_hidden_dir(path)
        && !file.contains(".min.")
        && !file.ends_with(".lock")
        && !file.contains("-lock.")
        && !file.contains("shrinkwrap")
}

/// Hidden directories whose files are the project's own setup.
const SETUP_DIRS: &[&str] = &[".github", ".gitlab", ".circleci", ".devcontainer", ".husky", ".storybook"];

fn in_hidden_dir(path: &str) -> bool {
    let mut dirs = path.split('/').collect::<Vec<_>>();
    dirs.pop();
    dirs.iter().any(|d| d.starts_with('.') && *d != "." && *d != ".." && !SETUP_DIRS.contains(d))
}

/// Sorted, deduplicated 1-based lines of every syntax error under `root`.
pub fn error_lines(root: Node) -> Vec<usize> {
    fn visit(node: Node, out: &mut Vec<usize>) {
        if node.is_error() || node.is_missing() {
            out.push(node.start_position().row + 1);
            return;
        }
        for child in node.children(&mut node.walk()) {
            if child.has_error() {
                visit(child, out);
            }
        }
    }
    let mut out = Vec::new();
    if root.has_error() {
        visit(root, &mut out);
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// The typed local declarations of one function or method, by variable
/// name: `(declaration start byte, declared type)` in source order. Built
/// once per scope, so looking up a call's receiver doesn't walk the whole
/// function again (quadratic in long generated methods).
#[derive(Default)]
pub(crate) struct ScopeLocals(HashMap<String, Vec<(usize, Option<String>)>>);

impl ScopeLocals {
    /// Walks `scope` once in source order; `declared` reports each
    /// `(name, type)` a node declares.
    pub(crate) fn collect(scope: Node, mut declared: impl FnMut(Node, &mut dyn FnMut(String, Option<String>))) -> Self {
        let mut out: HashMap<String, Vec<(usize, Option<String>)>> = HashMap::new();
        let mut stack = vec![scope];
        while let Some(n) = stack.pop() {
            let start = n.start_byte();
            declared(n, &mut |name, ty| out.entry(name).or_default().push((start, ty)));
            let mut children: Vec<Node> = n.named_children(&mut n.walk()).collect();
            children.reverse();
            stack.extend(children);
        }
        ScopeLocals(out)
    }

    /// The type of the last typed declaration of `var` that starts before
    /// `before`.
    pub(crate) fn type_before(&self, var: &str, before: usize) -> Option<String> {
        self.0.get(var)?.iter().take_while(|(s, _)| *s < before).filter_map(|(_, t)| t.clone()).last()
    }
}

/// True if any adapter treats `path` as resolution configuration.
pub fn is_config_file(path: &str) -> bool {
    ADAPTERS.iter().any(|a| a.is_config_file(path))
}

/// True if `path` is prose (Markdown), whose mentions aren't source to edit.
pub fn is_prose(path: &str) -> bool {
    adapter_for(path).is_some_and(|a| a.is_prose())
}

/// True if `path` is in one of the formats around code, whose symbols are
/// used by being mentioned rather than imported or called.
pub fn is_format(path: &str) -> bool {
    adapter_for(path).is_some_and(|a| !a.is_code())
}
