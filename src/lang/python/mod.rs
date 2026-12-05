//! Python adapter.
//!
//! Extracts module-level functions, classes (enums too), module variables and
//! type aliases; methods, class attributes and the instance attributes set in
//! `__init__` (`Class.member`); imports, also inside functions (with
//! `__init__.py` re-exports); and
//! call sites, including decorators.
//!
//! Module paths use the shared `::` form: `from ..a.b import c` has source
//! `..::a::b`, `import a.b` has source `a::b`. A call through an imported
//! name is a `::` path too (`pkg.mod.f()` → `pkg::mod::f`), so the graph
//! builder can walk packages and submodules. Calls on `self` use the dotted
//! form (`this.method`, `this.attr.method`), and typed locals become
//! `Type::method`.

mod resolve;

use super::{
    Adapter, Call, Import, ImportName, ImportResolver, Kind, MemberType, Parsed, ProjectFiles,
    Symbol,
};
use anyhow::{Context, Result};
use std::collections::HashSet;
use tree_sitter::{Node, Parser};

/// Signatures longer than this are truncated with `...`.
const SIGNATURE_MAX: usize = 200;

/// Assignments up to this long are shown whole; longer ones stop at the `=`.
const SHORT_ASSIGN: usize = 80;

/// Base classes that make a class an enum.
const ENUM_BASES: &[&str] = &["Enum", "IntEnum", "StrEnum", "Flag", "IntFlag"];

pub struct Python;

impl Adapter for Python {
    fn name(&self) -> &'static str {
        "python"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["py", "pyi"]
    }

    fn parse(&self, path: &str, source: &[u8]) -> Result<Parsed> {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_python::LANGUAGE.into())?;
        let tree = parser
            .parse(source, None)
            .context("tree-sitter returned no tree")?;
        let root = tree.root_node();
        let file_name = path.rsplit('/').next().unwrap_or(path);
        let mut ex = Extractor {
            src: source,
            symbols: Vec::new(),
            imports: Vec::new(),
            member_types: Vec::new(),
            bodies: Vec::new(),
            classes: Vec::new(),
            locals: Vec::new(),
            imported: HashSet::new(),
            all: None,
        };
        ex.module(root);
        // Imports anywhere, including inside functions (`from x import y`
        // to avoid a circular import): bound for the whole file.
        let mut imports = Vec::new();
        collect_any(
            root,
            &["import_statement", "import_from_statement"],
            &mut imports,
        );
        for node in imports {
            match node.kind() {
                "import_statement" => ex.import(node),
                _ => ex.import_from(node),
            }
        }
        ex.finish(matches!(file_name, "__init__.py" | "__init__.pyi"));
        let calls = ex.calls(root);
        Ok(Parsed {
            symbols: ex.symbols,
            imports: ex.imports,
            calls,
            export_aliases: Vec::new(),
            member_types: ex.member_types,
            default_export: None,
            error_lines: super::error_lines(root),
        })
    }

    fn export_keyword(&self) -> &'static str {
        // Python has no export keyword: a leading `_` (or `__all__`) decides.
        ""
    }

    fn resolver<'a>(&self, files: &'a dyn ProjectFiles) -> Box<dyn ImportResolver + 'a> {
        Box::new(resolve::PythonResolver::new(files))
    }
}

/// A class body: its byte range and first base class (as a callee path:
/// `Base` or `mod::Base`), for `super()`.
struct Class {
    start: usize,
    end: usize,
    base: Option<String>,
}

struct Extractor<'s> {
    src: &'s [u8],
    symbols: Vec<Symbol>,
    imports: Vec<Import>,
    member_types: Vec<MemberType>,
    /// Byte ranges of code owned by a symbol: `(start, end, symbol name)`.
    bodies: Vec<(usize, usize, String)>,
    classes: Vec<Class>,
    /// Typed locals (parameters and assignments) in function bodies:
    /// `(function start, function end, assigned at, name, type)`.
    locals: Vec<(usize, usize, usize, String, String)>,
    /// Names bound by imports; calls through them become `::` paths.
    imported: HashSet<String>,
    /// The names in `__all__`, when the module defines it.
    all: Option<Vec<String>>,
}

