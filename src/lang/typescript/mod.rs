//! TypeScript / TSX and JavaScript / JSX adapters.
//!
//! Extracts top-level declarations (including `export`ed and `declare`d ones),
//! class and interface members, imports and re-exports (CommonJS `require`
//! and `module.exports` too), the default export, and call sites (attributed
//! to the enclosing symbol). JavaScript is parsed with its own grammar; its
//! syntax tree uses the same node kinds, so one extractor serves both.

mod resolve;

use super::{
    Adapter, Call, ExportAlias, Import, ImportName, ImportResolver, Kind, MemberType, Parsed,
    ProjectFiles, Symbol,
};
use anyhow::{Context, Result};
use std::collections::HashSet;
use tree_sitter::{Node, Parser};

/// Signatures longer than this are truncated with `...`.
const SIGNATURE_MAX: usize = 200;

pub struct TypeScript;

impl Adapter for TypeScript {
    fn name(&self) -> &'static str {
        "typescript"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["ts", "tsx", "mts", "cts"]
    }

    fn parse(&self, path: &str, source: &[u8]) -> Result<Parsed> {
        let language = if path.ends_with(".tsx") {
            tree_sitter_typescript::LANGUAGE_TSX
        } else {
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT
        };
        parse_with(language.into(), source)
    }

    fn is_config_file(&self, path: &str) -> bool {
        is_config(path)
    }

    fn resolver<'a>(&self, files: &'a dyn ProjectFiles) -> Box<dyn ImportResolver + 'a> {
        Box::new(resolve::TsResolver::new(files))
    }
}

/// JavaScript and JSX, resolved like TypeScript (`jsconfig.json` too).
pub struct JavaScript;

impl Adapter for JavaScript {
    fn name(&self) -> &'static str {
        "javascript"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["js", "jsx", "mjs", "cjs"]
    }

    fn parse(&self, _path: &str, source: &[u8]) -> Result<Parsed> {
        parse_with(tree_sitter_javascript::LANGUAGE.into(), source)
    }

    fn is_config_file(&self, path: &str) -> bool {
        is_config(path)
    }

    fn resolver<'a>(&self, files: &'a dyn ProjectFiles) -> Box<dyn ImportResolver + 'a> {
        Box::new(resolve::TsResolver::new(files))
    }
}

/// package.json (workspace package names and `exports`) and the compiler
/// configs (paths, baseUrl) steer resolution.
fn is_config(path: &str) -> bool {
    matches!(
        path.rsplit('/').next(),
        Some("tsconfig.json" | "jsconfig.json" | "package.json")
    )
}

fn parse_with(language: tree_sitter::Language, source: &[u8]) -> Result<Parsed> {
    {
        let mut parser = Parser::new();
        parser.set_language(&language)?;
        let tree = parser
            .parse(source, None)
            .context("tree-sitter returned no tree")?;
        let root = tree.root_node();

        let mut ex = Extractor {
            src: source,
            symbols: Vec::new(),
            export_list: HashSet::new(),
            imports: Vec::new(),
            export_aliases: Vec::new(),
            member_types: Vec::new(),
            default_export: None,
            bodies: Vec::new(),
        };
        for node in root.named_children(&mut root.walk()) {
            ex.top_level(node, Export::No);
        }
        // Members assigned to top-level names, once all of them are known
        // (a function declaration may follow its `Ctor.prototype.m = …`).
        let top: HashSet<String> = ex
            .symbols
            .iter()
            .filter(|s| !s.name.contains('.'))
            .map(|s| s.name.clone())
            .collect();
        for node in root.named_children(&mut root.walk()) {
            if node.kind() != "expression_statement" {
                continue;
            }
            for child in node.named_children(&mut node.walk()) {
                if child.kind() == "assignment_expression" {
                    ex.member_assignment(child, &top);
                }
            }
        }
        let calls = ex.calls(root);
        // `export { a, b as c }` marks earlier local declarations as exported.
        for sym in &mut ex.symbols {
            if !sym.name.contains('.') && ex.export_list.contains(&sym.name) {
                sym.exported = true;
            }
        }
        Ok(Parsed {
            symbols: ex.symbols,
            imports: ex.imports,
            calls,
            export_aliases: ex.export_aliases,
            member_types: ex.member_types,
            default_export: ex.default_export,
            error_lines: super::error_lines(root),
        })
    }
}

