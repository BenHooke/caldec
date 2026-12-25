//! Java.
//!
//! Types (classes, interfaces, enums, records, annotations) and their members,
//! nested types qualified with their container (`Outer.Inner.method`).
//! Imports name a class (`a.b.C`), a package (`a.b.*`) or a static member;
//! classes of the file's own package are in scope without an import, so the
//! package is imported as a glob. Calls on a variable, parameter or field
//! with a declared type are written `Type::method`, so they resolve through
//! that type's class.

mod resolve;

use super::{Adapter, Call, Import, ImportName, ImportResolver, Kind, MemberType, Parsed, ProjectFiles, ScopeLocals, Symbol};
use anyhow::{Context, Result};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use tree_sitter::{Node, Parser};

const SIGNATURE_MAX: usize = 200;

pub struct Java;

impl Adapter for Java {
    fn name(&self) -> &'static str {
        "java"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["java"]
    }

    fn parse(&self, _path: &str, source: &[u8]) -> Result<Parsed> {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_java::LANGUAGE.into())?;
        let tree = parser.parse(source, None).context("tree-sitter returned no tree")?;
        let root = tree.root_node();
        let mut ex = Extractor { src: source, ..Extractor::default() };
        let mut package = String::new();
        for node in root.named_children(&mut root.walk()) {
            match node.kind() {
                "package_declaration" => {
                    if let Some(name) = node.named_children(&mut node.walk()).find(|c| matches!(c.kind(), "scoped_identifier" | "identifier")) {
                        package = ex.text(name);
                    }
                }
                "import_declaration" => ex.import(node),
                _ => ex.declaration(node, None),
            }
        }
        // The file's own package: its classes need no import.
        ex.imports.push(Import {
            line: 1,
            source: if package.is_empty() { "*".into() } else { format!("{package}.*") },
            names: vec![glob()],
            reexport: false,
            type_only: false,
        });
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
        Box::new(resolve::JavaResolver::new(files))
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
    /// Method and constructor bodies: `(start, end, qualified name)`.
    bodies: Vec<(usize, usize, String)>,
    /// Class (qualified) → its fields' declared types.
    field_types: HashMap<String, HashMap<String, String>>,
    /// Class (qualified) → its methods' short names.
    methods: HashMap<String, HashSet<String>>,
    /// Class bodies: `(start, end, qualified class)`.
    classes: Vec<(usize, usize, String)>,
    /// Each function's typed locals, by scope node id (built on first use).
    locals: RefCell<HashMap<usize, Rc<ScopeLocals>>>,
}