impl<'s> Extractor<'s> {
    /// Module-level statements, including those nested in `if`/`try`/`with`
    /// blocks (`if TYPE_CHECKING:`, `try: import x except ImportError:`).
    fn module(&mut self, block: Node) {
        let mut cursor = block.walk();
        let children: Vec<Node> = block.named_children(&mut cursor).collect();
        for node in children {
            match node.kind() {
                "function_definition" | "class_definition" | "decorated_definition" => {
                    self.definition(node)
                }
                "expression_statement" => self.module_assignment(node),
                "type_alias_statement" => {
                    if let Some(left) = node.child_by_field_name("left") {
                        let name = self.text(left);
                        let name = name.split('[').next().unwrap_or(&name).trim().to_string();
                        let sig = truncate(self.text(node));
                        self.push(node, Kind::TypeAlias, name, sig);
                    }
                }
                "if_statement" | "try_statement" | "with_statement" | "else_clause"
                | "elif_clause" | "except_clause" | "finally_clause" | "block" => self.module(node),
                _ => {}
            }
        }
    }

    /// `import a.b.c` binds `a`; `import a.b as m` binds `m`.
    fn import(&mut self, node: Node) {
        let mut cursor = node.walk();
        for name in node.children_by_field_name("name", &mut cursor) {
            let (path, local) = match name.kind() {
                "aliased_import" => {
                    let Some(path) = name.child_by_field_name("name") else {
                        continue;
                    };
                    let local = name
                        .child_by_field_name("alias")
                        .map_or_else(String::new, |a| self.text(a));
                    (self.text(path), local)
                }
                _ => {
                    let path = self.text(name);
                    (path.clone(), path)
                }
            };
            let head = local.split('.').next().unwrap_or(&local).to_string();
            self.imported.insert(head);
            self.imports.push(Import {
                line: node.start_position().row + 1,
                source: path.split('.').collect::<Vec<_>>().join("::"),
                names: vec![name_of("*", &local)],
                reexport: false,
                type_only: false,
            });
        }
    }

    /// `from .a.b import c as d, e` and `from x import *`.
    fn import_from(&mut self, node: Node) {
        let Some(module) = node.child_by_field_name("module_name") else {
            return;
        };
        let source = match module.kind() {
            "relative_import" => {
                let text = self.text(module);
                let dots: String = text.chars().take_while(|&c| c == '.').collect();
                let rest = text[dots.len()..].trim();
                let mut segs = vec![dots];
                segs.extend(rest.split('.').filter(|s| !s.is_empty()).map(String::from));
                segs.join("::")
            }
            _ => self.text(module).split('.').collect::<Vec<_>>().join("::"),
        };
        let mut names = Vec::new();
        let mut cursor = node.walk();
        for name in node.children_by_field_name("name", &mut cursor) {
            let (imported, local) = match name.kind() {
                "aliased_import" => {
                    let imported = name
                        .child_by_field_name("name")
                        .map_or_else(String::new, |n| self.text(n));
                    let local = name
                        .child_by_field_name("alias")
                        .map_or_else(|| imported.clone(), |a| self.text(a));
                    (imported, local)
                }
                _ => {
                    let n = self.text(name);
                    (n.clone(), n)
                }
            };
            self.imported.insert(local.clone());
            names.push(name_of(&imported, &local));
        }
        let mut cursor = node.walk();
        if node
            .named_children(&mut cursor)
            .any(|c| c.kind() == "wildcard_import")
        {
            names.push(name_of("*", "*"));
        }
        self.imports.push(Import {
            line: node.start_position().row + 1,
            source,
            names,
            reexport: false,
            type_only: false,
        });
    }

    /// A module-level `def` or `class`, possibly decorated.
    fn definition(&mut self, node: Node) {
        let (def, decorators) = unwrap_decorated(node);
        let name = self.name(def);
        if self.symbols.iter().any(|s| s.name == name) {
            return; // defined again in another branch (`if`/`else`)
        }
        let sig = self.signature(def, &decorators);
        match def.kind() {
            "function_definition" => {
                self.push(node, Kind::Function, name.clone(), sig);
                self.function(def, &name, None);
            }
            "class_definition" => self.class(node, def, name, sig),
            _ => {}
        }
    }

