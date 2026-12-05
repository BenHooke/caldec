//! Language adapters: turn a source file into symbols and raw facts
//! (imports, call sites) that the graph is later resolved from.
//!
//! Each language lives in its own module and implements [`Adapter`].
//! Everything outside this module is language-independent.

use anyhow::Result;
use std::path::Path;
use tree_sitter::Node;

pub mod python;
pub mod rust;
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
}

impl Kind {
    const ALL: [Kind; 9] = [
        Kind::Function,
        Kind::Class,
        Kind::Interface,
        Kind::TypeAlias,
        Kind::Enum,
        Kind::Variable,
        Kind::Namespace,
        Kind::Method,
        Kind::Field,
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
}

static ADAPTERS: &[&(dyn Adapter + Sync)] =
    &[&typescript::TypeScript, &rust::Rust, &python::Python];

/// The adapter for `path`, if any language handles it.
pub fn adapter_for(path: &str) -> Option<&'static dyn Adapter> {
    let ext = Path::new(path).extension()?.to_str()?;
    ADAPTERS
        .iter()
        .find(|a| a.extensions().contains(&ext))
        .map(|a| *a as &dyn Adapter)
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

/// True if any adapter treats `path` as resolution configuration.
pub fn is_config_file(path: &str) -> bool {
    ADAPTERS.iter().any(|a| a.is_config_file(path))
}
