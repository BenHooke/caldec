//! C#.
//!
//! Types (classes, structs, interfaces, enums, records, delegates) and their
//! members, nested types qualified with their container. `using A.B;` brings
//! namespace `A.B` into scope, and a file's own namespace is always in scope:
//! namespaces aren't tied to paths in C#, so the resolver maps them to
//! directories by name (see `resolve`). Calls on a variable, parameter,
//! field or property with a declared type are written `Type::method`.

mod resolve;

use super::{Adapter, Call, Import, ImportName, ImportResolver, Kind, MemberType, Parsed, ProjectFiles, ScopeLocals, Symbol};
use anyhow::{Context, Result};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use tree_sitter::{Node, Parser};

const SIGNATURE_MAX: usize = 200;

pub struct CSharp;

impl Adapter for CSharp {
    fn name(&self) -> &'static str {
        "csharp"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["cs"]
    }

    fn parse(&self, _path: &str, source: &[u8]) -> Result<Parsed> {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_c_sharp::LANGUAGE.into())?;
        // Names and signatures are read from `source` itself: the
        // stand-in has the same length.
        let tree = parser.parse(async_as_name(source), None).context("tree-sitter returned no tree")?;
        let root = tree.root_node();
        let mut ex = Extractor { src: source, ..Extractor::default() };
        ex.items(root, None);
        // The file's own namespaces (and the directory it sits in).
        let mut own: Vec<String> = ex.namespaces.clone();
        if own.is_empty() {
            own.push(String::new());
        }
        for ns in own {
            ex.imports.push(Import {
                line: 1,
                source: format!("{}{ns}", resolve::OWN),
                names: vec![glob()],
                reexport: false,
                type_only: false,
            });
        }
        let calls = ex.calls(root);
        Ok(Parsed {
            symbols: ex.symbols,
            imports: ex.imports,
            calls,
            member_types: ex.member_types,
            error_lines: super::error_lines(root),
            ..Parsed::default()
        })
    }

    fn resolver<'a>(&self, files: &'a dyn ProjectFiles) -> Box<dyn ImportResolver + 'a> {
        Box::new(resolve::CSharpResolver::new(files))
    }

    fn export_keyword(&self) -> &'static str {
        ""
    }
}

fn glob() -> ImportName {
    ImportName { imported: "*".into(), local: "*".into() }
}

#[derive(Default)]
struct Extractor<'s> {
    src: &'s [u8],
    symbols: Vec<Symbol>,
    imports: Vec<Import>,
    member_types: Vec<MemberType>,
    namespaces: Vec<String>,
    bodies: Vec<(usize, usize, String)>,
    classes: Vec<(usize, usize, String)>,
    field_types: HashMap<String, HashMap<String, String>>,
    methods: HashMap<String, HashSet<String>>,
    /// Each function's typed locals, by scope node id (built on first use).
    locals: RefCell<HashMap<usize, Rc<ScopeLocals>>>,
}