#[derive(Clone, Copy)]
enum Export<'t> {
    No,
    /// Exported; carries the `export_statement` so its decorators can be read.
    Yes(Node<'t>),
}

struct Extractor<'s> {
    src: &'s [u8],
    symbols: Vec<Symbol>,
    /// Local names listed in `export { ... }` clauses (without `from`).
    export_list: HashSet<String>,
    imports: Vec<Import>,
    export_aliases: Vec<ExportAlias>,
    member_types: Vec<MemberType>,
    default_export: Option<String>,
    /// Byte ranges of code owned by a symbol (function bodies, field
    /// initializers), for attributing call sites: `(start, end, symbol name)`.
    bodies: Vec<(usize, usize, String)>,
}

impl<'s> Extractor<'s> {
    fn top_level(&mut self, node: Node, export: Export) {
        match node.kind() {
            "import_statement" => self.import(node),
            "export_statement" => self.export_statement(node),
            "ambient_declaration" | "expression_statement" => {
                for child in node.named_children(&mut node.walk()) {
                    self.top_level(child, export);
                }
            }
            "function_declaration" | "generator_function_declaration" | "function_signature" => {
                self.declaration(node, Kind::Function, export)
            }
            "class_declaration" | "abstract_class_declaration" => {
                self.declaration(node, Kind::Class, export);
                self.members(node);
            }
            "class" if matches!(export, Export::Yes(_)) => {
                self.declaration(node, Kind::Class, export);
                self.members(node);
            }
            "interface_declaration" => {
                self.declaration(node, Kind::Interface, export);
                self.members(node);
            }
            "type_alias_declaration" => self.declaration(node, Kind::TypeAlias, export),
            "enum_declaration" => self.declaration(node, Kind::Enum, export),
            "internal_module" | "module" => self.declaration(node, Kind::Namespace, export),
            "lexical_declaration" | "variable_declaration" => self.variables(node, export),
            "assignment_expression" => self.commonjs_export(node),
            // Anonymous `export default` values.
            "function_expression" | "arrow_function" | "generator_function"
                if matches!(export, Export::Yes(_)) =>
            {
                self.declaration(node, Kind::Function, export)
            }
            _ => {}
        }
    }

    fn import(&mut self, node: Node) {
        let mut source = node.child_by_field_name("source");
        let mut names = Vec::new();
        for clause in node.named_children(&mut node.walk()) {
            if clause.kind() == "import_require_clause" {
                // `import x = require('y')`: the module object, like `import * as x`.
                source = clause.child_by_field_name("source");
                if let Some(id) = clause.named_child(0) {
                    names.push(import_name("*", &self.text(id)));
                }
                continue;
            }
            if clause.kind() != "import_clause" {
                continue;
            }
            for part in clause.named_children(&mut clause.walk()) {
                match part.kind() {
                    "identifier" => names.push(import_name("default", &self.text(part))),
                    "namespace_import" => {
                        if let Some(id) = part.named_child(0) {
                            names.push(import_name("*", &self.text(id)));
                        }
                    }
                    "named_imports" => names.extend(self.specifiers(part)),
                    _ => {}
                }
            }
        }
        let Some(source) = source else {
            return;
        };
        self.imports.push(Import {
            line: node.start_position().row + 1,
            source: string_value(source, self.src),
            names,
            reexport: false,
            type_only: has_token(node, "type"),
        });
    }

    /// `{ a, b as c }` in an import or export clause.
    fn specifiers(&self, clause: Node) -> Vec<ImportName> {
        let mut out = Vec::new();
        for spec in clause.named_children(&mut clause.walk()) {
            let Some(name) = spec.child_by_field_name("name") else {
                continue;
            };
            let name = self.text(name);
            let local = spec
                .child_by_field_name("alias")
                .map_or_else(|| name.clone(), |a| self.text(a));
            out.push(import_name(&name, &local));
        }
        out
    }

