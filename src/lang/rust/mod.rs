//! Rust adapter.
//!
//! Extracts items (functions, structs, enums, unions, traits, type aliases,
//! consts, statics, `macro_rules!`), inline modules and their items
//! (`tests.it_works`), `impl` and trait members (`Type.method`), struct
//! fields and their types, `use` declarations (and `pub use` re-exports), and
//! call sites, including calls written inside macro arguments.
//!
//! Module paths are `::`-separated as written (`crate::graph::build`); call
//! sites keep them too (`Type::new`, `crate::a::f`), while method calls on
//! `self` use the shared dotted form (`this.method`, `this.field.method`).
//! `Self` is replaced by the type of the enclosing `impl` or trait.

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
/// A `const`/`static` whose whole text is at most this long keeps its value
/// in the signature (`const LIST_MAX: usize = 25`).
const SHORT_CONST: usize = 80;
/// Methods that pass a value's type through (looking through `Option` and
/// `Result`): `x.as_ref().ok_or_else(..)?` is still an `x`.
const KEEPS_TYPE: &[&str] = &[
    "unwrap",
    "expect",
    "unwrap_or_default",
    "clone",
    "to_owned",
    "as_ref",
    "as_deref",
    "as_mut",
    "ok_or",
    "ok_or_else",
    "ok",
    "context",
    "with_context",
    "map_err",
    "lock",
    "read",
    "write",
    "borrow",
    "borrow_mut",
];
/// Wrappers looked through for a field's type: `Arc<Mutex<Repo>>` is a `Repo`.
const WRAPPERS: &[&str] = &[
    "Box", "Arc", "Rc", "Option", "RefCell", "Cell", "Mutex", "RwLock", "Weak",
];

pub struct Rust;

impl Adapter for Rust {
    fn name(&self) -> &'static str {
        "rust"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["rs"]
    }

    fn parse(&self, _path: &str, source: &[u8]) -> Result<Parsed> {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_rust::LANGUAGE.into())?;
        let tree = parser
            .parse(source, None)
            .context("tree-sitter returned no tree")?;
        let root = tree.root_node();
        let mut ex = Extractor {
            src: source,
            symbols: Vec::new(),
            imports: Vec::new(),
            member_types: Vec::new(),
            bodies: Vec::new(),
            self_types: Vec::new(),
            inline_mods: Vec::new(),
            locals: Vec::new(),
        };
        ex.items(root, "", 0);
        ex.locals(root);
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

    fn is_config_file(&self, path: &str) -> bool {
        // Crate names, `[lib]` paths and package roots steer resolution.
        path.rsplit('/').next() == Some("Cargo.toml")
    }

    fn export_keyword(&self) -> &'static str {
        // Visibility (`pub`, `pub(crate)`) is part of the signature already.
        ""
    }

    fn resolver<'a>(&self, files: &'a dyn ProjectFiles) -> Box<dyn ImportResolver + 'a> {
        Box::new(resolve::RustResolver::new(files))
    }
}

struct Extractor<'s> {
    src: &'s [u8],
    symbols: Vec<Symbol>,
    imports: Vec<Import>,
    member_types: Vec<MemberType>,
    /// Byte ranges of code owned by a symbol: `(start, end, symbol name)`.
    bodies: Vec<(usize, usize, String)>,
    /// `impl` and trait blocks: `(start, end, type)`, what `Self` means inside.
    self_types: Vec<(usize, usize, String)>,
    /// Inline `mod x { ... }` bodies, for counting how deep a path sits.
    inline_mods: Vec<(usize, usize)>,
    /// Typed local names (parameters and `let`s) in function bodies, for
    /// resolving `x.method()`: `(body start, body end, declared at, name, type)`.
    locals: Vec<(usize, usize, usize, String, String)>,
}