    fn class(&mut self, outer: Node, def: Node, name: String, sig: String) {
        let bases = self.bases(def);
        let kind = if bases
            .iter()
            .any(|b| ENUM_BASES.contains(&b.rsplit("::").next().unwrap_or(b)))
        {
            Kind::Enum
        } else {
            Kind::Class
        };
        self.push(outer, kind, name.clone(), sig);
        self.bodies
            .push((def.start_byte(), def.end_byte(), name.clone()));
        self.classes.push(Class {
            start: def.start_byte(),
            end: def.end_byte(),
            base: bases.into_iter().next(),
        });
        let Some(body) = def.child_by_field_name("body") else {
            return;
        };
        let mut cursor = body.walk();
        let children: Vec<Node> = body.named_children(&mut cursor).collect();
        for node in children {
            match node.kind() {
                "function_definition" | "decorated_definition" => {
                    let (method, decorators) = unwrap_decorated(node);
                    if method.kind() != "function_definition" {
                        continue; // nested classes aren't indexed
                    }
                    let member = format!("{name}.{}", self.name(method));
                    if self.symbols.iter().any(|s| s.name == member) {
                        continue; // `@property` getter and its `.setter`
                    }
                    let sig = self.signature(method, &decorators);
                    self.push(node, Kind::Method, member.clone(), sig);
                    self.function(method, &member, Some(&name));
                }
                "expression_statement" => {
                    let Some(assign) = node.named_child(0).filter(|a| a.kind() == "assignment")
                    else {
                        continue;
                    };
                    let Some(left) = assign.child_by_field_name("left") else {
                        continue;
                    };
                    if left.kind() != "identifier" {
                        continue;
                    }
                    let member = format!("{name}.{}", self.text(left));
                    if let Some(ty) = assign
                        .child_by_field_name("type")
                        .and_then(|t| type_name(&self.text(t)))
                    {
                        self.member_type(&member, ty);
                    }
                    let sig = self.assignment_sig(assign);
                    self.push(node, Kind::Field, member, sig);
                }
                _ => {}
            }
        }
    }

    /// A function or method body: its typed locals, and for `__init__` the
    /// instance attributes it sets (`self.repo = repo`).
    fn function(&mut self, def: Node, owner: &str, class: Option<&str>) {
        self.bodies
            .push((def.start_byte(), def.end_byte(), owner.to_string()));
        let range = (def.start_byte(), def.end_byte());
        if let Some(params) = def.child_by_field_name("parameters") {
            let mut cursor = params.walk();
            for p in params.named_children(&mut cursor) {
                if !matches!(p.kind(), "typed_parameter" | "typed_default_parameter") {
                    continue;
                }
                let name = p
                    .child_by_field_name("name")
                    .or_else(|| p.named_child(0).filter(|n| n.kind() == "identifier"));
                let ty = p
                    .child_by_field_name("type")
                    .and_then(|t| type_name(&self.text(t)));
                if let (Some(name), Some(ty)) = (name, ty) {
                    let name = self.text(name);
                    self.locals
                        .push((range.0, range.1, p.start_byte(), name, ty));
                }
            }
        }
        let Some(body) = def.child_by_field_name("body") else {
            return;
        };
        let mut assigns = Vec::new();
        collect(body, "assignment", &mut assigns);
        let is_init = owner.ends_with(".__init__");
        for assign in assigns {
            let Some(left) = assign.child_by_field_name("left") else {
                continue;
            };
            let ty = self.assigned_type(assign, range);
            match left.kind() {
                "identifier" => {
                    if let Some(ty) = ty {
                        let name = self.text(left);
                        self.locals
                            .push((range.0, range.1, assign.end_byte(), name, ty));
                    }
                }
                // `self.repo = repo` in `__init__`: an instance attribute.
                "attribute" if is_init => {
                    let (Some(obj), Some(attr), Some(class)) = (
                        left.child_by_field_name("object"),
                        left.child_by_field_name("attribute"),
                        class,
                    ) else {
                        continue;
                    };
                    if self.text(obj) != "self" {
                        continue;
                    }
                    let member = format!("{class}.{}", self.text(attr));
                    if let Some(ty) = ty {
                        self.member_type(&member, ty);
                    }
                    if !self.symbols.iter().any(|s| s.name == member) {
                        let sig = self.assignment_sig(assign);
                        self.push(assign, Kind::Field, member, sig);
                    }
                }
                _ => {}
            }
        }
    }

    /// The type an assignment gives its target: the annotation, a class
    /// instantiation (`Repo(...)`, `models.Repo(...)`), or a typed local.
    fn assigned_type(&self, assign: Node, range: (usize, usize)) -> Option<String> {
        if let Some(t) = assign.child_by_field_name("type") {
            return type_name(&self.text(t));
        }
        let mut right = assign.child_by_field_name("right")?;
        if right.kind() == "await" {
            right = right.named_child(0)?;
        }
        match right.kind() {
            "call" => self.call_type(right),
            "identifier" => {
                let name = self.text(right);
                self.local_type_in(&name, right.start_byte(), range)
            }
            _ => None,
        }
    }