    fn export_statement(&mut self, node: Node) {
        let export = Export::Yes(node);
        let is_default = has_token(node, "default");
        if let Some(source) = node.child_by_field_name("source") {
            // Re-export: `export { a } from`, `export * from`, `export * as ns from`.
            let mut names = Vec::new();
            for part in node.named_children(&mut node.walk()) {
                match part.kind() {
                    "export_clause" => names.extend(self.specifiers(part)),
                    "namespace_export" => {
                        if let Some(id) = part.named_child(0) {
                            names.push(import_name("*", &self.text(id)));
                        }
                    }
                    _ => {}
                }
            }
            if names.is_empty() {
                names.push(import_name("*", "*"));
            }
            self.imports.push(Import {
                line: node.start_position().row + 1,
                source: string_value(source, self.src),
                names,
                reexport: true,
                type_only: has_token(node, "type"),
            });
        } else if let Some(decl) = node.child_by_field_name("declaration") {
            let before = self.symbols.len();
            self.top_level(decl, export);
            if is_default && self.symbols.len() > before {
                self.default_export = Some(self.symbols[before].name.clone());
            }
        } else if let Some(value) = node.child_by_field_name("value") {
            // `export default <expr>`: record classes/functions, or mark a name.
            if value.kind() == "identifier" {
                let name = self.text(value);
                self.export_list.insert(name.clone());
                self.default_export = Some(name);
            } else {
                let before = self.symbols.len();
                self.top_level(value, export);
                if self.symbols.len() > before {
                    self.default_export = Some(self.symbols[before].name.clone());
                }
            }
        } else {
            for clause in node.named_children(&mut node.walk()) {
                if clause.kind() != "export_clause" {
                    continue;
                }
                for spec in self.specifiers(clause) {
                    self.export_list.insert(spec.imported.clone());
                    self.export_aliases.push(ExportAlias {
                        local: spec.imported,
                        exported: spec.local,
                    });
                }
            }
        }
    }

    /// A declaration whose signature is everything before its body.
    fn declaration(&mut self, node: Node, kind: Kind, export: Export) {
        let name = node
            .child_by_field_name("name")
            .map(|n| self.text(n))
            .unwrap_or_else(|| "default".to_string());
        let end = match node.child_by_field_name("body") {
            Some(body) if kind != Kind::TypeAlias => body.start_byte(),
            _ => node.end_byte(),
        };
        let mut sig = self.decorators_of(export);
        sig.push_str(&self.slice(node.start_byte(), end));
        if kind == Kind::Function {
            self.own_body(node.child_by_field_name("body"), &name);
        }
        let span = outer(node, export);
        self.push(span, span, kind, name, export, sig);
    }

    /// Record that call sites inside `body` belong to symbol `owner`.
    fn own_body(&mut self, body: Option<Node>, owner: &str) {
        if let Some(b) = body {
            self.bodies
                .push((b.start_byte(), b.end_byte(), owner.to_string()));
        }
    }

    fn variables(&mut self, node: Node, export: Export) {
        let keyword = node
            .child_by_field_name("kind")
            .map(|k| self.text(k))
            .unwrap_or_else(|| "var".to_string());
        for decl in node.named_children(&mut node.walk()) {
            if decl.kind() != "variable_declarator" {
                continue;
            }
            let Some(name) = decl.child_by_field_name("name") else {
                continue;
            };
            if self.require(node, decl, name) {
                continue;
            }
            if name.kind() != "identifier" {
                self.destructured(node, decl, name, &keyword, export);
                continue;
            }
            let value = decl.child_by_field_name("value");
            let is_fn = value.is_some_and(|v| {
                matches!(
                    v.kind(),
                    "arrow_function" | "function_expression" | "generator_function"
                )
            });
            if let Some(v) = value.filter(|_| is_fn) {
                self.own_body(Some(v), &self.text(name));
            }
            let (kind, end) = match value {
                Some(v) if is_fn => {
                    let body = v
                        .child_by_field_name("body")
                        .map_or(v.end_byte(), |b| b.start_byte());
                    (Kind::Function, body)
                }
                _ => {
                    let ty = decl.child_by_field_name("type").unwrap_or(name);
                    (Kind::Variable, ty.end_byte())
                }
            };
            let sig = format!("{keyword} {}", self.slice(decl.start_byte(), end));
            // A single declarator spans the whole statement (incl. `export`).
            let span = if node.named_child_count() == 1 {
                outer(node, export)
            } else {
                decl
            };
            self.push(span, span, kind, self.text(name), export, sig);
        }
    }

