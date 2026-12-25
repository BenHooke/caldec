//! C and C++, one adapter: the C++ grammar extends C's, so the syntax trees
//! share their node kinds. `.c` files are read as C, the C++ extensions as
//! C++, and a `.h` header as C++ only when it uses C++ syntax.
//!
//! Symbols: functions (definitions and prototypes), macros, globals,
//! structs, unions, enums, typedefs, classes and their members (`Class.m`,
//! also for out-of-class definitions `void Class::m() {}`). Namespaces don't
//! qualify names. `#include "x.h"` brings everything in `x.h` into scope,
//! and before it the matching source file (`x.c`, `x.cpp`), so a call lands
//! on a function's definition rather than its prototype. Calls on a
//! variable, parameter or field with a declared class type are written
//! `Type::method`.

mod resolve;

use super::{Adapter, Call, Import, ImportName, ImportResolver, Kind, MemberType, Parsed, ProjectFiles, ScopeLocals, Symbol};
use anyhow::{Context, Result};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use tree_sitter::{Node, Parser};

const SIGNATURE_MAX: usize = 200;

/// C++ source and header extensions.
pub(crate) const CPP_EXTENSIONS: &[&str] = &["cc", "cpp", "cxx", "c++", "hh", "hpp", "hxx", "h++", "ipp", "tpp", "inl"];

pub struct C;

impl Adapter for C {
    fn name(&self) -> &'static str {
        "c"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["c", "h", "cc", "cpp", "cxx", "c++", "hh", "hpp", "hxx", "h++", "ipp", "tpp", "inl"]
    }

    fn parse(&self, path: &str, source: &[u8]) -> Result<Parsed> {
        let ext = path.rsplit('.').next().unwrap_or("");
        let cpp = CPP_EXTENSIONS.contains(&ext) || (ext == "h" && looks_like_cpp(source));
        let language: tree_sitter::Language = if cpp { tree_sitter_cpp::LANGUAGE.into() } else { tree_sitter_c::LANGUAGE.into() };
        let mut parser = Parser::new();
        parser.set_language(&language)?;
        // Names and signatures are read from `source` itself: the blanked
        // copy has the same length.
        let tree = parser.parse(blank_macro_lines(source, cpp), None).context("tree-sitter returned no tree")?;
        let root = tree.root_node();
        let mut ex = Extractor { src: source, ..Extractor::default() };
        ex.items(root, None);
        // A header passes on what it includes: `#include` is textual.
        if is_header(ext) {
            let again: Vec<Import> = ex.imports.iter().map(|i| Import { reexport: true, ..i.clone() }).collect();
            ex.imports.extend(again);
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
        Box::new(resolve::CResolver::new(files))
    }

    fn export_keyword(&self) -> &'static str {
        ""
    }
}