    /// The class a call returns, by name: `Repo(...)`, `models.Repo(...)`,
    /// or a factory on the class (`Repo.get_instance()`, `Repo.from_env()`).
    fn call_type(&self, call: Node) -> Option<String> {
        let path = self.dotted(call.child_by_field_name("function")?)?;
        let segs: Vec<&str> = path.split('.').collect();
        let is_class = |s: &&str| s.starts_with(|c: char| c.is_ascii_uppercase());
        let n = segs.len();
        if segs.last().is_some_and(is_class) {
            Some(segs.join("::"))
        } else if n >= 2 && is_class(&segs[n - 2]) {
            Some(segs[..n - 1].join("::"))
        } else {
            None
        }
    }

    /// Module-level `NAME = value` (a variable) or `__all__ = [...]`.
    fn module_assignment(&mut self, node: Node) {
        let Some(assign) = node.named_child(0).filter(|a| a.kind() == "assignment") else {
            return;
        };
        let Some(left) = assign.child_by_field_name("left") else {
            return;
        };
        if left.kind() != "identifier" {
            return;
        }
        let name = self.text(left);
        if name == "__all__" {
            if let Some(right) = assign.child_by_field_name("right") {
                let mut strings = Vec::new();
                collect(right, "string_content", &mut strings);
                self.all = Some(strings.iter().map(|s| self.text(*s)).collect());
            }
            return;
        }
        if self.symbols.iter().any(|s| s.name == name) {
            return;
        }
        let annotated_alias = assign
            .child_by_field_name("type")
            .is_some_and(|t| self.text(t).ends_with("TypeAlias"));
        let kind = if annotated_alias {
            Kind::TypeAlias
        } else {
            Kind::Variable
        };
        // A typed global (`service = Service.get_instance()`), visible to
        // every function in the module.
        if let Some(ty) = self.assigned_type(assign, (0, self.src.len())) {
            self.locals
                .push((0, self.src.len(), assign.end_byte(), name.clone(), ty));
        }
        let sig = self.assignment_sig(assign);
        self.push(node, kind, name, sig);
    }

    /// Apply `__all__`, and in a package's `__init__.py` mark its imports as
    /// re-exports too (`from .models import User` makes `pkg.User` work).
    fn finish(&mut self, is_init: bool) {
        if let Some(all) = &self.all {
            for s in &mut self.symbols {
                if !s.name.contains('.') {
                    s.exported = all.contains(&s.name);
                }
            }
        }
        let reexports: Vec<Import> = self
            .imports
            .iter()
            .filter(|i| {
                is_init
                    || self
                        .all
                        .as_ref()
                        .is_some_and(|all| i.names.iter().any(|n| all.contains(&n.local)))
            })
            .map(|i| Import {
                reexport: true,
                ..i.clone()
            })
            .collect();
        self.imports.extend(reexports);
    }

    // ---- calls ----

    fn calls(&self, root: Node) -> Vec<Call> {
        let mut found = Vec::new();
        collect(root, "call", &mut found);
        let mut calls = Vec::new();
        for call in found {
            let Some(callee) = call
                .child_by_field_name("function")
                .and_then(|f| self.callee(f))
            else {
                continue;
            };
            calls.push(Call {
                line: call.start_position().row + 1,
                caller: self.owner_of(call.start_byte()),
                callee,
            });
        }
        // `@login_required` applies the decorator: a call to it.
        let mut decorators = Vec::new();
        collect(root, "decorator", &mut decorators);
        for d in decorators {
            let Some(expr) = d.named_child(0).filter(|e| e.kind() != "call") else {
                continue;
            };
            if let Some(callee) = self.callee(expr) {
                calls.push(Call {
                    line: d.start_position().row + 1,
                    caller: self.owner_of(d.start_byte()),
                    callee,
                });
            }
        }
        calls.sort_by_key(|c| c.line);
        calls
    }