impl Extractor<'_> {
    /// Usings, namespaces and type declarations in `parent`; `outer` is the
    /// enclosing type, if any.
    fn items(&mut self, parent: Node, outer: Option<&str>) {
        for node in parent.named_children(&mut parent.walk()) {
            match node.kind() {
                "using_directive" => self.using(node),
                "namespace_declaration" | "file_scoped_namespace_declaration" => {
                    if let Some(name) = node.child_by_field_name("name") {
                        let ns = self.text(name);
                        if !self.namespaces.contains(&ns) {
                            self.namespaces.push(ns);
                        }
                    }
                    match node.child_by_field_name("body") {
                        Some(body) => self.items(body, None),
                        // File-scoped: the declarations are its children.
                        None => self.items(node, None),
                    }
                }
                _ => self.declaration(node, outer),
            }
        }
    }

    fn using(&mut self, node: Node) {
        if node.children(&mut node.walk()).any(|c| c.kind() == "static") {
            return; // `using static`: members of a class, not resolved
        }
        let Some(target) = node.named_children(&mut node.walk()).filter(|c| matches!(c.kind(), "qualified_name" | "identifier")).last() else {
            return;
        };
        let target = self.text(target);
        let line = node.start_position().row + 1;
        let import = match node.child_by_field_name("name") {
            // `using Repo = A.B.UserRepo;`
            Some(alias) => {
                let Some((ns, class)) = target.rsplit_once('.') else {
                    return;
                };
                let class = class.split('<').next().unwrap_or(class).to_string();
                Import { line, source: ns.to_string(), names: vec![ImportName { imported: class, local: self.text(alias) }], reexport: false, type_only: false }
            }
            None => Import { line, source: target, names: vec![glob()], reexport: false, type_only: false },
        };
        // `global using`: in scope in every file of the project, which sees
        // it through this file (see `resolve`): it's passed on.
        let global = node.children(&mut node.walk()).any(|c| c.kind() == "global");
        self.imports.push(import.clone());
        if global {
            self.imports.push(Import { reexport: true, ..import });
        }
    }

    fn declaration(&mut self, node: Node, outer: Option<&str>) {
        let kind = match node.kind() {
            "class_declaration" | "struct_declaration" | "record_declaration" | "record_struct_declaration" => Kind::Class,
            "interface_declaration" => Kind::Interface,
            "enum_declaration" => Kind::Enum,
            "delegate_declaration" => Kind::TypeAlias,
            _ => return,
        };
        let Some(name) = node.child_by_field_name("name") else {
            return;
        };
        let qualified = qualify(outer, &self.text(name));
        let body = node.child_by_field_name("body");
        let end = body.map_or(node.end_byte(), |b| b.start_byte());
        let sig = self.slice(node.start_byte(), end);
        let exported = outer.is_none() || self.has_modifier(node, "static");
        // Partial classes repeat the declaration: keep each, they're all real.
        self.push(node, kind, qualified.clone(), exported, sig);
        if node.kind().starts_with("record")
            && let Some(params) = node.named_children(&mut node.walk()).find(|c| c.kind() == "parameter_list")
        {
            for p in params.named_children(&mut params.walk()) {
                if let (Some(ty), Some(n)) = (p.child_by_field_name("type"), p.child_by_field_name("name")) {
                    let short = self.text(n);
                    self.note_field(&qualified, &short, ty);
                    let sig = self.slice(p.start_byte(), p.end_byte());
                    self.push(p, Kind::Field, format!("{qualified}.{short}"), false, sig);
                }
            }
        }
        if let Some(body) = body {
            self.classes.push((body.start_byte(), body.end_byte(), qualified.clone()));
            self.members(body, &qualified);
        }
    }

    fn members(&mut self, body: Node, class: &str) {
        for member in body.named_children(&mut body.walk()) {
            match member.kind() {
                "method_declaration" | "constructor_declaration" | "destructor_declaration" | "operator_declaration" | "conversion_operator_declaration" => {
                    let short = match member.child_by_field_name("name") {
                        Some(n) => self.text(n),
                        None if member.kind() == "operator_declaration" => "operator".to_string(),
                        None => continue,
                    };
                    let short = if member.kind() == "destructor_declaration" { format!("~{short}") } else { short };
                    let qualified = format!("{class}.{short}");
                    let mbody = member.child_by_field_name("body");
                    let end = mbody.map_or(member.end_byte(), |b| b.start_byte());
                    if let Some(b) = mbody.or_else(|| member.named_children(&mut member.walk()).find(|c| c.kind() == "arrow_expression_clause")) {
                        self.bodies.push((b.start_byte(), b.end_byte(), qualified.clone()));
                    }
                    self.methods.entry(class.to_string()).or_default().insert(short);
                    let sig = self.slice(member.start_byte(), end).trim_end_matches("=>").trim_end().to_string();
                    if !self.symbols.iter().any(|s| s.name == qualified) {
                        let exported = self.has_modifier(member, "static");
                        self.push(member, Kind::Method, qualified, exported, sig);
                    }
                }
                "property_declaration" | "event_declaration" | "indexer_declaration" => {
                    let Some(n) = member.child_by_field_name("name") else {
                        continue;
                    };
                    let short = self.text(n);
                    if let Some(ty) = member.child_by_field_name("type") {
                        self.note_field(class, &short, ty);
                    }
                    let end = member.child_by_field_name("accessors").map_or(n.end_byte(), |a| a.start_byte());
                    let sig = self.slice(member.start_byte(), end);
                    let qualified = format!("{class}.{short}");
                    if let Some(a) = member.child_by_field_name("accessors") {
                        self.bodies.push((a.start_byte(), a.end_byte(), qualified.clone()));
                    }
                    let exported = self.has_modifier(member, "static");
                    self.push(member, Kind::Field, qualified, exported, sig);
                }
                "field_declaration" | "event_field_declaration" => {
                    let Some(decl) = member.named_children(&mut member.walk()).find(|c| c.kind() == "variable_declaration") else {
                        continue;
                    };
                    let ty = decl.child_by_field_name("type");
                    let exported = self.has_modifier(member, "static") || self.has_modifier(member, "const");
                    let declarators: Vec<Node> = decl.named_children(&mut decl.walk()).filter(|c| c.kind() == "variable_declarator").collect();
                    let single = declarators.len() == 1;
                    for d in declarators {
                        let Some(n) = d.child_by_field_name("name") else {
                            continue;
                        };
                        let short = self.text(n);
                        if let Some(t) = ty {
                            self.note_field(class, &short, t);
                        }
                        let head = ty.map_or(member.start_byte(), |t| t.end_byte());
                        let sig = format!("{} {short}", self.slice(member.start_byte(), head));
                        self.push(if single { member } else { d }, Kind::Field, format!("{class}.{short}"), exported, sig);
                    }
                }
                "enum_member_declaration" => {
                    if let Some(n) = member.child_by_field_name("name") {
                        let short = self.text(n);
                        let sig = self.slice(member.start_byte(), member.end_byte());
                        self.push(member, Kind::Field, format!("{class}.{short}"), true, sig);
                    }
                }
                _ => self.declaration(member, Some(class)),
            }
        }
    }

    fn note_field(&mut self, class: &str, field: &str, ty: Node) {
        if let Some(t) = self.type_name(ty) {
            self.field_types.entry(class.to_string()).or_default().insert(field.to_string(), t.clone());
            self.member_types.push(MemberType { member: format!("{class}.{field}"), type_name: t });
        }
    }

    /// The type a declaration names: `Repo`, `Repo<T>`, `A.B.Repo`, `Repo?`.
    fn type_name(&self, ty: Node) -> Option<String> {
        match ty.kind() {
            "identifier" => Some(self.text(ty)),
            "generic_name" => ty.named_child(0).map(|n| self.text(n)),
            "qualified_name" => ty.child_by_field_name("name").and_then(|n| self.type_name(n)),
            "nullable_type" => ty.child_by_field_name("type").and_then(|t| self.type_name(t)),
            _ => None,
        }
    }

    fn has_modifier(&self, node: Node, word: &str) -> bool {
        node.named_children(&mut node.walk()).any(|c| c.kind() == "modifier" && self.text(c) == word)
    }

    fn calls(&self, root: Node) -> Vec<Call> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            let callee = match node.kind() {
                "invocation_expression" => node.child_by_field_name("function").and_then(|f| self.callee(node, f)),
                "object_creation_expression" => node.child_by_field_name("type").and_then(|t| self.type_name(t)).map(|t| format!("new {t}")),
                _ => None,
            };
            if let Some(callee) = callee {
                let caller = innermost(&self.bodies, node.start_byte());
                let line = node.start_position().row + 1;
                if seen.insert((caller.clone(), callee.clone(), line)) {
                    out.push(Call { line, caller, callee });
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

    fn callee(&self, call: Node, f: Node) -> Option<String> {
        let class = innermost(&self.classes, call.start_byte());
        let own = |name: &str| class.as_deref().is_some_and(|c| self.methods.get(c).is_some_and(|m| m.contains(name)));
        let field_type = |name: &str| class.as_deref().and_then(|c| self.field_types.get(c)?.get(name).cloned());
        match f.kind() {
            "identifier" | "generic_name" => {
                let name = self.simple_name(f)?;
                Some(if own(&name) { format!("this.{name}") } else { name })
            }
            "member_access_expression" => {
                let name = self.simple_name(f.child_by_field_name("name")?)?;
                let object = f.child_by_field_name("expression")?;
                let is_this = |n: Node| n.kind() == "this" || self.text(n) == "this";
                if is_this(object) {
                    return Some(format!("this.{name}"));
                }
                match object.kind() {
                    "identifier" => {
                        let var = self.text(object);
                        match self.local_type(call, &var).or_else(|| field_type(&var)) {
                            Some(t) => Some(format!("{t}::{name}")),
                            None => Some(format!("{var}.{name}")),
                        }
                    }
                    // `this._repo.Save()`
                    "member_access_expression" if object.child_by_field_name("expression").is_some_and(is_this) => {
                        let field = self.text(object.child_by_field_name("name")?);
                        Some(format!("{}::{name}", field_type(&field)?))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn simple_name(&self, n: Node) -> Option<String> {
        match n.kind() {
            "identifier" => Some(self.text(n)),
            "generic_name" => n.named_child(0).map(|c| self.text(c)),
            _ => None,
        }
    }

    /// The declared type of local or parameter `var` in the member around `at`.
    fn local_type(&self, at: Node, var: &str) -> Option<String> {
        let mut scope = at.parent();
        while let Some(s) = scope {
            if matches!(s.kind(), "method_declaration" | "constructor_declaration" | "local_function_statement" | "accessor_declaration") {
                if let Some(params) = s.child_by_field_name("parameters") {
                    for p in params.named_children(&mut params.walk()) {
                        if p.child_by_field_name("name").is_some_and(|n| self.text(n) == var) {
                            return p.child_by_field_name("type").and_then(|t| self.type_name(t));
                        }
                    }
                }
                return self.scope_locals(s).type_before(var, at.start_byte());
            }
            scope = s.parent();
        }
        None
    }

    fn scope_locals(&self, s: Node) -> Rc<ScopeLocals> {
        if let Some(l) = self.locals.borrow().get(&s.id()) {
            return l.clone();
        }
        let l = Rc::new(ScopeLocals::collect(s, |n, add| {
            if n.kind() != "variable_declaration" {
                return;
            }
            let ty = n.child_by_field_name("type");
            for d in n.named_children(&mut n.walk()).filter(|c| c.kind() == "variable_declarator") {
                let Some(name) = d.child_by_field_name("name") else { continue };
                let declared = ty.and_then(|t| self.type_name(t));
                // `var u = new User()`: the constructed type.
                let inferred = || {
                    d.named_children(&mut d.walk())
                        .find(|c| c.kind() == "object_creation_expression")
                        .and_then(|c| c.child_by_field_name("type"))
                        .and_then(|t| self.type_name(t))
                };
                add(self.text(name), declared.or_else(inferred));
            }
        }));
        self.locals.borrow_mut().insert(s.id(), l.clone());
        l
    }

    fn push(&mut self, node: Node, kind: Kind, name: String, exported: bool, signature: String) {
        self.symbols.push(Symbol {
            kind,
            name,
            exported,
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
        raw.split_whitespace().collect::<Vec<_>>().join(" ").trim_end_matches(['=', ';', ' ']).to_string()
    }
}

/// `source` with `async` used as a name (`bool async`, `F(async, 1)`, a
/// common test parameter) swapped for a same-length identifier: the
/// grammar reads it as the start of an async lambda, and error recovery
/// can then lose the whole file. As a modifier or before a lambda it is
/// followed by a name, `(` or `delegate`, and is kept.
fn async_as_name(source: &[u8]) -> Vec<u8> {
    let mut out = source.to_vec();
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'@';
    let mut i = 0;
    while let Some(at) = source[i..].windows(5).position(|w| w == b"async").map(|p| p + i) {
        i = at + 5;
        if at > 0 && word(source[at - 1]) || source.get(i).copied().is_some_and(word) {
            continue;
        }
        let next = source[i..].iter().copied().find(|b| !b.is_ascii_whitespace());
        if next.is_some_and(|b| b",);.:=?&|!^+-*/%<>]}".contains(&b)) {
            out[at..i].copy_from_slice(b"asyn_");
        }
    }
    out
}

fn qualify(outer: Option<&str>, name: &str) -> String {
    match outer {
        Some(o) => format!("{o}.{name}"),
        None => name.to_string(),
    }
}

fn innermost(spans: &[(usize, usize, String)], byte: usize) -> Option<String> {
    spans.iter().filter(|(s, e, _)| *s <= byte && byte < *e).min_by_key(|(s, e, _)| e - s).map(|(_, _, n)| n.clone())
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