impl<'s> Extractor<'s> {
    /// Items in a source file or inline module body. `prefix` qualifies the
    /// names of inline-module items (`tests.`); `depth` counts inline modules.
    fn items(&mut self, container: Node, prefix: &str, depth: usize) {
        let mut attrs: Vec<Node> = Vec::new();
        for node in container.named_children(&mut container.walk()) {
            match node.kind() {
                "attribute_item" => {
                    attrs.push(node);
                    continue;
                }
                // Doc comments sit between attributes and items; keep collecting.
                "line_comment" | "block_comment" => continue,
                _ => {}
            }
            let attrs = std::mem::take(&mut attrs);
            let exported = depth == 0;
            match node.kind() {
                "use_declaration" => self.use_declaration(node, depth),
                "function_item" | "function_signature_item" => {
                    let name = self.name(node);
                    let sig = self.header(node, &attrs, node.child_by_field_name("body"));
                    let full = format!("{prefix}{name}");
                    self.own_body(node.child_by_field_name("body"), &full);
                    self.push(&attrs, node, Kind::Function, full, exported, sig);
                }
                "struct_item" | "union_item" => {
                    let name = self.name(node);
                    let body = node
                        .child_by_field_name("body")
                        .filter(|b| b.kind() == "field_declaration_list");
                    let sig = self.header(node, &attrs, body);
                    self.push(
                        &attrs,
                        node,
                        Kind::Class,
                        format!("{prefix}{name}"),
                        exported,
                        sig,
                    );
                    if let Some(body) = body {
                        self.fields(body, &name);
                    }
                }
                "enum_item" => self.simple(node, &attrs, Kind::Enum, prefix, exported),
                "trait_item" => {
                    let name = self.name(node);
                    self.simple(node, &attrs, Kind::Interface, prefix, exported);
                    self.self_types
                        .push((node.start_byte(), node.end_byte(), name.clone()));
                    self.members(node, &name);
                }
                "impl_item" => {
                    let Some(ty) = node
                        .child_by_field_name("type")
                        .and_then(|t| self.type_name(t))
                    else {
                        continue;
                    };
                    self.self_types
                        .push((node.start_byte(), node.end_byte(), ty.clone()));
                    self.members(node, &ty);
                }
                "const_item" | "static_item" => {
                    let name = self.name(node);
                    let whole = self.slice(node.start_byte(), node.end_byte());
                    let sig = if whole.len() <= SHORT_CONST {
                        self.test_attrs(&attrs) + &whole
                    } else {
                        let end = node
                            .child_by_field_name("type")
                            .map_or(node.end_byte(), |t| t.end_byte());
                        self.test_attrs(&attrs) + &self.slice(node.start_byte(), end)
                    };
                    self.push(
                        &attrs,
                        node,
                        Kind::Variable,
                        format!("{prefix}{name}"),
                        exported,
                        sig,
                    );
                }
                "type_item" => {
                    let sig = self.test_attrs(&attrs) + &self.text(node);
                    let name = self.name(node);
                    self.push(
                        &attrs,
                        node,
                        Kind::TypeAlias,
                        format!("{prefix}{name}"),
                        exported,
                        sig,
                    );
                }
                "macro_definition" => {
                    let name = self.name(node);
                    let sig = format!("macro_rules! {name}");
                    self.push(
                        &attrs,
                        node,
                        Kind::Function,
                        format!("{prefix}{name}"),
                        exported,
                        sig,
                    );
                }
                "mod_item" => {
                    let name = self.name(node);
                    match node.child_by_field_name("body") {
                        Some(body) => {
                            let full = format!("{prefix}{name}");
                            let sig = self.header(node, &attrs, Some(body));
                            self.push(&attrs, node, Kind::Namespace, full.clone(), exported, sig);
                            self.inline_mods.push((body.start_byte(), body.end_byte()));
                            self.items(body, &format!("{full}."), depth + 1);
                        }
                        // `mod foo;` links the file to its child module.
                        None if depth == 0 => self.imports.push(Import {
                            line: node.start_position().row + 1,
                            source: format!("self::{name}"),
                            names: Vec::new(),
                            reexport: false,
                            type_only: false,
                        }),
                        None => {}
                    }
                }
                _ => {}
            }
        }
    }