    /// The callee of a call's function expression, in the forms the graph
    /// builder resolves.
    fn callee(&self, f: Node) -> Option<String> {
        if f.kind() == "identifier" {
            let name = self.text(f);
            return (name != "super").then_some(name);
        }
        if f.kind() != "attribute" {
            return None;
        }
        // `super().method()`: the method on the class's base.
        let obj = f.child_by_field_name("object")?;
        if obj.kind() == "call"
            && obj
                .child_by_field_name("function")
                .is_some_and(|g| self.text(g) == "super")
        {
            let method = self.text(f.child_by_field_name("attribute")?);
            let base = self.class_at(f.start_byte())?.base.as_ref()?;
            return Some(format!("{base}::{method}"));
        }
        // `Repo().save()`, `Repo.get_instance().save()`.
        if obj.kind() == "call" {
            let method = self.text(f.child_by_field_name("attribute")?);
            return Some(format!("{}::{method}", self.call_type(obj)?));
        }
        let path = self.dotted(f)?;
        let segs: Vec<&str> = path.split('.').collect();
        match segs[..] {
            ["self" | "cls", method] => Some(format!("this.{method}")),
            ["self", attr, method] => Some(format!("this.{attr}.{method}")),
            [head, ..] if self.imported.contains(head) => Some(segs.join("::")),
            [var, method] => match self.local_type(var, f.start_byte()) {
                Some(ty) => Some(format!("{ty}::{method}")),
                // A local class (`Repo.create()`); never a module path, since
                // a module must be imported to be named.
                None => Some(format!("{var}.{method}")),
            },
            [var, attr, method] => {
                let ty = self.local_type(var, f.start_byte())?;
                (!ty.contains("::")).then(|| format!("{ty}.{attr}::{method}"))
            }
            _ => None,
        }
    }

    /// `a.b.c` for a chain of plain names; `None` if any part is a call,
    /// subscript or other expression.
    fn dotted(&self, node: Node) -> Option<String> {
        match node.kind() {
            "identifier" => Some(self.text(node)),
            "attribute" => {
                let obj = self.dotted(node.child_by_field_name("object")?)?;
                let attr = self.text(node.child_by_field_name("attribute")?);
                Some(format!("{obj}.{attr}"))
            }
            _ => None,
        }
    }

    /// The type of `name` at `byte`: the latest binding before it in the
    /// innermost enclosing function that binds it, else a module global
    /// (bound anywhere: functions run after the module has loaded).
    fn local_type(&self, name: &str, byte: usize) -> Option<String> {
        let mut ranges: Vec<(usize, usize)> = self
            .locals
            .iter()
            .filter(|(s, e, _, n, _)| *s <= byte && byte < *e && n == name)
            .map(|(s, e, ..)| (*s, *e))
            .collect();
        ranges.sort_by_key(|(s, e)| e - s);
        ranges.dedup();
        ranges
            .into_iter()
            .find_map(|range| self.local_type_in(name, byte, range))
    }

    fn local_type_in(&self, name: &str, byte: usize, range: (usize, usize)) -> Option<String> {
        let module = range == (0, self.src.len());
        let bindings = self
            .locals
            .iter()
            .filter(|(s, e, _, n, _)| (*s, *e) == range && n == name);
        bindings
            .clone()
            .filter(|(_, _, at, ..)| *at <= byte)
            .max_by_key(|(_, _, at, ..)| *at)
            .or_else(|| {
                module
                    .then(|| bindings.min_by_key(|(_, _, at, ..)| *at))
                    .flatten()
            })
            .map(|(.., ty)| ty.clone())
    }

    fn class_at(&self, byte: usize) -> Option<&Class> {
        self.classes
            .iter()
            .filter(|c| c.start <= byte && byte < c.end)
            .min_by_key(|c| c.end - c.start)
    }

    fn owner_of(&self, byte: usize) -> Option<String> {
        self.bodies
            .iter()
            .filter(|(start, end, _)| *start <= byte && byte < *end)
            .min_by_key(|(start, end, _)| end - start)
            .map(|(_, _, name)| name.clone())
    }

    // ---- helpers ----

    /// Base classes as callee paths (`Base`, `models::Model`); keyword
    /// arguments (`metaclass=`) and generic subscripts are skipped.
    fn bases(&self, def: Node) -> Vec<String> {
        let Some(list) = def.child_by_field_name("superclasses") else {
            return Vec::new();
        };
        let mut cursor = list.walk();
        list.named_children(&mut cursor)
            .filter_map(|b| self.dotted(b))
            .map(|p| p.replace('.', "::"))
            .collect()
    }

    /// Decorators (one line each, joined by spaces) and the header up to
    /// the body's colon: `@app.get("/") async def index(request: Request)`.
    fn signature(&self, def: Node, decorators: &[Node]) -> String {
        let end = def
            .child_by_field_name("body")
            .map_or(def.end_byte(), |b| b.start_byte());
        let mut parts: Vec<String> = decorators.iter().map(|d| self.text(*d)).collect();
        parts.push(
            self.slice(def.start_byte(), end)
                .trim_end_matches(':')
                .trim_end()
                .to_string(),
        );
        truncate(parts.join(" "))
    }