impl Extractor<'_> {
    fn import(&mut self, node: Node) {
        let is_static = node.children(&mut node.walk()).any(|c| c.kind() == "static");
        let wildcard = node.named_children(&mut node.walk()).any(|c| c.kind() == "asterisk");
        let Some(path) = node.named_children(&mut node.walk()).find(|c| matches!(c.kind(), "scoped_identifier" | "identifier")) else {
            return;
        };
        let path = self.text(path);
        let line = node.start_position().row + 1;
        let (source, names) = match (is_static, wildcard) {
            (false, false) => {
                let name = path.rsplit('.').next().unwrap_or(&path).to_string();
                (path.clone(), vec![ImportName { imported: name.clone(), local: name }])
            }
            (false, true) => (format!("{path}.*"), vec![glob()]),
            // `import static a.b.C.max`: the member `C.max` of class `a.b.C`.
            (true, false) => {
                let Some((class_path, member)) = path.rsplit_once('.') else {
                    return;
                };
                let class = class_path.rsplit('.').next().unwrap_or(class_path);
                (class_path.to_string(), vec![ImportName { imported: format!("{class}.{member}"), local: member.to_string() }])
            }
            (true, true) => (path.clone(), vec![glob()]),
        };
        self.imports.push(Import { line, source, names, reexport: false, type_only: false });
    }

    /// A type declaration and its members, under `outer` when nested.
    fn declaration(&mut self, node: Node, outer: Option<&str>) {
        let kind = match node.kind() {
            "class_declaration" | "record_declaration" => Kind::Class,
            "interface_declaration" | "annotation_type_declaration" => Kind::Interface,
            "enum_declaration" => Kind::Enum,
            _ => return,
        };
        let Some(name) = node.child_by_field_name("name") else {
            return;
        };
        let qualified = match outer {
            Some(o) => format!("{o}.{}", self.text(name)),
            None => self.text(name),
        };
        let body = node.child_by_field_name("body");
        let end = body.map_or(node.end_byte(), |b| b.start_byte());
        let sig = self.slice(node.start_byte(), end);
        // Top-level types are visible to their package (and beyond if public);
        // static members can be imported.
        let exported = outer.is_none() || self.is_static(node);
        self.push(node, kind, qualified.clone(), exported, sig);
        // A record's components are its fields.
        if node.kind() == "record_declaration"
            && let Some(params) = node.child_by_field_name("parameters")
        {
            for p in params.named_children(&mut params.walk()) {
                if let (Some(ty), Some(n)) = (p.child_by_field_name("type"), p.child_by_field_name("name")) {
                    let field = format!("{qualified}.{}", self.text(n));
                    self.note_field(&qualified, &self.text(n), ty);
                    let sig = self.slice(p.start_byte(), p.end_byte());
                    self.push(p, Kind::Field, field, false, sig);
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
                "method_declaration" | "constructor_declaration" | "compact_constructor_declaration" | "annotation_type_element_declaration" => {
                    let Some(name) = member.child_by_field_name("name") else {
                        continue;
                    };
                    let short = self.text(name);
                    let qualified = format!("{class}.{short}");
                    let mbody = member.child_by_field_name("body");
                    let end = mbody.map_or(member.end_byte(), |b| b.start_byte());
                    if let Some(b) = mbody {
                        self.bodies.push((b.start_byte(), b.end_byte(), qualified.clone()));
                    }
                    self.methods.entry(class.to_string()).or_default().insert(short);
                    let sig = self.slice(member.start_byte(), end);
                    let exported = self.is_static(member);
                    if !self.symbols.iter().any(|s| s.name == qualified) {
                        self.push(member, Kind::Method, qualified, exported, sig);
                    }
                }
                "field_declaration" | "constant_declaration" => {
                    let Some(ty) = member.child_by_field_name("type") else {
                        continue;
                    };
                    let exported = self.is_static(member) || member.kind() == "constant_declaration";
                    for decl in member.children_by_field_name("declarator", &mut member.walk()) {
                        let Some(n) = decl.child_by_field_name("name") else {
                            continue;
                        };
                        let short = self.text(n);
                        self.note_field(class, &short, ty);
                        let end = decl.child_by_field_name("value").map_or(decl.end_byte(), |v| v.start_byte());
                        // The modifiers and type, then this declarator's name.
                        let sig = format!("{} {}", self.slice(member.start_byte(), ty.end_byte()), self.slice(decl.start_byte(), end));
                        let span = if member.children_by_field_name("declarator", &mut member.walk()).count() == 1 { member } else { decl };
                        if let Some(v) = decl.child_by_field_name("value") {
                            self.bodies.push((v.start_byte(), v.end_byte(), format!("{class}.{short}")));
                        }
                        self.push(span, Kind::Field, format!("{class}.{short}"), exported, sig);
                    }
                }
                "enum_constant" => {
                    if let Some(n) = member.child_by_field_name("name") {
                        let sig = self.text(n);
                        self.push(member, Kind::Field, format!("{class}.{sig}"), true, sig);
                    }
                }
                // An enum's methods and fields come after its constants.
                "enum_body_declarations" => self.members(member, class),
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

    /// The class named by a type: `Repo`, `Repo<User>` → `Repo`, `a.b.Repo`
    /// → `Repo`. `None` for primitives and arrays.
    fn type_name(&self, ty: Node) -> Option<String> {
        match ty.kind() {
            "type_identifier" => Some(self.text(ty)),
            "generic_type" => ty.named_child(0).and_then(|t| self.type_name(t)),
            "scoped_type_identifier" => ty.named_children(&mut ty.walk()).last().map(|t| self.text(t)),
            _ => None,
        }
    }

    fn is_static(&self, node: Node) -> bool {
        node.named_children(&mut node.walk())
            .find(|c| c.kind() == "modifiers")
            .is_some_and(|m| m.children(&mut m.walk()).any(|c| c.kind() == "static"))
    }

    /// Method calls and `new`, attributed to the enclosing method. A call on
    /// a name with a declared type (local, parameter, field) is written
    /// `Type::method`; an unqualified call to a method of the enclosing
    /// class is `this.method`.
    fn calls(&self, root: Node) -> Vec<Call> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            let callee = match node.kind() {
                "method_invocation" => self.invocation(node),
                "object_creation_expression" => node
                    .child_by_field_name("type")
                    .and_then(|t| self.type_name(t))
                    .map(|t| format!("new {t}")),
                _ => None,
            };
            if let Some(callee) = callee {
                let caller = self.owner(node.start_byte());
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

    fn invocation(&self, node: Node) -> Option<String> {
        let name = self.text(node.child_by_field_name("name")?);
        let class = self.class_at(node.start_byte());
        let Some(object) = node.child_by_field_name("object") else {
            // `helper()`: a method of this class (or inherited), else a static import.
            let own = class.as_deref().is_some_and(|c| self.methods.get(c).is_some_and(|m| m.contains(&name)));
            return Some(if own { format!("this.{name}") } else { name });
        };
        let typed = |var: &str| -> Option<String> {
            self.local_type(node, var)
                .or_else(|| class.as_deref().and_then(|c| self.field_types.get(c)?.get(var).cloned()))
        };
        match object.kind() {
            "this" => Some(format!("this.{name}")),
            "identifier" => {
                let var = self.text(object);
                match typed(&var) {
                    Some(t) => Some(format!("{t}::{name}")),
                    // `Util.max()`: a class name.
                    None => Some(format!("{var}.{name}")),
                }
            }
            "field_access" => {
                let base = object.child_by_field_name("object")?;
                let field = self.text(object.child_by_field_name("field")?);
                if base.kind() == "this" {
                    let t = class.as_deref().and_then(|c| self.field_types.get(c)?.get(&field).cloned())?;
                    return Some(format!("{t}::{name}"));
                }
                None
            }
            _ => None,
        }
    }

    /// The declared type of local variable or parameter `var` in the method
    /// around `at`: the nearest declaration before it.
    fn local_type(&self, at: Node, var: &str) -> Option<String> {
        let mut scope = at.parent();
        while let Some(s) = scope {
            if matches!(s.kind(), "method_declaration" | "constructor_declaration" | "lambda_expression") {
                if let Some(params) = s.child_by_field_name("parameters") {
                    for p in params.named_children(&mut params.walk()) {
                        if p.child_by_field_name("name").is_some_and(|n| self.text(n) == var) {
                            return p.child_by_field_name("type").and_then(|t| self.type_name(t));
                        }
                    }
                }
                return self.declared_in(s, var, at.start_byte());
            }
            scope = s.parent();
        }
        None
    }

    /// A `Type var = …` (or `for (Type var : …)`) in `scope` before `before`.
    fn declared_in(&self, scope: Node, var: &str, before: usize) -> Option<String> {
        if let Some(l) = self.locals.borrow().get(&scope.id()) {
            return l.type_before(var, before);
        }
        let l = Rc::new(ScopeLocals::collect(scope, |n, add| match n.kind() {
            "local_variable_declaration" => {
                let ty = n.child_by_field_name("type");
                for d in n.children_by_field_name("declarator", &mut n.walk()) {
                    if let Some(name) = d.child_by_field_name("name") {
                        add(self.text(name), ty.and_then(|t| self.type_name(t)));
                    }
                }
            }
            "enhanced_for_statement" | "catch_formal_parameter" | "resource" => {
                if let Some(name) = n.child_by_field_name("name") {
                    add(self.text(name), n.child_by_field_name("type").and_then(|t| self.type_name(t)));
                }
            }
            _ => {}
        }));
        self.locals.borrow_mut().insert(scope.id(), l.clone());
        l.type_before(var, before)
    }

    fn owner(&self, byte: usize) -> Option<String> {
        innermost(&self.bodies, byte)
    }

    fn class_at(&self, byte: usize) -> Option<String> {
        innermost(&self.classes, byte)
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

fn innermost(spans: &[(usize, usize, String)], byte: usize) -> Option<String> {
    spans
        .iter()
        .filter(|(s, e, _)| *s <= byte && byte < *e)
        .min_by_key(|(s, e, _)| e - s)
        .map(|(_, _, n)| n.clone())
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