    /// An item whose signature is its header (everything before the body).
    fn simple(&mut self, node: Node, attrs: &[Node], kind: Kind, prefix: &str, exported: bool) {
        let name = self.name(node);
        let sig = self.header(node, attrs, node.child_by_field_name("body"));
        self.push(attrs, node, kind, format!("{prefix}{name}"), exported, sig);
    }

    /// Methods and associated consts of an `impl` or trait, as `Type.member`.
    fn members(&mut self, block: Node, ty: &str) {
        let Some(body) = block.child_by_field_name("body") else {
            return;
        };
        let mut attrs: Vec<Node> = Vec::new();
        for node in body.named_children(&mut body.walk()) {
            match node.kind() {
                "attribute_item" => {
                    attrs.push(node);
                    continue;
                }
                "line_comment" | "block_comment" => continue,
                _ => {}
            }
            let attrs = std::mem::take(&mut attrs);
            let kind = match node.kind() {
                "function_item" | "function_signature_item" => Kind::Method,
                "const_item" => Kind::Field,
                _ => continue,
            };
            let name = format!("{ty}.{}", self.name(node));
            let body = node.child_by_field_name("body");
            let sig = if kind == Kind::Method {
                self.own_body(body, &name);
                self.header(node, &attrs, body)
            } else {
                self.test_attrs(&attrs) + &self.text(node)
            };
            self.push(&attrs, node, kind, name, false, sig);
        }
    }

    /// Named struct fields, as `Struct.field`, with their types recorded for
    /// resolving `self.field.method()`.
    fn fields(&mut self, list: Node, owner: &str) {
        for field in list.named_children(&mut list.walk()) {
            if field.kind() != "field_declaration" {
                continue;
            }
            let (Some(name), Some(ty)) = (
                field.child_by_field_name("name"),
                field.child_by_field_name("type"),
            ) else {
                continue;
            };
            let qualified = format!("{owner}.{}", self.text(name));
            if let Some(type_name) = self.field_type(ty) {
                self.member_types.push(MemberType {
                    member: qualified.clone(),
                    type_name,
                });
            }
            let sig = self.slice(field.start_byte(), ty.end_byte());
            self.push(&[], field, Kind::Field, qualified, false, sig);
        }
    }

    // ---- use declarations ----

    fn use_declaration(&mut self, node: Node, depth: usize) {
        let Some(arg) = node.child_by_field_name("argument") else {
            return;
        };
        let reexport = node
            .named_children(&mut node.walk())
            .any(|c| c.kind() == "visibility_modifier");
        let mut out = Vec::new();
        self.use_tree(arg, &[], depth, &mut out);
        let line = node.start_position().row + 1;
        for (source, name) in out {
            self.imports.push(Import {
                line,
                source,
                names: vec![name],
                reexport,
                type_only: false,
            });
        }
    }

    /// Leaves of a use tree as `(module path, name)`: `use a::b::{c, d as e}`
    /// gives `(a::b, c)` and `(a::b, d as e)`. `x::{self}` and `use x;` import
    /// the module itself (`*` bound to its name); `x::*` is a glob (`*`, `*`).
    fn use_tree(
        &self,
        node: Node,
        prefix: &[String],
        depth: usize,
        out: &mut Vec<(String, ImportName)>,
    ) {
        match node.kind() {
            "use_list" => {
                for child in node.named_children(&mut node.walk()) {
                    self.use_tree(child, prefix, depth, out);
                }
            }
            "scoped_use_list" => {
                let mut prefix = prefix.to_vec();
                if let Some(path) = node.child_by_field_name("path") {
                    prefix.extend(self.path_segments(path));
                }
                if let Some(list) = node.child_by_field_name("list") {
                    self.use_tree(list, &prefix, depth, out);
                }
            }
            "use_wildcard" => {
                let mut full = prefix.to_vec();
                if let Some(path) = node.named_child(0) {
                    full.extend(self.path_segments(path));
                }
                let full = self.fix_path(full, depth);
                out.push((full.join("::"), name("*", "*")));
            }
            "use_as_clause" => {
                let (Some(path), Some(alias)) = (
                    node.child_by_field_name("path"),
                    node.child_by_field_name("alias"),
                ) else {
                    return;
                };
                let mut full = prefix.to_vec();
                full.extend(self.path_segments(path));
                self.use_leaf(full, Some(self.text(alias)), depth, out);
            }
            _ => {
                let mut full = prefix.to_vec();
                full.extend(self.path_segments(node));
                self.use_leaf(full, None, depth, out);
            }
        }
    }