    fn assignment_sig(&self, assign: Node) -> String {
        let whole = self.text(assign);
        if whole.len() <= SHORT_ASSIGN {
            return whole;
        }
        let end = assign
            .child_by_field_name("right")
            .map_or(assign.end_byte(), |r| r.start_byte());
        let head = self.slice(assign.start_byte(), end);
        format!("{} = ...", head.trim_end_matches('=').trim_end())
    }

    fn member_type(&mut self, member: &str, ty: String) {
        if !self.member_types.iter().any(|m| m.member == member) {
            self.member_types.push(MemberType {
                member: member.to_string(),
                type_name: ty,
            });
        }
    }

    fn push(&mut self, node: Node, kind: Kind, name: String, signature: String) {
        let short = name.rsplit('.').next().unwrap_or(&name);
        let exported =
            !short.starts_with('_') || (short.starts_with("__") && short.ends_with("__"));
        self.symbols.push(Symbol {
            kind,
            name,
            exported,
            lines: (node.start_position().row + 1, node.end_position().row + 1),
            bytes: (node.start_byte(), node.end_byte()),
            signature,
        });
    }

    fn name(&self, node: Node) -> String {
        node.child_by_field_name("name")
            .map_or_else(|| "_".to_string(), |n| self.text(n))
    }

    fn text(&self, node: Node) -> String {
        self.slice(node.start_byte(), node.end_byte())
    }

    /// Source bytes in `[start, end)` with whitespace collapsed.
    fn slice(&self, start: usize, end: usize) -> String {
        let raw = String::from_utf8_lossy(&self.src[start..end]);
        raw.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// A definition and its decorators.
fn unwrap_decorated(node: Node) -> (Node, Vec<Node>) {
    if node.kind() != "decorated_definition" {
        return (node, Vec::new());
    }
    let mut cursor = node.walk();
    let decorators = node
        .named_children(&mut cursor)
        .filter(|c| c.kind() == "decorator")
        .collect();
    let def = node.child_by_field_name("definition").unwrap_or(node);
    (def, decorators)
}

/// Every descendant of `node` of one of `kinds`, in source order.
fn collect_any<'t>(node: Node<'t>, kinds: &[&str], out: &mut Vec<Node<'t>>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if kinds.contains(&child.kind()) {
            out.push(child);
        }
        collect_any(child, kinds, out);
    }
}

/// Every descendant of `node` of `kind`, in source order.
fn collect<'t>(node: Node<'t>, kind: &str, out: &mut Vec<Node<'t>>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == kind {
            out.push(child);
        }
        collect(child, kind, out);
    }
}

/// The class an annotation names, as a callee path: `Repo` for `Repo`,
/// `"Repo"`, `Optional[Repo]`, `Repo | None`, `Annotated[Repo, Depends()]`
/// or `Repo[T]`; `models::Repo` for `models.Repo`. `None` for builtins and
/// containers (`list[Repo]`, `str`).
fn type_name(text: &str) -> Option<String> {
    let t = text.trim().trim_matches(['"', '\'']).trim();
    let part = split_top(t, '|')
        .into_iter()
        .map(str::trim)
        .find(|p| *p != "None")?;
    if let Some(inner) = part
        .strip_prefix("Optional[")
        .or_else(|| part.strip_prefix("Annotated["))
        .or_else(|| part.strip_prefix("typing.Optional["))
        .or_else(|| part.strip_prefix("typing.Annotated["))
    {
        let inner = inner.strip_suffix(']')?;
        return type_name(split_top(inner, ',').first()?);
    }
    let base = part.split('[').next()?.trim();
    let last = base.rsplit('.').next()?;
    let valid = !base.is_empty()
        && base
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
        && last.starts_with(|c: char| c.is_ascii_uppercase());
    valid.then(|| base.replace('.', "::"))
}

/// `s` split at `sep` outside brackets.
fn split_top(s: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0usize, 0);
    for (i, c) in s.char_indices() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.saturating_sub(1),
            c if c == sep && depth == 0 => {
                parts.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

fn name_of(imported: &str, local: &str) -> ImportName {
    ImportName {
        imported: imported.to_string(),
        local: local.to_string(),
    }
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