/// `source` with lines the grammar can't use turned into spaces (offsets
/// and line numbers are unchanged), since error recovery around them can
/// lose the declarations nearby:
/// - a line that is only an all-caps macro name (`ABSL_NAMESPACE_BEGIN`,
///   `Q_OBJECT`), except in an enum's braces (its constants) or after a
///   line of code ending in `,`, `(` or `=` (an argument, a value);
/// - in C, the C++-only branch of `#ifdef __cplusplus` (and the directives
///   of that group): its `extern "C" {` or `namespace` leaves braces that
///   don't balance.
fn blank_macro_lines(source: &[u8], cpp: bool) -> Vec<u8> {
    // Open `#if` groups: `Some(blanking)` for a `__cplusplus` test.
    let mut groups: Vec<Option<bool>> = Vec::new();
    let mut out = source.to_vec();
    let mut start = 0;
    let mut prev_end: Option<u8> = None;
    // Inside `enum … {`, or after `enum …` with its `{` still to come.
    let (mut in_enum, mut enum_pending) = (false, false);
    // The previous line was a directive ending in `\`.
    let mut continued = false;
    while start < source.len() {
        let end = source[start..].iter().position(|&b| b == b'\n').map_or(source.len(), |i| start + i);
        let line = source[start..end].trim_ascii();
        let mut blank = false;
        let in_directive = continued || line.starts_with(b"#");
        continued = in_directive && line.ends_with(b"\\");
        if continued || in_directive && !line.starts_with(b"#") {
            // A directive's continuation lines: not code, never blanked.
        } else if let Some(directive) = line.strip_prefix(b"#") {
            let words: Vec<&[u8]> = directive.split(|b| b.is_ascii_whitespace()).filter(|w| !w.is_empty()).collect();
            let rest: Vec<u8> = words.iter().skip(1).flat_map(|w| w.iter().copied()).collect();
            let cplus_test = |positive: bool| -> Option<bool> {
                if cpp {
                    return None;
                }
                let blanking = match words.first().copied() {
                    Some(b"ifdef") if rest == b"__cplusplus" => positive,
                    Some(b"ifndef") if rest == b"__cplusplus" => !positive,
                    Some(b"if") if rest == b"defined(__cplusplus)" || rest == b"defined__cplusplus" => positive,
                    Some(b"if") if rest == b"!defined(__cplusplus)" => !positive,
                    _ => return None,
                };
                Some(blanking)
            };
            match words.first().copied() {
                Some(b"if" | b"ifdef" | b"ifndef") => {
                    let group = cplus_test(true);
                    blank = group.is_some();
                    groups.push(group);
                }
                Some(b"else") => {
                    if let Some(Some(blanking)) = groups.last_mut() {
                        *blanking = !*blanking;
                        blank = true;
                    }
                }
                // Another condition: no longer a plain `__cplusplus` test;
                // its branches stay as they are from here on.
                Some(b"elif" | b"elifdef" | b"elifndef") => {
                    if let Some(group @ Some(_)) = groups.last_mut() {
                        *group = None;
                        // `#elif` after a blanked `#if`: make it the `#if`.
                        out[start..end].copy_from_slice(&rewrite_elif(&source[start..end]));
                    }
                }
                Some(b"endif") => {
                    blank = matches!(groups.pop(), Some(Some(_)));
                }
                _ => {}
            }
        }
        if groups.contains(&Some(true)) {
            blank = true;
        }
        let is_macro = line.len() > 2
            && line[0].is_ascii_uppercase()
            && line.contains(&b'_')
            && line.iter().all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
        if is_macro && !in_directive && !in_enum && !matches!(prev_end, Some(b',' | b'(' | b'=')) {
            blank = true;
        }
        if blank {
            for b in &mut out[start..end] {
                if !b.is_ascii_whitespace() {
                    *b = b' ';
                }
            }
        }
        let code = without_comment(line);
        if !is_comment(line) && !in_directive && !code.is_empty() {
            if code.starts_with(b"}") {
                in_enum = false;
            }
            if has_word(code, b"enum") {
                enum_pending = true;
            }
            if enum_pending && code.ends_with(b"{") {
                (in_enum, enum_pending) = (true, false);
            } else if enum_pending && code.ends_with(b";") {
                enum_pending = false; // `enum e;`, `enum e x;`
            }
            prev_end = code.last().copied();
        }
        start = end + 1;
    }
    out
}

fn is_comment(line: &[u8]) -> bool {
    line.starts_with(b"//") || line.starts_with(b"/*") || line.starts_with(b"*")
}

fn has_word(line: &[u8], word: &[u8]) -> bool {
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    line.windows(word.len()).enumerate().any(|(i, w)| {
        w == word && (i == 0 || !ident(line[i - 1])) && line.get(i + word.len()).is_none_or(|&b| !ident(b))
    })
}

/// `line` without a trailing `// …` or `/* … */` comment.
fn without_comment(line: &[u8]) -> &[u8] {
    let cut = line.windows(2).position(|w| w == b"//" || w == b"/*").unwrap_or(line.len());
    line[..cut].trim_ascii_end()
}