    fn use_leaf(
        &self,
        full: Vec<String>,
        alias: Option<String>,
        depth: usize,
        out: &mut Vec<(String, ImportName)>,
    ) {
        let full = self.fix_path(full, depth);
        let Some((last, module)) = full.split_last() else {
            return;
        };
        if last == "self" {
            // `x::{self}`: the module `x`, bound to its own name.
            let Some(module_name) = module.last() else {
                return;
            };
            let local = alias.unwrap_or_else(|| module_name.clone());
            out.push((module.join("::"), name("*", &local)));
        } else if module.is_empty() {
            // `use foo;` (an external crate or a child module).
            let local = alias.unwrap_or_else(|| last.clone());
            out.push((last.clone(), name("*", &local)));
        } else {
            let local = alias.unwrap_or_else(|| last.clone());
            out.push((module.join("::"), name(last, &local)));
        }
    }

    /// Inside `depth` inline modules, the first `depth` `super`s stay in this
    /// file: they become `self`.
    fn fix_path(&self, mut segs: Vec<String>, depth: usize) -> Vec<String> {
        let supers = segs.iter().take_while(|s| *s == "super").count();
        if depth > 0 && supers > 0 {
            let in_file = supers.min(depth);
            segs.drain(..in_file);
            if supers <= depth {
                segs.insert(0, "self".to_string());
            }
        } else if depth > 0 && segs.first().is_some_and(|s| s == "self") {
            // `self::x` in an inline module: modules inside a file aren't
            // tracked separately, so it's the file's module.
        }
        segs
    }