    /// `const { a, b: { c }, ...rest } = value` binds `a`, `c` and `rest`.
    /// Each becomes a variable whose signature names the source value.
    fn destructured(
        &mut self,
        stmt: Node,
        decl: Node,
        pattern: Node,
        keyword: &str,
        export: Export,
    ) {
        let mut names = Vec::new();
        collect_bindings(pattern, &mut names);
        let value = decl
            .child_by_field_name("value")
            .map(|v| format!(" = {}", self.text(v)))
            .unwrap_or_default();
        let (open, close) = if pattern.kind() == "array_pattern" {
            ("[", "]")
        } else {
            ("{", "}")
        };
        // The span covers the whole destructuring: one name can't be cut out alone.
        let span = if stmt.named_child_count() == 1 {
            outer(stmt, export)
        } else {
            decl
        };
        for name in names {
            let name = self.text(name);
            let sig = format!("{keyword} {open} {name} {close}{value}");
            self.push(span, span, Kind::Variable, name, export, sig);
        }
    }

    /// `const x = require('m')` (the module object, like `import * as x`),
    /// `const { a, b: c } = require('m')` and `const f = require('m').f`:
    /// imports, not variables. False if the declarator isn't one.
    fn require(&mut self, stmt: Node, decl: Node, name: Node) -> bool {
        let Some(mut value) = decl.child_by_field_name("value") else {
            return false;
        };
        let mut picked = None;
        if value.kind() == "member_expression"
            && let (Some(obj), Some(prop)) = (
                value.child_by_field_name("object"),
                value.child_by_field_name("property"),
            )
        {
            picked = Some(self.text(prop));
            value = obj;
        }
        let Some(source) = self.required(value) else {
            return false;
        };
        let names = match (name.kind(), picked) {
            ("identifier", Some(p)) => vec![import_name(&p, &self.text(name))],
            ("identifier", None) => vec![import_name("*", &self.text(name))],
            ("object_pattern", None) => {
                let mut out = Vec::new();
                for part in name.named_children(&mut name.walk()) {
                    match part.kind() {
                        "shorthand_property_identifier_pattern" => {
                            out.push(import_name(&self.text(part), &self.text(part)))
                        }
                        "pair_pattern" => {
                            let key = part.child_by_field_name("key");
                            let val = part.child_by_field_name("value");
                            if let (Some(k), Some(v)) = (key, val)
                                && v.kind() == "identifier"
                            {
                                out.push(import_name(&self.text(k), &self.text(v)));
                            }
                        }
                        _ => {}
                    }
                }
                out
            }
            _ => return false,
        };
        self.imports.push(Import {
            line: stmt.start_position().row + 1,
            source,
            names,
            reexport: false,
            type_only: false,
        });
        true
    }

    /// The module of a `require('m')` call with a plain string.
    fn required(&self, call: Node) -> Option<String> {
        if call.kind() != "call_expression" {
            return None;
        }
        let func = call.child_by_field_name("function")?;
        let arg = call.child_by_field_name("arguments")?.named_child(0)?;
        (self.text(func) == "require" && arg.kind() == "string").then(|| string_value(arg, self.src))
    }