/// `#elif X` as `#if X  `, `#elifdef X` as `#ifdef X  ` (same length).
fn rewrite_elif(line: &[u8]) -> Vec<u8> {
    let mut out = line.to_vec();
    if let Some(at) = out.windows(4).position(|w| w == b"elif") {
        out.drain(at..at + 2);
        out.extend_from_slice(b"  ");
    }
    out
}

fn is_header(ext: &str) -> bool {
    matches!(ext, "h" | "hh" | "hpp" | "hxx" | "h++" | "ipp" | "tpp" | "inl")
}

/// A header that uses C++: classes, namespaces, templates, access labels,
/// or a `name::name` path, on a line of code (not a comment).
fn looks_like_cpp(source: &[u8]) -> bool {
    let text = String::from_utf8_lossy(source);
    let mut in_comment = false;
    text.lines().map(str::trim_start).any(|l| {
        let code = !in_comment && !l.starts_with("//") && !l.starts_with('*') && !l.starts_with("/*");
        if l.contains("/*") && !l.contains("*/") {
            in_comment = true;
        } else if in_comment && l.contains("*/") {
            in_comment = false;
        }
        code && (["class ", "namespace ", "template<", "template <", "public:", "private:", "protected:", "using namespace"]
            .iter()
            .any(|p| l.starts_with(p))
            || has_path(l))
    })
}