    /// `a::b::c` → `[a, b, c]`; `::a` → `["", a]`. Unknown parts give `[]`.
    fn path_segments(&self, node: Node) -> Vec<String> {
        match node.kind() {
            "identifier" | "type_identifier" | "self" | "super" | "crate" | "metavariable" => {
                vec![self.text(node)]
            }
            "scoped_identifier" | "scoped_type_identifier" => {
                let mut segs = match node.child_by_field_name("path") {
                    Some(p) => self.path_segments(p),
                    None => vec![String::new()],
                };
                if let Some(n) = node.child_by_field_name("name") {
                    segs.push(self.text(n));
                }
                segs
            }
            // `Vec::<u8>::new`: the turbofish carries the type.
            "generic_type" | "generic_type_with_turbofish" => node
                .child_by_field_name("type")
                .map(|t| self.path_segments(t))
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    // ---- calls ----

    /// Every call, struct literal and macro invocation (plus calls written
    /// inside macro arguments), attributed to the innermost symbol body
    /// containing it, deduplicated per (caller, callee, line).
    fn calls(&self, root: Node) -> Vec<Call> {
        let mut out: Vec<Call> = Vec::new();
        let mut seen = HashSet::new();
        let mut add = |at: Node, callee: String| {
            let caller = self.owner_of(at.start_byte());
            let line = at.start_position().row + 1;
            if seen.insert((caller.clone(), callee.clone(), line)) {
                out.push(Call {
                    line,
                    caller,
                    callee,
                });
            }
        };
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            match node.kind() {
                "call_expression" => {
                    if let Some(c) = node
                        .child_by_field_name("function")
                        .and_then(|f| self.callee(f))
                    {
                        add(node, c);
                    }
                }
                // Building a struct is calling its constructor: `Edge { .. }`.
                "struct_expression" => {
                    if let Some(name) = node.child_by_field_name("name") {
                        let segs = self.path_segments(name);
                        if let Some(c) = self.path_callee(node, segs) {
                            add(node, c);
                        }
                    }
                }
                "macro_invocation" => {
                    if let Some(m) = node.child_by_field_name("macro") {
                        let segs = self.path_segments(m);
                        if let Some(c) = self.path_callee(node, segs) {
                            add(node, c);
                        }
                    }
                    for tree in node.named_children(&mut node.walk()) {
                        if tree.kind() == "token_tree" {
                            for (at, c) in self.token_tree_calls(tree) {
                                add(at, c);
                            }
                        }
                    }
                    continue; // token trees hold no parsed expressions
                }
                _ => {}
            }
            for i in (0..node.child_count()).rev() {
                if let Some(child) = node.child(i) {
                    stack.push(child);
                }
            }
        }
        out
    }

    /// The callee of a call expression's `function`.
    fn callee(&self, f: Node) -> Option<String> {
        match f.kind() {
            "identifier" | "scoped_identifier" => self.path_callee(f, self.path_segments(f)),
            "generic_function" => self.callee(f.child_by_field_name("function")?),
            // `self.m()`, `self.field.m()`, `local.m()`; other receivers are unknown.
            "field_expression" => {
                let field = self.text(f.child_by_field_name("field")?);
                let value = f.child_by_field_name("value")?;
                match value.kind() {
                    "self" => Some(format!("this.{field}")),
                    "field_expression"
                        if value
                            .child_by_field_name("value")
                            .is_some_and(|v| v.kind() == "self") =>
                    {
                        let inner = self.text(value.child_by_field_name("field")?);
                        Some(format!("this.{inner}.{field}"))
                    }
                    // `x.m()` on a typed parameter or `let`: `Type::m`.
                    "identifier" => {
                        let ty = self.local_type(&self.text(value), f.start_byte())?;
                        self.path_callee(f, vec![ty, field])
                    }
                    // `x.field.m()`: `Type.field::m`, through the field's type.
                    "field_expression" => {
                        let ty = self.field_access_type(value)?;
                        Some(format!("{ty}::{field}"))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// A path as a callee: `Self` replaced by the enclosing type, leading
    /// `super`s inside inline modules fixed, joined with `::`.
    fn path_callee(&self, at: Node, mut segs: Vec<String>) -> Option<String> {
        if segs.is_empty() || segs.iter().any(|s| s.is_empty() && segs.len() == 1) {
            return None;
        }
        if segs[0] == "Self" {
            segs[0] = self.self_type(at.start_byte())?;
        }
        let depth = self
            .inline_mods
            .iter()
            .filter(|(s, e)| *s <= at.start_byte() && at.start_byte() < *e)
            .count();
        let segs = self.fix_path(segs, depth);
        if segs.first().is_some_and(String::is_empty) {
            return Some(segs[1..].join("::"));
        }
        Some(segs.join("::"))
    }

    /// Calls inside a macro's token tree: `name(`, `a::b(`, `self.m(`,
    /// `name!(`. Nested token trees are scanned too.
    fn token_tree_calls<'t>(&self, tree: Node<'t>) -> Vec<(Node<'t>, String)> {
        let mut out = Vec::new();
        let mut stack = vec![tree];
        while let Some(tree) = stack.pop() {
            let mut tokens: Vec<Node> = Vec::new();
            for child in tree.children(&mut tree.walk()) {
                if child.kind() == "token_tree" {
                    if self.text(child).starts_with('(')
                        && let Some((at, callee)) = self.call_before(&tokens, child.start_byte())
                    {
                        out.push((at, callee));
                    }
                    stack.push(child);
                }
                tokens.push(child);
            }
        }
        out
    }

    /// The callee spelled by the tokens just before an argument list
    /// (`a::b`, `self.m`, `name!`), read backwards: name, separator, name...
    fn call_before<'t>(&self, tokens: &[Node<'t>], _at: usize) -> Option<(Node<'t>, String)> {
        let mut i = tokens.len();
        if i > 0 && tokens[i - 1].kind() == "!" {
            i -= 1; // a nested macro: `format!(`
        }
        let mut names: Vec<String> = Vec::new();
        let mut seps: Vec<&str> = Vec::new();
        let mut first: Option<Node> = None;
        while i > 0 {
            let t = tokens[i - 1];
            if !matches!(t.kind(), "identifier" | "self" | "super" | "crate") {
                break;
            }
            names.insert(0, self.text(t));
            first = Some(t);
            i -= 1;
            match tokens.get(i.wrapping_sub(1)).map(|s| s.kind()) {
                Some(sep @ ("::" | ".")) if i > 0 => {
                    seps.insert(0, sep);
                    i -= 1;
                }
                _ => break,
            }
        }
        let first = first?;
        // A separator with no name before it: `::a::b` or `expr.m`.
        let leading = seps.len() == names.len();
        if seps.contains(&".") {
            if leading || !seps.iter().all(|s| *s == ".") {
                return None;
            }
            if names[0] == "self" && (2..=3).contains(&names.len()) {
                return Some((first, format!("this.{}", names[1..].join("."))));
            }
            if let [var, method] = &names[..] {
                let ty = self.local_type(var, first.start_byte())?;
                return Some((first, self.path_callee(first, vec![ty, method.clone()])?));
            }
            // `state.hub.publish(` inside `tokio::select! { .. }`.
            if let [var, field, method] = &names[..] {
                let ty = self.local_type(var, first.start_byte())?;
                return (!ty.contains('.')).then(|| (first, format!("{ty}.{field}::{method}")));
            }
            return None;
        }
        let mut segs = names;
        if leading {
            segs.insert(0, String::new());
        }
        Some((first, self.path_callee(first, segs)?))
    }

    // ---- local types ----

    /// Record the types of every function's parameters and `let` bindings.
    fn locals(&mut self, root: Node) {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if node.kind() == "function_item"
                && let Some(body) = node.child_by_field_name("body")
            {
                let range = (body.start_byte(), body.end_byte());
                if let Some(params) = node.child_by_field_name("parameters") {
                    for param in params.named_children(&mut params.walk()) {
                        if param.kind() != "parameter" {
                            continue;
                        }
                        let (Some(pat), Some(ty)) = (
                            param.child_by_field_name("pattern"),
                            param.child_by_field_name("type"),
                        ) else {
                            continue;
                        };
                        let bound = match pat.kind() {
                            // `State(state): State<AppState>` binds the inner value.
                            "tuple_struct_pattern" => self.unwrapped(pat, ty),
                            _ => self.binding(pat).zip(self.field_type(ty)),
                        };
                        if let Some((name, ty)) = bound {
                            self.locals.push((range.0, range.1, range.0, name, ty));
                        }
                    }
                }
                self.lets(body, range);
            }
            for child in node.named_children(&mut node.walk()) {
                stack.push(child);
            }
        }
    }

    /// `let` bindings in a function body (not in nested functions).
    fn lets(&mut self, body: Node, range: (usize, usize)) {
        let mut stack = vec![body];
        while let Some(node) = stack.pop() {
            if node.kind() == "function_item" {
                continue;
            }
            if node.kind() == "let_declaration"
                && let Some(name) = node
                    .child_by_field_name("pattern")
                    .and_then(|p| self.binding(p))
            {
                let ty = match node.child_by_field_name("type") {
                    Some(t) => self.field_type(t),
                    None => node
                        .child_by_field_name("value")
                        .and_then(|v| self.value_type(v)),
                };
                if let Some(ty) = ty {
                    self.locals
                        .push((range.0, range.1, node.end_byte(), name, ty));
                }
            }
            for child in node.named_children(&mut node.walk()) {
                stack.push(child);
            }
        }
    }

    /// `Wrapper(x): Wrapper<T>` → `(x, T)`.
    fn unwrapped(&self, pat: Node, ty: Node) -> Option<(String, String)> {
        let inner: Vec<Node> = pat
            .named_children(&mut pat.walk())
            .filter(|c| Some(*c) != pat.child_by_field_name("type"))
            .collect();
        let [only] = inner[..] else {
            return None;
        };
        let name = self.binding(only)?;
        let ty = if ty.kind() == "reference_type" {
            ty.child_by_field_name("type")?
        } else {
            ty
        };
        if ty.kind() != "generic_type" {
            return None;
        }
        let args = ty.child_by_field_name("type_arguments")?;
        let first = args
            .named_children(&mut args.walk())
            .find(|a| a.kind() != "lifetime")?;
        Some((name, self.field_type(first)?))
    }

    /// The name a simple pattern binds: `x`, `mut x`.
    fn binding(&self, pat: Node) -> Option<String> {
        match pat.kind() {
            "identifier" => Some(self.text(pat)),
            "mut_pattern" => pat
                .named_children(&mut pat.walk())
                .find(|c| c.kind() == "identifier")
                .map(|c| self.text(c)),
            _ => None,
        }
    }

    /// The type a value probably has: `Type::new(..)`, `Type::load(..)?`,
    /// `Type::open(..).unwrap()`, `Type { .. }`. Constructors returning
    /// `Self` (or `Result<Self>`) are the common case; it's a guess.
    fn value_type(&self, v: Node) -> Option<String> {
        match v.kind() {
            "try_expression" | "parenthesized_expression" => self.value_type(v.named_child(0)?),
            "struct_expression" => {
                let segs = self.path_segments(v.child_by_field_name("name")?);
                let ty = segs.last()?.clone();
                self.concrete(ty, v.start_byte())
            }
            "call_expression" => {
                let f = v.child_by_field_name("function")?;
                match f.kind() {
                    "scoped_identifier" => {
                        let segs = self.path_segments(f);
                        let ty = segs.get(segs.len().checked_sub(2)?)?.clone();
                        ty.starts_with(|c: char| c.is_ascii_uppercase())
                            .then_some(())?;
                        self.concrete(ty, v.start_byte())
                    }
                    "field_expression" => {
                        let method = self.text(f.child_by_field_name("field")?);
                        KEEPS_TYPE.contains(&method.as_str()).then_some(())?;
                        self.value_type(f.child_by_field_name("value")?)
                    }
                    _ => None,
                }
            }
            "field_expression" => self.field_access_type(v),
            "reference_expression" => self.value_type(v.child_by_field_name("value")?),
            "identifier" => self.local_type(&self.text(v), v.start_byte()),
            _ => None,
        }
    }

    /// `x.field` on a typed local: `Type.field`, which the graph resolves
    /// through the struct's declared field types. One field deep.
    fn field_access_type(&self, v: Node) -> Option<String> {
        let base = v.child_by_field_name("value")?;
        let field = v.child_by_field_name("field")?;
        if base.kind() != "identifier" || field.kind() != "field_identifier" {
            return None;
        }
        let ty = self.local_type(&self.text(base), v.start_byte())?;
        (!ty.contains('.')).then(|| format!("{ty}.{}", self.text(field)))
    }

    /// `Self` as the enclosing type; other names as they are.
    fn concrete(&self, ty: String, at: usize) -> Option<String> {
        if ty == "Self" {
            self.self_type(at)
        } else {
            Some(ty)
        }
    }

    /// The type of local `name` at `byte`: the innermost function's latest
    /// binding of it before `byte`.
    fn local_type(&self, name: &str, byte: usize) -> Option<String> {
        self.locals
            .iter()
            .filter(|(s, e, at, n, _)| *s <= byte && byte < *e && *at <= byte && n == name)
            .min_by_key(|(s, e, at, _, _)| (e - s, std::cmp::Reverse(*at)))
            .map(|(_, _, _, _, t)| t.clone())
    }

    fn self_type(&self, byte: usize) -> Option<String> {
        self.self_types
            .iter()
            .filter(|(s, e, _)| *s <= byte && byte < *e)
            .min_by_key(|(s, e, _)| e - s)
            .map(|(_, _, t)| t.clone())
    }

    /// The innermost symbol whose body contains `byte`.
    fn owner_of(&self, byte: usize) -> Option<String> {
        self.bodies
            .iter()
            .filter(|(start, end, _)| *start <= byte && byte < *end)
            .min_by_key(|(start, end, _)| end - start)
            .map(|(_, _, name)| name.clone())
    }

    fn own_body(&mut self, body: Option<Node>, owner: &str) {
        if let Some(b) = body {
            self.bodies
                .push((b.start_byte(), b.end_byte(), owner.to_string()));
        }
    }

    // ---- types ----

    /// The type an `impl` is for: `Foo<T>` → `Foo`, `a::Foo` → `Foo`, `&Foo` → `Foo`.
    fn type_name(&self, node: Node) -> Option<String> {
        match node.kind() {
            "type_identifier" => Some(self.text(node)),
            "generic_type" | "reference_type" => self.type_name(node.child_by_field_name("type")?),
            "scoped_type_identifier" => node.child_by_field_name("name").map(|n| self.text(n)),
            _ => None,
        }
    }

    /// A field's type, looking through references and wrappers:
    /// `Arc<Mutex<Repo>>` → `Repo`, `&'a Index` → `Index`.
    fn field_type(&self, node: Node) -> Option<String> {
        match node.kind() {
            "reference_type" => self.field_type(node.child_by_field_name("type")?),
            "generic_type" => {
                let base = self.type_name(node.child_by_field_name("type")?)?;
                if WRAPPERS.contains(&base.as_str()) {
                    let args = node.child_by_field_name("type_arguments")?;
                    let first = args
                        .named_children(&mut args.walk())
                        .find(|a| a.kind() != "lifetime")?;
                    self.field_type(first)
                } else {
                    Some(base)
                }
            }
            _ => self.type_name(node),
        }
    }

    // ---- helpers ----

    fn name(&self, node: Node) -> String {
        node.child_by_field_name("name")
            .map_or_else(|| "_".to_string(), |n| self.text(n))
    }

    /// Test attributes (`#[test]`, `#[tokio::test]`, `#[cfg(test)]`) and the
    /// item's text up to `body`.
    fn header(&self, node: Node, attrs: &[Node], body: Option<Node>) -> String {
        let end = body.map_or(node.end_byte(), |b| b.start_byte());
        self.test_attrs(attrs) + &self.slice(node.start_byte(), end)
    }

    /// The attributes worth showing in a signature: the ones marking tests.
    /// Others (`derive`, `serde`, ...) are left out to keep signatures short.
    fn test_attrs(&self, attrs: &[Node]) -> String {
        let mut out = String::new();
        for a in attrs {
            let text = self.text(*a);
            if text.contains("test") {
                out.push_str(&text);
                out.push(' ');
            }
        }
        out
    }

    /// The recorded span runs from the first attribute to the end of `node`.
    fn push(
        &mut self,
        attrs: &[Node],
        node: Node,
        kind: Kind,
        name: String,
        exported: bool,
        signature: String,
    ) {
        let first = attrs.first().copied().unwrap_or(node);
        self.symbols.push(Symbol {
            kind,
            name,
            exported,
            lines: (first.start_position().row + 1, node.end_position().row + 1),
            bytes: (first.start_byte(), node.end_byte()),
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
        collapsed
            .trim_end_matches(['=', ';', ' ', '{'])
            .trim_end()
            .to_string()
    }
}

fn name(imported: &str, local: &str) -> ImportName {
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