    /// CommonJS exports: `module.exports = name | { a, b: c } | function`,
    /// `exports.a = …` and `module.exports.a = …`.
    fn commonjs_export(&mut self, node: Node) {
        let (Some(left), Some(right)) = (
            node.child_by_field_name("left"),
            node.child_by_field_name("right"),
        ) else {
            return;
        };
        let target = self.text(left);
        let named = target
            .strip_prefix("module.exports.")
            .or_else(|| target.strip_prefix("exports."))
            .filter(|n| !n.contains('.'));
        if target == "module.exports" {
            match right.kind() {
                "identifier" => {
                    let name = self.text(right);
                    self.export_list.insert(name.clone());
                    self.default_export = Some(name);
                }
                "object" => {
                    for part in right.named_children(&mut right.walk()) {
                        match part.kind() {
                            "shorthand_property_identifier" => {
                                self.export_list.insert(self.text(part));
                            }
                            "pair" => {
                                let key = part.child_by_field_name("key");
                                let val = part.child_by_field_name("value");
                                if let (Some(k), Some(v)) = (key, val) {
                                    self.export_value(node, &self.text(k), v);
                                }
                            }
                            "method_definition" => {
                                if let Some(k) = part.child_by_field_name("name") {
                                    self.export_value(node, &self.text(k), part);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "function_expression" | "arrow_function" | "class" | "generator_function" => {
                    let name = right
                        .child_by_field_name("name")
                        .map_or_else(|| "default".to_string(), |n| self.text(n));
                    self.export_value(node, &name, right);
                    self.default_export = Some(name);
                }
                _ => {}
            }
        } else if let Some(name) = named {
            self.export_value(node, name, right);
        }
    }

    /// `obj.m = …`, `Ctor.prototype.m = …` and `Ctor.prototype = { m() {} }`
    /// on a top-level name of this file: the member `obj.m` (Express's
    /// `res.send = function send(body)`, ES5 classes), so `this.m()` and
    /// `obj.m()` resolve like class members.
    fn member_assignment(&mut self, node: Node, top: &HashSet<String>) {
        let (Some(left), Some(right)) = (
            node.child_by_field_name("left"),
            node.child_by_field_name("right"),
        ) else {
            return;
        };
        if left.kind() != "member_expression" {
            return;
        }
        let Some(path) = self.member_path(left) else {
            return;
        };
        let parts: Vec<&str> = path.split('.').collect();
        let base = parts[0];
        if matches!(base, "exports" | "module") || !top.contains(base) {
            return;
        }
        match parts[..] {
            [_, "prototype"] if right.kind() == "object" => {
                for part in right.named_children(&mut right.walk()) {
                    let (key, value) = match part.kind() {
                        "pair" => (part.child_by_field_name("key"), part.child_by_field_name("value")),
                        "method_definition" => (part.child_by_field_name("name"), Some(part)),
                        _ => continue,
                    };
                    if let (Some(k), Some(v)) = (key, value) {
                        let member = self.text(k);
                        let sig = format!("{base}.prototype.{member}");
                        self.member_value(part, &format!("{base}.{member}"), &sig, v);
                    }
                }
            }
            [_, member] | [_, "prototype", member] if member != "constructor" => {
                let span = node
                    .parent()
                    .filter(|p| p.kind() == "expression_statement")
                    .unwrap_or(node);
                self.member_value(span, &format!("{base}.{member}"), &path, right);
            }
            _ => {}
        }
    }

    /// A member `qualified` whose value is `value`, spanning `span`.
    fn member_value(&mut self, span: Node, qualified: &str, target: &str, value: Node) {
        if self.symbols.iter().any(|s| s.name == qualified) {
            return;
        }
        let kind = match value.kind() {
            "function_expression" | "arrow_function" | "generator_function" | "method_definition" => {
                Kind::Method
            }
            "class" => Kind::Class,
            _ => Kind::Field,
        };
        let sig = match kind {
            Kind::Field => target.to_string(),
            _ => {
                let body = value.child_by_field_name("body");
                if kind == Kind::Method {
                    self.own_body(body, qualified);
                }
                let end = body.map_or(value.end_byte(), |b| b.start_byte());
                let head = self.slice(value.start_byte(), end);
                if value.kind() == "method_definition" {
                    let owner = target.rsplit_once('.').map_or(target, |(o, _)| o);
                    format!("{owner}.{head}")
                } else {
                    format!("{target} = {head}")
                }
            }
        };
        self.push(span, span, kind, qualified.to_string(), Export::No, sig);
    }

    /// `name` exported with `value`: an alias for a local name, or a symbol.
    fn export_value(&mut self, stmt: Node, name: &str, value: Node) {
        let span = stmt.parent().filter(|p| p.kind() == "expression_statement").unwrap_or(stmt);
        match value.kind() {
            "identifier" => {
                let local = self.text(value);
                self.export_list.insert(local.clone());
                if local != name {
                    self.export_aliases.push(ExportAlias {
                        local,
                        exported: name.to_string(),
                    });
                }
            }
            "function_expression" | "arrow_function" | "generator_function" | "method_definition" => {
                let body = value.child_by_field_name("body");
                let end = body.map_or(value.end_byte(), |b| b.start_byte());
                self.own_body(body, name);
                let sig = format!("{name} = {}", self.slice(value.start_byte(), end));
                let sig = if value.kind() == "method_definition" {
                    self.slice(value.start_byte(), end)
                } else {
                    sig
                };
                self.push(span, span, Kind::Function, name.to_string(), Export::Yes(stmt), sig);
            }
            "class" => {
                let end = value
                    .child_by_field_name("body")
                    .map_or(value.end_byte(), |b| b.start_byte());
                let sig = self.slice(value.start_byte(), end);
                self.push(span, span, Kind::Class, name.to_string(), Export::Yes(stmt), sig);
            }
            _ => {
                let sig = self.slice(stmt.start_byte(), value.start_byte());
                self.push(span, span, Kind::Variable, name.to_string(), Export::Yes(stmt), sig);
            }
        }
    }

    /// Members of a class or interface, qualified as `Container.member`.
    fn members(&mut self, container: Node) {
        let Some(body) = container.child_by_field_name("body") else {
            return;
        };
        let class_name = container
            .child_by_field_name("name")
            .map(|n| self.text(n))
            .unwrap_or_else(|| "default".to_string());
        // Method decorators are siblings that precede the method in the class
        // body (field decorators are children of the field itself).
        let mut decorators = String::new();
        let mut first_decorator: Option<Node> = None;
        for member in body.named_children(&mut body.walk()) {
            let kind = match member.kind() {
                "decorator" => {
                    decorators.push_str(&self.text(member));
                    decorators.push(' ');
                    first_decorator.get_or_insert(member);
                    continue;
                }
                "method_definition" | "method_signature" | "abstract_method_signature" => {
                    Kind::Method
                }
                "public_field_definition" | "property_signature" | "field_definition" => {
                    Kind::Field
                }
                _ => {
                    decorators.clear();
                    first_decorator = None;
                    continue;
                }
            };
            // JavaScript's `field_definition` calls its name `property`.
            let Some(name) = member
                .child_by_field_name("name")
                .or_else(|| member.child_by_field_name("property"))
            else {
                continue;
            };
            let end = match kind {
                Kind::Method => member
                    .child_by_field_name("body")
                    .map_or(member.end_byte(), |b| b.start_byte()),
                _ => member
                    .child_by_field_name("type")
                    .unwrap_or(name)
                    .end_byte(),
            };
            let sig = std::mem::take(&mut decorators) + &self.slice(member.start_byte(), end);
            let qualified = format!("{class_name}.{}", self.text(name));
            let owned = match kind {
                Kind::Method => member.child_by_field_name("body"),
                _ => member.child_by_field_name("value"),
            };
            self.own_body(owned, &qualified);
            if matches!(member.kind(), "public_field_definition" | "field_definition")
                && let Some(ty) = self.field_type(member)
            {
                self.member_types.push(MemberType {
                    member: qualified.clone(),
                    type_name: ty,
                });
            }
            let start = first_decorator.take().unwrap_or(member);
            self.push(start, member, kind, qualified, Export::No, sig);
            if kind == Kind::Method && self.text(name) == "constructor" {
                self.parameter_properties(member, &class_name);
            }
        }
    }

    /// `constructor(private readonly users: UsersService)` declares a field
    /// `users`: record it as a field symbol and remember its type.
    fn parameter_properties(&mut self, ctor: Node, class_name: &str) {
        let Some(params) = ctor.child_by_field_name("parameters") else {
            return;
        };
        for param in params.named_children(&mut params.walk()) {
            if !matches!(param.kind(), "required_parameter" | "optional_parameter") {
                continue;
            }
            let has_modifier = param
                .named_children(&mut param.walk())
                .any(|c| c.kind() == "accessibility_modifier" || c.kind() == "override_modifier")
                || has_token(param, "readonly");
            let Some(pattern) = param.child_by_field_name("pattern") else {
                continue;
            };
            if !has_modifier || pattern.kind() != "identifier" {
                continue;
            }
            let ty = param.child_by_field_name("type");
            let end = ty.unwrap_or(pattern).end_byte();
            let qualified = format!("{class_name}.{}", self.text(pattern));
            if let Some(name) = ty.and_then(|t| self.annotated_type(t)) {
                self.member_types.push(MemberType {
                    member: qualified.clone(),
                    type_name: name,
                });
            }
            let sig = self.slice(param.start_byte(), end);
            self.push(param, param, Kind::Field, qualified, Export::No, sig);
        }
    }

    /// The type of a class field: its annotation, else what its initializer
    /// constructs (`= new Repo()`) or injects (`= inject(Svc)`).
    fn field_type(&self, field: Node) -> Option<String> {
        if let Some(ann) = field.child_by_field_name("type") {
            return self.annotated_type(ann);
        }
        let value = field.child_by_field_name("value")?;
        match value.kind() {
            "new_expression" => {
                let ctor = value.child_by_field_name("constructor")?;
                (ctor.kind() == "identifier").then(|| self.text(ctor))
            }
            "call_expression" => {
                let func = value.child_by_field_name("function")?;
                let arg = value.child_by_field_name("arguments")?.named_child(0)?;
                (self.text(func) == "inject" && arg.kind() == "identifier").then(|| self.text(arg))
            }
            _ => None,
        }
    }

    /// The class/interface name in a type annotation: `Svc`, `Repo<User>` →
    /// `Repo`, `Svc | null` → `Svc`. `None` for anything more complex.
    fn annotated_type(&self, annotation: Node) -> Option<String> {
        let ty = if annotation.kind() == "type_annotation" {
            annotation.named_child(0)?
        } else {
            annotation
        };
        match ty.kind() {
            "type_identifier" => Some(self.text(ty)),
            "generic_type" => ty.child_by_field_name("name").map(|n| self.text(n)),
            "union_type" => {
                let mut members = Vec::new();
                flatten_union(ty, &mut members);
                let real: Vec<Node> = members
                    .into_iter()
                    .filter(|m| !matches!(self.text(*m).as_str(), "null" | "undefined"))
                    .collect();
                match real[..] {
                    [only] => self.annotated_type(only),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Every call, `new`, and JSX component element in the file, attributed
    /// to the innermost symbol body containing it, deduplicated per
    /// (caller, callee, line): every call line is kept for the edit map.
    fn calls(&self, root: Node) -> Vec<Call> {
        let mut out: Vec<Call> = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            let callee = match node.kind() {
                "call_expression" => node
                    .child_by_field_name("function")
                    .and_then(|f| self.callee(f)),
                "new_expression" => node
                    .child_by_field_name("constructor")
                    .and_then(|c| self.callee(c))
                    .map(|c| format!("new {c}")),
                // Rendering a component is calling it: `<Sidebar />`, `<Card.Header>`.
                // Lowercase tags (`<div>`) are built-in elements, not symbols.
                "jsx_opening_element" | "jsx_self_closing_element" => node
                    .child_by_field_name("name")
                    .and_then(|n| self.callee(n))
                    .filter(|name| name.starts_with(|c: char| c.is_ascii_uppercase())),
                _ => None,
            };
            if let Some(callee) = callee {
                let caller = self.owner_of(node.start_byte());
                let line = node.start_position().row + 1;
                if seen.insert((caller.clone(), callee.clone(), line)) {
                    out.push(Call {
                        line,
                        caller,
                        callee,
                    });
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

    /// The innermost symbol whose body contains `byte`.
    fn owner_of(&self, byte: usize) -> Option<String> {
        self.bodies
            .iter()
            .filter(|(start, end, _)| *start <= byte && byte < *end)
            .min_by_key(|(start, end, _)| end - start)
            .map(|(_, _, name)| name.clone())
    }

    /// `foo`, `a.b`, `this.a.b` (at most three parts); anything else is `None`.
    fn callee(&self, node: Node) -> Option<String> {
        self.member_path(node).filter(|p| p != "this")
    }

    /// Dotted path of an identifier / `this` / member chain, at most three parts.
    fn member_path(&self, node: Node) -> Option<String> {
        let path = match node.kind() {
            "identifier" => self.text(node),
            "this" => "this".to_string(),
            "member_expression" => {
                let prop = node.child_by_field_name("property")?;
                if !matches!(
                    prop.kind(),
                    "property_identifier" | "private_property_identifier"
                ) {
                    return None;
                }
                let base = self.member_path(node.child_by_field_name("object")?)?;
                if base.matches('.').count() >= 2 {
                    return None;
                }
                format!("{base}.{}", self.text(prop))
            }
            _ => return None,
        };
        Some(path)
    }

    /// Decorators attached to an `export_statement` (they precede `export`).
    fn decorators_of(&self, export: Export) -> String {
        let Export::Yes(stmt) = export else {
            return String::new();
        };
        let mut out = String::new();
        for d in stmt.children_by_field_name("decorator", &mut stmt.walk()) {
            out.push_str(&self.text(d));
            out.push(' ');
        }
        out
    }

    /// The recorded span runs from the start of `first` to the end of `last`.
    fn push(
        &mut self,
        first: Node,
        last: Node,
        kind: Kind,
        name: String,
        export: Export,
        signature: String,
    ) {
        self.symbols.push(Symbol {
            kind,
            name,
            exported: matches!(export, Export::Yes(_)),
            lines: (first.start_position().row + 1, last.end_position().row + 1),
            bytes: (first.start_byte(), last.end_byte()),
            signature: truncate(signature),
        });
    }

    fn text(&self, node: Node) -> String {
        self.slice(node.start_byte(), node.end_byte())
    }

    /// Source bytes in `[start, end)` with whitespace collapsed.
    fn slice(&self, start: usize, end: usize) -> String {
        let raw = String::from_utf8_lossy(&self.src[start..end]);
        let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        collapsed.trim_end_matches(['=', ';', ' ']).to_string()
    }
}

fn import_name(imported: &str, local: &str) -> ImportName {
    ImportName {
        imported: imported.to_string(),
        local: local.to_string(),
    }
}

/// True if `node` has an anonymous child token with this text (`type`, `default`).
fn has_token(node: Node, token: &str) -> bool {
    node.children(&mut node.walk())
        .any(|c| !c.is_named() && c.kind() == token)
}

/// Contents of a string literal node, without quotes.
fn string_value(node: Node, src: &[u8]) -> String {
    let raw = String::from_utf8_lossy(&src[node.start_byte()..node.end_byte()]);
    raw.trim_matches(|c| c == '"' || c == '\'' || c == '`')
        .to_string()
}

/// Members of a (possibly nested) union type: `A | B | null`.
fn flatten_union<'t>(node: Node<'t>, out: &mut Vec<Node<'t>>) {
    for child in node.named_children(&mut node.walk()) {
        if child.kind() == "union_type" {
            flatten_union(child, out);
        } else {
            out.push(child);
        }
    }
}

/// Identifiers bound by a destructuring pattern. Default values (`a = 1`) and
/// property keys (`key: alias`) are not bindings and are skipped.
fn collect_bindings<'t>(node: Node<'t>, out: &mut Vec<Node<'t>>) {
    match node.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => out.push(node),
        "object_pattern" | "array_pattern" | "rest_pattern" => {
            for child in node.named_children(&mut node.walk()) {
                collect_bindings(child, out);
            }
        }
        "pair_pattern" => {
            if let Some(v) = node.child_by_field_name("value") {
                collect_bindings(v, out);
            }
        }
        "object_assignment_pattern" | "assignment_pattern" => {
            if let Some(l) = node.child_by_field_name("left") {
                collect_bindings(l, out);
            }
        }
        _ => {}
    }
}

/// The node a symbol's span should cover: the `export` statement if there is one.
fn outer<'t>(node: Node<'t>, export: Export<'t>) -> Node<'t> {
    match export {
        Export::Yes(stmt) => stmt,
        Export::No => node,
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