/// `a::b` outside quotes.
fn has_path(line: &str) -> bool {
    let b = line.as_bytes();
    let mut quoted = false;
    for i in 0..b.len() {
        match b[i] {
            b'"' => quoted = !quoted,
            b':' if !quoted && b.get(i + 1) == Some(&b':') => {
                let before = i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] == b'>');
                let after = b.get(i + 2).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_' || *c == b'~');
                if after && (before || i == 0 || b[i - 1] == b' ' || b[i - 1] == b'(') {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

#[derive(Default)]
struct Extractor<'s> {
    src: &'s [u8],
    symbols: Vec<Symbol>,
    imports: Vec<Import>,
    member_types: Vec<MemberType>,
    /// Function bodies: `(start, end, qualified name)`.
    bodies: Vec<(usize, usize, String)>,
    /// Class → field → declared class type.
    field_types: HashMap<String, HashMap<String, String>>,
    /// Class → method short names (declared or defined in this file).
    methods: HashMap<String, HashSet<String>>,
    /// Each function's typed locals, by scope node id (built on first use).
    locals: RefCell<HashMap<usize, Rc<ScopeLocals>>>,
}

impl Extractor<'_> {
    /// Declarations in a file, namespace, `extern "C"` block or `#if` branch;
    /// `class` is set inside a class body.
    fn items(&mut self, parent: Node, class: Option<&str>) {
        for node in parent.named_children(&mut parent.walk()) {
            self.item(node, class);
        }
    }

    fn item(&mut self, node: Node, class: Option<&str>) {
        match node.kind() {
            "preproc_include" => self.include(node),
            "preproc_def" | "preproc_function_def" => {
                let Some(name) = node.child_by_field_name("name") else {
                    return;
                };
                let kind = if node.kind() == "preproc_function_def" { Kind::Function } else { Kind::Variable };
                let end = node.child_by_field_name("value").map_or(node.end_byte(), |v| v.start_byte());
                let sig = self.slice(node.start_byte(), end);
                self.push(node, node, kind, self.text(name), true, sig);
            }
            // An ERROR node too: without a preprocessor, an `extern "C" {`
            // split across `#ifdef __cplusplus` can turn a whole include
            // guard into one, with the declarations inside still intact.
            "preproc_if" | "preproc_ifdef" | "preproc_else" | "preproc_elif" | "preproc_elifdef" | "linkage_specification" | "declaration_list" | "ERROR" => {
                if let Some(body) = node.child_by_field_name("body") {
                    self.items(body, class);
                } else {
                    self.items(node, class);
                }
            }
            "namespace_definition" => {
                if let Some(body) = node.child_by_field_name("body") {
                    self.items(body, None);
                }
            }
            "template_declaration" => {
                // The templated declaration is its last named child.
                if let Some(inner) = node.named_children(&mut node.walk()).last() {
                    let before = self.symbols.len();
                    self.item(inner, class);
                    // Its span and signature start at `template<…>`.
                    for s in &mut self.symbols[before..] {
                        if s.bytes.0 == inner.start_byte() {
                            s.bytes.0 = node.start_byte();
                            s.lines.0 = node.start_position().row + 1;
                        }
                    }
                }
            }
            "function_definition" => self.function(node, node.child_by_field_name("declarator"), class, true),
            "declaration" | "field_declaration" => self.declaration(node, class),
            "type_definition" => self.typedef(node),
            "struct_specifier" | "union_specifier" | "class_specifier" | "enum_specifier" => {
                self.record(node, node, None);
            }
            "alias_declaration" => {
                if let Some(name) = node.child_by_field_name("name") {
                    let sig = self.slice(node.start_byte(), node.end_byte());
                    let qualified = qualify(class, &self.text(name));
                    self.push(node, node, Kind::TypeAlias, qualified, class.is_none(), sig);
                }
            }
            _ => {}
        }
    }

    fn include(&mut self, node: Node) {
        let Some(path) = node.child_by_field_name("path") else {
            return;
        };
        let raw = self.text(path);
        let line = node.start_position().row + 1;
        // `"x.h"` is the project's; `<x.h>` may be too (with -I), or the system's.
        let spec = match raw.chars().next() {
            Some('"') => raw.trim_matches('"').to_string(),
            Some('<') => format!("<{}>", raw.trim_matches(['<', '>'])),
            _ => return,
        };
        let glob = || vec![ImportName { imported: "*".into(), local: "*".into() }];
        // The matching source file first: definitions win over prototypes.
        self.imports.push(Import { line, source: format!("{}{spec}", resolve::IMPL), names: glob(), reexport: false, type_only: false });
        self.imports.push(Import { line, source: spec, names: glob(), reexport: false, type_only: false });
    }

    /// A function definition or prototype; `declarator` holds its name.
    fn function(&mut self, node: Node, declarator: Option<Node>, class: Option<&str>, defined: bool) {
        let Some(fdecl) = declarator.and_then(|d| find_function_declarator(d)) else {
            // `int x = 1;` at the top level, or a field: not a function.
            if !defined {
                self.variable(node, declarator, class);
            }
            return;
        };
        let Some(name_node) = fdecl.child_by_field_name("declarator") else {
            return;
        };
        let (owner, short) = self.split_name(name_node, class);
        let qualified = qualify(owner.as_deref(), &short);
        let body = node.child_by_field_name("body");
        let end = body.map_or(node.end_byte(), |b| b.start_byte());
        if let Some(b) = body {
            self.bodies.push((b.start_byte(), b.end_byte(), qualified.clone()));
        }
        if let Some(o) = &owner {
            self.methods.entry(o.clone()).or_default().insert(short.clone());
        }
        let sig = self.slice(node.start_byte(), end);
        let kind = if owner.is_some() { Kind::Method } else { Kind::Function };
        let exported = owner.is_none() && !self.has_storage(node, "static");
        // A prototype after the definition (or twice) adds nothing.
        if !defined && self.symbols.iter().any(|s| s.name == qualified) {
            return;
        }
        self.push(node, node, kind, qualified, exported, sig);
    }

    /// `Class::method` (out-of-class definition), `~Class`, `operator==`, or
    /// a plain name; `class` when declared inside a class body.
    fn split_name(&self, node: Node, class: Option<&str>) -> (Option<String>, String) {
        if node.kind() == "qualified_identifier" {
            let full = self.text(node);
            let parts: Vec<&str> = full.split("::").map(str::trim).collect();
            if parts.len() >= 2 {
                let owner = parts[parts.len() - 2];
                // `ns::f` (a namespace) vs `Class::f`: classes are capitalized,
                // or the owner names a class known here.
                let is_class = owner.starts_with(|c: char| c.is_ascii_uppercase())
                    || self.symbols.iter().any(|s| s.name == owner && s.kind == Kind::Class);
                let short = parts[parts.len() - 1].to_string();
                return (is_class.then(|| owner.split('<').next().unwrap_or(owner).to_string()), short);
            }
        }
        (class.map(str::to_string), self.text(node))
    }

    /// A declaration: prototypes, globals, fields, and any struct, union,
    /// enum or class it defines (`struct S { … } s;`).
    fn declaration(&mut self, node: Node, class: Option<&str>) {
        if let Some(ty) = node.child_by_field_name("type")
            && matches!(ty.kind(), "struct_specifier" | "union_specifier" | "class_specifier" | "enum_specifier")
            && ty.child_by_field_name("body").is_some()
        {
            self.record(ty, ty, None);
        }
        let declarators: Vec<Node> = node.children_by_field_name("declarator", &mut node.walk()).collect();
        for d in declarators {
            if find_function_declarator(d).is_some() {
                self.function(node, Some(d), class, false);
            } else {
                self.variable(node, Some(d), class);
            }
        }
    }

    /// A global variable or a field.
    fn variable(&mut self, node: Node, declarator: Option<Node>, class: Option<&str>) {
        let Some(d) = declarator else {
            return;
        };
        let Some(name) = innermost_name(d) else {
            return;
        };
        let short = self.text(name);
        let qualified = qualify(class, &short);
        let ty = node.child_by_field_name("type");
        if let (Some(c), Some(t)) = (class, ty.and_then(|t| self.type_name(t))) {
            self.field_types.entry(c.to_string()).or_default().insert(short.clone(), t.clone());
            self.member_types.push(MemberType { member: qualified.clone(), type_name: t });
        }
        if node.kind() == "declaration" && self.has_storage(node, "extern") && class.is_none() {
            // `extern int x;` declares a global defined elsewhere.
            if self.symbols.iter().any(|s| s.name == qualified) {
                return;
            }
        }
        let value = if d.kind() == "init_declarator" { d.child_by_field_name("value") } else { None };
        let end = value.map_or(d.end_byte(), |v| v.start_byte());
        let head = ty.map_or(node.start_byte(), |t| t.end_byte());
        let sig = format!("{} {}", self.slice(node.start_byte(), head), self.slice(d.start_byte(), end).trim_end_matches('=').trim());
        let kind = if class.is_some() { Kind::Field } else { Kind::Variable };
        let exported = class.is_none() && !self.has_storage(node, "static");
        if self.symbols.iter().any(|s| s.name == qualified && s.kind == kind) {
            return;
        }
        self.push(node, node, kind, qualified, exported, sig);
    }

    /// `typedef struct { … } Name;`, `typedef int Id;`.
    fn typedef(&mut self, node: Node) {
        let ty = node.child_by_field_name("type");
        for d in node.children_by_field_name("declarator", &mut node.walk()) {
            let Some(name) = innermost_name(d) else {
                continue;
            };
            let name = self.text(name);
            match ty {
                Some(t) if matches!(t.kind(), "struct_specifier" | "union_specifier" | "enum_specifier") && t.child_by_field_name("body").is_some() => {
                    self.record(node, t, Some(name));
                }
                _ => {
                    let sig = self.slice(node.start_byte(), node.end_byte());
                    self.push(node, node, Kind::TypeAlias, name, true, sig);
                }
            }
        }
    }

    /// A struct, union, enum or class with a body. `span` is the node to
    /// cover (the typedef around it, if any); `alias` its typedef name.
    fn record(&mut self, span: Node, spec: Node, alias: Option<String>) {
        let Some(body) = spec.child_by_field_name("body") else {
            return;
        };
        let tag = spec.child_by_field_name("name").map(|n| self.text(n));
        let Some(name) = alias.clone().or(tag.clone()) else {
            return; // anonymous
        };
        let name = name.split('<').next().unwrap_or(&name).to_string();
        let kind = match spec.kind() {
            "enum_specifier" => Kind::Enum,
            _ => Kind::Class,
        };
        let sig = self.slice(span.start_byte(), body.start_byte());
        self.push(span, span, kind, name.clone(), true, sig);
        if kind == Kind::Enum {
            for e in body.named_children(&mut body.walk()) {
                if e.kind() == "enumerator"
                    && let Some(n) = e.child_by_field_name("name")
                {
                    let sig = self.slice(e.start_byte(), e.end_byte());
                    self.push(e, e, Kind::Field, format!("{name}.{}", self.text(n)), true, sig);
                }
            }
            return;
        }
        self.items(body, Some(&name));
    }

    fn has_storage(&self, node: Node, word: &str) -> bool {
        node.named_children(&mut node.walk())
            .any(|c| c.kind() == "storage_class_specifier" && self.text(c) == word)
    }

    /// The class a type names: `Repo`, `Repo<T>`, `ns::Repo`, `struct repo`.
    fn type_name(&self, ty: Node) -> Option<String> {
        let name = match ty.kind() {
            "type_identifier" => self.text(ty),
            "template_type" => self.text(ty.child_by_field_name("name")?),
            "qualified_identifier" => {
                let t = self.text(ty);
                t.rsplit("::").next()?.split('<').next()?.trim().to_string()
            }
            "struct_specifier" | "class_specifier" | "union_specifier" => self.text(ty.child_by_field_name("name")?),
            _ => return None,
        };
        Some(name)
    }

    fn calls(&self, root: Node) -> Vec<Call> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            let callee = match node.kind() {
                "call_expression" => node.child_by_field_name("function").and_then(|f| self.callee(node, f)),
                "new_expression" => node.child_by_field_name("type").and_then(|t| self.type_name(t)).map(|t| format!("new {t}")),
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
        let caller = innermost(&self.bodies, call.start_byte());
        let class = caller.as_deref().and_then(|c| c.rsplit_once('.')).map(|(c, _)| c.to_string());
        match f.kind() {
            "identifier" => {
                let name = self.text(f);
                let own = class.as_deref().is_some_and(|c| self.methods.get(c).is_some_and(|m| m.contains(&name)));
                Some(if own { format!("this.{name}") } else { name })
            }
            // `Class::f()`: a static member; `ns::f()`: the function `f`.
            "qualified_identifier" => {
                let t = self.text(f);
                let parts: Vec<&str> = t.split("::").map(|p| p.split('<').next().unwrap_or(p).trim()).collect();
                let n = parts.len();
                if n >= 2 && parts[n - 2].starts_with(|c: char| c.is_ascii_uppercase()) {
                    Some(format!("{}::{}", parts[n - 2], parts[n - 1]))
                } else {
                    parts.last().map(|p| p.to_string())
                }
            }
            // `obj.m()`, `ptr->m()`, `this->m()`.
            "field_expression" => {
                let arg = f.child_by_field_name("argument")?;
                let field = self.text(f.child_by_field_name("field")?);
                match arg.kind() {
                    "this" => Some(format!("this.{field}")),
                    "identifier" => {
                        let var = self.text(arg);
                        let ty = self
                            .local_type(call, &var)
                            .or_else(|| class.as_deref().and_then(|c| self.field_types.get(c)?.get(&var).cloned()))?;
                        Some(format!("{ty}::{field}"))
                    }
                    "field_expression" => {
                        // `this->repo->save()`
                        let inner = arg.child_by_field_name("argument")?;
                        let member = self.text(arg.child_by_field_name("field")?);
                        if inner.kind() != "this" {
                            return None;
                        }
                        let ty = class.as_deref().and_then(|c| self.field_types.get(c)?.get(&member).cloned())?;
                        Some(format!("{ty}::{field}"))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The declared class type of a local or parameter `var` in the
    /// function around `at`.
    fn local_type(&self, at: Node, var: &str) -> Option<String> {
        let mut scope = at.parent();
        while let Some(s) = scope {
            if s.kind() == "function_definition" {
                if let Some(fdecl) = s.child_by_field_name("declarator").and_then(find_function_declarator)
                    && let Some(params) = fdecl.child_by_field_name("parameters")
                {
                    for p in params.named_children(&mut params.walk()) {
                        if p.child_by_field_name("declarator").and_then(innermost_name).is_some_and(|n| self.text(n) == var) {
                            return p.child_by_field_name("type").and_then(|t| self.type_name(t));
                        }
                    }
                }
                if let Some(l) = self.locals.borrow().get(&s.id()) {
                    return l.type_before(var, at.start_byte());
                }
                let l = Rc::new(ScopeLocals::collect(s, |n, add| {
                    if n.kind() == "declaration" {
                        for d in n.children_by_field_name("declarator", &mut n.walk()) {
                            if let Some(x) = innermost_name(d) {
                                add(self.text(x), n.child_by_field_name("type").and_then(|t| self.type_name(t)));
                            }
                        }
                    }
                }));
                self.locals.borrow_mut().insert(s.id(), l.clone());
                return l.type_before(var, at.start_byte());
            }
            scope = s.parent();
        }
        None
    }

    fn push(&mut self, first: Node, last: Node, kind: Kind, name: String, exported: bool, signature: String) {
        // Preprocessor lines own their newline: end on the line before it.
        let end = last.end_position();
        let end_row = if end.column == 0 && end.row > first.start_position().row { end.row - 1 } else { end.row };
        self.symbols.push(Symbol {
            kind,
            name,
            exported,
            lines: (first.start_position().row + 1, end_row + 1),
            bytes: (first.start_byte(), last.end_byte()),
            signature: truncate(signature),
        });
    }

    fn text(&self, node: Node) -> String {
        String::from_utf8_lossy(&self.src[node.start_byte()..node.end_byte()]).into_owned()
    }

    fn slice(&self, start: usize, end: usize) -> String {
        let raw = String::from_utf8_lossy(&self.src[start..end]);
        raw.split_whitespace().collect::<Vec<_>>().join(" ").trim_end_matches(['=', ';', ' ', '{']).to_string()
    }
}

fn qualify(owner: Option<&str>, name: &str) -> String {
    match owner {
        Some(o) => format!("{o}.{name}"),
        None => name.to_string(),
    }
}

/// The `function_declarator` inside a declarator (through pointers,
/// references and parentheses), if it declares a function.
fn find_function_declarator(d: Node) -> Option<Node> {
    match d.kind() {
        "function_declarator" => {
            // `int (*fp)(int)`: a pointer to a function is a variable.
            let inner = d.child_by_field_name("declarator")?;
            if inner.kind() == "parenthesized_declarator" {
                return None;
            }
            Some(d)
        }
        "pointer_declarator" | "reference_declarator" | "attributed_declarator" => {
            d.child_by_field_name("declarator").or_else(|| d.named_children(&mut d.walk()).last()).and_then(find_function_declarator)
        }
        _ => None,
    }
}

/// The identifier a declarator declares: `x` in `*x`, `x[3]`, `x = 1`.
fn innermost_name(d: Node) -> Option<Node> {
    match d.kind() {
        "identifier" | "field_identifier" | "type_identifier" | "qualified_identifier" | "destructor_name" | "operator_name" => Some(d),
        _ => d
            .child_by_field_name("declarator")
            .or_else(|| d.named_children(&mut d.walk()).find(|c| c.kind().ends_with("declarator") || c.kind().ends_with("identifier")))
            .and_then(innermost_name),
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
