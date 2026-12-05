//! Rust: symbol extraction, imports and calls, and resolution into the graph.

use caldec::graph;
use caldec::lang::{Parsed, adapter_for};
use caldec::project::Project;
use caldec::query::{self, Index, Opts, Target};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn parse(src: &str) -> Parsed {
    let parsed = adapter_for("src/lib.rs")
        .expect("adapter")
        .parse("src/lib.rs", src.as_bytes())
        .unwrap();
    assert!(parsed.error_lines.is_empty(), "syntax errors in {src}");
    parsed
}

/// (kind, name, signature)
fn symbols(src: &str) -> Vec<(&'static str, String, String)> {
    parse(src)
        .symbols
        .into_iter()
        .map(|s| (s.kind.code(), s.name, s.signature))
        .collect()
}

fn s(kind: &'static str, name: &str, sig: &str) -> (&'static str, String, String) {
    (kind, name.into(), sig.into())
}

#[test]
fn items_members_and_fields() {
    let src = r#"
/// Docs aren't part of the signature.
#[derive(Debug, Clone)]
pub struct Repo<T> {
    pub items: Vec<T>,
    index: Arc<Mutex<Index>>,
}

pub(crate) enum Kind { A, B }

impl<T: Clone> Repo<T> {
    pub const MAX: usize = 3;
    /// Makes one.
    pub fn new() -> Self { Self { items: vec![], index: todo!() } }
    fn len(&self) -> usize { self.items.len() }
}

impl fmt::Display for Repo<u8> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result { Ok(()) }
}

pub trait Store {
    fn get(&self, id: u32) -> Option<String>;
    fn has(&self, id: u32) -> bool { self.get(id).is_some() }
}

pub fn free(a: u32) -> u32 { a }
const LIMIT: usize = 25;
static NAMES: &[&str] = &["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o"];
pub type Map = HashMap<String, Repo<u8>>;
macro_rules! check { () => {} }
mod decl;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn it_works() { free(1); }
}
"#;
    assert_eq!(
        symbols(src),
        vec![
            s("class", "Repo", "pub struct Repo<T>"),
            s("field", "Repo.items", "pub items: Vec<T>"),
            s("field", "Repo.index", "index: Arc<Mutex<Index>>"),
            s("enum", "Kind", "pub(crate) enum Kind"),
            s("field", "Repo.MAX", "pub const MAX: usize = 3"),
            s("method", "Repo.new", "pub fn new() -> Self"),
            s("method", "Repo.len", "fn len(&self) -> usize"),
            s(
                "method",
                "Repo.fmt",
                "fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result"
            ),
            s("iface", "Store", "pub trait Store"),
            s(
                "method",
                "Store.get",
                "fn get(&self, id: u32) -> Option<String>"
            ),
            s("method", "Store.has", "fn has(&self, id: u32) -> bool"),
            s("fn", "free", "pub fn free(a: u32) -> u32"),
            s("var", "LIMIT", "const LIMIT: usize = 25"),
            s("var", "NAMES", "static NAMES: &[&str]"),
            s("type", "Map", "pub type Map = HashMap<String, Repo<u8>>"),
            s("fn", "check", "macro_rules! check"),
            s("ns", "tests", "#[cfg(test)] mod tests"),
            s("fn", "tests.it_works", "#[test] fn it_works()"),
        ]
    );
    let p = parse(src);
    // Spans start at the first attribute, not at doc comments.
    let repo = &p.symbols[0];
    assert_eq!(repo.lines, (3, 7));
    // Wrappers are looked through for field types.
    let types: Vec<(&str, &str)> = p
        .member_types
        .iter()
        .map(|m| (m.member.as_str(), m.type_name.as_str()))
        .collect();
    assert_eq!(types, vec![("Repo.items", "Vec"), ("Repo.index", "Index")]);
    // Module-level items are importable; members aren't on their own.
    assert!(
        p.symbols
            .iter()
            .find(|s| s.name == "free")
            .unwrap()
            .exported
    );
    assert!(
        !p.symbols
            .iter()
            .find(|s| s.name == "Repo.new")
            .unwrap()
            .exported
    );
    assert!(
        !p.symbols
            .iter()
            .find(|s| s.name == "tests.it_works")
            .unwrap()
            .exported
    );
}

/// (source, [(imported, local)], reexport)
type ImportRow = (String, Vec<(String, String)>, bool);

#[test]
fn use_declarations() {
    let p = parse(
        "use crate::graph::{self, Edge as E, build::*};
use super::x;
use std::fmt;
pub use self::inner::Thing;
use serde;
mod tests { use super::*; use super::super::up; }
mod child;",
    );
    let imports: Vec<ImportRow> = p
        .imports
        .iter()
        .map(|i| {
            (
                i.source.clone(),
                i.names
                    .iter()
                    .map(|n| (n.imported.clone(), n.local.clone()))
                    .collect(),
                i.reexport,
            )
        })
        .collect();
    let n = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert_eq!(
        imports,
        vec![
            ("crate::graph".into(), vec![n("*", "graph")], false),
            ("crate::graph".into(), vec![n("Edge", "E")], false),
            ("crate::graph::build".into(), vec![n("*", "*")], false),
            ("super".into(), vec![n("x", "x")], false),
            ("std".into(), vec![n("fmt", "fmt")], false),
            ("self::inner".into(), vec![n("Thing", "Thing")], true),
            ("serde".into(), vec![n("*", "serde")], false),
            // Inside `mod tests`, the first `super` is this file.
            ("self".into(), vec![n("*", "*")], false),
            ("super".into(), vec![n("up", "up")], false),
            // `mod child;` links the file to the module.
            ("self::child".into(), vec![], false),
        ]
    );
}

#[test]
fn calls_including_paths_self_and_macros() {
    let p = parse(
        r#"
impl Repo {
    fn run(&self) {
        Self::helper();
        Repo::new();
        crate::graph::build::compute(1);
        self.items.find();
        self.save();
        other.method();
        foo::<u8>();
        let _ = Edge { a: 1 };
        assert_eq!(bar(1), m::baz(2), "{}", self.check());
        println!("{}", format!("{}", inner(3)));
    }
}
fn top() { helper() }
"#,
    );
    let calls: Vec<(Option<&str>, &str)> = p
        .calls
        .iter()
        .map(|c| (c.caller.as_deref(), c.callee.as_str()))
        .collect();
    let run = Some("Repo.run");
    for want in [
        (run, "Repo::helper"),
        (run, "Repo::new"),
        (run, "crate::graph::build::compute"),
        (run, "this.items.find"),
        (run, "this.save"),
        (run, "foo"),
        (run, "Edge"),
        (run, "assert_eq"),
        (run, "bar"),
        (run, "m::baz"),
        (run, "this.check"),
        (run, "format"),
        (run, "inner"),
        (Some("top"), "helper"),
    ] {
        assert!(calls.contains(&want), "missing {want:?} in {calls:?}");
    }
    // Methods on other receivers can't be resolved: not recorded.
    assert!(
        !calls.iter().any(|(_, c)| c.contains("method")),
        "{calls:?}"
    );
}

// ---- resolution ----

fn write(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
}

fn project(files: &[(&str, &str)]) -> (TempDir, Project) {
    let tmp = TempDir::new().unwrap();
    let p = Project::init(tmp.path()).unwrap().0;
    for (path, contents) in files {
        write(&tmp.path().join(path), contents);
    }
    caldec::index::run(&p).unwrap();
    (tmp, p)
}

fn edges(p: &Project) -> Vec<(&'static str, String, String)> {
    graph::load(p)
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|e| (e.kind.code(), e.from, e.to))
        .collect()
}

fn has(p: &Project, kind: &'static str, from: &str, to: &str) -> bool {
    edges(p).contains(&(kind, from.to_string(), to.to_string()))
}

fn crate_files() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "Cargo.toml",
            "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = \"1\"\n",
        ),
        (
            "src/lib.rs",
            "pub mod graph;\npub mod query;\nmod util;\npub use graph::Edge;\n",
        ),
        (
            "src/graph/mod.rs",
            "mod build;\npub use build::compute;\n#[derive(Clone)]\npub struct Edge { pub to: String }\nimpl Edge {\n    pub fn new() -> Self { Self { to: String::new() } }\n}\n",
        ),
        (
            "src/graph/build.rs",
            "use super::Edge;\npub fn compute() -> Vec<Edge> { vec![Edge::new()] }\nfn private_helper() {}\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn works() { compute(); private_helper(); local(); }\n    fn local() {}\n}\n",
        ),
        ("src/util.rs", "pub fn shout() {}\n"),
        (
            "src/query.rs",
            "use crate::graph::{self, Edge};\nuse crate::util;\nuse std::collections::HashMap;\npub struct Index { edges: Vec<Edge>, cache: Option<Box<Cache>> }\npub struct Cache;\nimpl Cache { pub fn get(&self) {} }\nimpl Index {\n    pub fn load() -> Self { let e = graph::compute(); util::shout(); crate::graph::build::compute(); Self { edges: e, cache: None } }\n    pub fn get(&self) { self.cache.get(); self.load_more(); }\n    fn load_more(&self) { Edge::new(); }\n}\n",
        ),
        (
            "src/main.rs",
            "use my_app::query::{Cache, Index};\nfn main() { Index::load(); my_app::graph::compute(); let ix = Index::load(); ix.get(); let mut c: Cache = Cache; c.get(); assert!(check(&ix)); }\nfn check(ix: &Index) -> bool { ix.get(); true }\nfn shadowed() { let ix = Cache; let ix = Index::load(); ix.get(); }\n",
        ),
        (
            "tests/it.rs",
            "mod common;\nuse my_app::Edge;\n#[test]\nfn t() { Edge::new(); common::setup(); }\n",
        ),
        ("tests/common/mod.rs", "pub fn setup() {}\n"),
    ]
}

#[test]
fn modules_resolve_from_the_file_layout() {
    let (_tmp, p) = project(&crate_files());
    // `mod x;` links a module to its file: `x.rs` or `x/mod.rs`.
    assert!(
        has(&p, "import", "src/lib.rs", "src/graph/mod.rs"),
        "{:#?}",
        edges(&p)
    );
    assert!(has(&p, "import", "src/lib.rs", "src/util.rs"));
    assert!(has(&p, "import", "src/graph/mod.rs", "src/graph/build.rs"));
    assert!(has(&p, "import", "tests/it.rs", "tests/common/mod.rs"));
    // `use crate::…`, `use super::…`, re-exports, and the crate by name.
    assert!(has(&p, "ref", "src/query.rs", "src/graph/mod.rs#Edge"));
    assert!(has(
        &p,
        "ref",
        "src/graph/build.rs",
        "src/graph/mod.rs#Edge"
    ));
    assert!(has(&p, "ref", "src/lib.rs", "src/graph/mod.rs#Edge"));
    assert!(has(&p, "ref", "src/main.rs", "src/query.rs#Index"));
    assert!(
        has(&p, "ref", "tests/it.rs", "src/graph/mod.rs#Edge"),
        "pub use in lib.rs"
    );
    assert!(has(&p, "import", "src/query.rs", "pkg:std"));
}

#[test]
fn calls_resolve_through_paths_types_and_fields() {
    let (_tmp, p) = project(&crate_files());
    let call = |from: &str, to: &str| has(&p, "call", from, to);
    let load = "src/query.rs#Index.load";
    // `module::f` through `use crate::graph::{self}`, following `pub use build::compute`.
    assert!(call(load, "src/graph/build.rs#compute"), "{:#?}", edges(&p));
    // `use crate::util;` binds a module.
    assert!(call(load, "src/util.rs#shout"));
    // A full path from the crate root.
    assert!(call(load, "src/graph/build.rs#compute"));
    // `Type::assoc()`, `Self { .. }`, and a type from another file.
    assert!(call(
        "src/graph/build.rs#compute",
        "src/graph/mod.rs#Edge.new"
    ));
    assert!(call("src/graph/mod.rs#Edge.new", "src/graph/mod.rs#Edge"));
    assert!(call(
        "src/query.rs#Index.load_more",
        "src/graph/mod.rs#Edge.new"
    ));
    // `self.method()` and `self.field.method()` (through `Option<Box<_>>`).
    assert!(call(
        "src/query.rs#Index.get",
        "src/query.rs#Index.load_more"
    ));
    assert!(call("src/query.rs#Index.get", "src/query.rs#Cache.get"));
    // Methods on typed locals: parameters, `let x: T`, `let x = T::new()`,
    // also inside macro arguments; the latest binding wins.
    assert!(call("src/main.rs#main", "src/query.rs#Index.get"));
    assert!(call("src/main.rs#main", "src/query.rs#Cache.get"));
    assert!(call("src/main.rs#check", "src/query.rs#Index.get"));
    assert!(call("src/main.rs#shadowed", "src/query.rs#Index.get"));
    assert!(!call("src/main.rs#shadowed", "src/query.rs#Cache.get"));
    // Another crate in the project, by its library name.
    assert!(call("src/main.rs#main", "src/query.rs#Index.load"));
    assert!(call("src/main.rs#main", "src/graph/build.rs#compute"));

    // Test modules: `use super::*` (private items too) and their own items.
    let works = "src/graph/build.rs#tests.works";
    assert!(call(works, "src/graph/build.rs#compute"));
    assert!(call(works, "src/graph/build.rs#private_helper"));
    assert!(call(works, "src/graph/build.rs#tests.local"));
    // Integration tests: the crate by name and their own `mod common;`.
    assert!(call("tests/it.rs#t", "src/graph/mod.rs#Edge.new"));
    assert!(call("tests/it.rs#t", "tests/common/mod.rs#setup"));
}

#[test]
fn views_show_rust_signatures_as_written() {
    let (_tmp, p) = project(&crate_files());
    let ix = Index::load(&p).unwrap();
    let out = query::run(
        &p,
        &ix,
        &Target::File("src/graph/mod.rs".into()),
        Opts::default(),
    )
    .unwrap();
    // No `export` prefix: `pub` already says it.
    assert!(out.contains(" pub struct Edge"), "{out}");
    assert!(!out.contains("export"), "{out}");
    assert!(out.contains("pub fn new() -> Self"), "{out}");
    let sym = query::run(&p, &ix, &Target::Symbol("compute".into()), Opts::default()).unwrap();
    assert!(sym.contains("callers ("), "{sym}");
    assert!(sym.contains("Index.load"), "{sym}");
}

#[test]
fn changing_cargo_toml_rebuilds_the_graph() {
    let (tmp, p) = project(&crate_files());
    assert!(has(
        &p,
        "call",
        "src/main.rs#main",
        "src/query.rs#Index.load"
    ));
    // Renaming the crate: `my_app::` no longer names it.
    write(
        &tmp.path().join("Cargo.toml"),
        "[package]\nname = \"renamed\"\nversion = \"0.1.0\"\n",
    );
    let r = caldec::index::run(&p).unwrap();
    assert!(r.graph.unwrap().full);
    assert!(!has(
        &p,
        "call",
        "src/main.rs#main",
        "src/query.rs#Index.load"
    ));
    assert!(has(&p, "import", "src/main.rs", "pkg:my_app"));
}

#[test]
fn locals_typed_through_wrappers_and_struct_fields() {
    let (_tmp, p) = project(&[
        ("Cargo.toml", "[package]\nname = \"web\"\n"),
        (
            "src/main.rs",
            "mod state;\nmod spaces;\nmod routes;\nmod db;\nfn main() {}\n",
        ),
        ("src/db/mod.rs", "pub mod chats;\n"),
        (
            "src/db/chats.rs",
            "pub async fn is_member() -> bool { true }\n",
        ),
        (
            "src/spaces.rs",
            "pub struct Spaces;\nimpl Spaces { pub fn put(&self) {} pub fn get(&self) {} }\n",
        ),
        (
            "src/state.rs",
            "use std::sync::Arc;\nuse crate::spaces::Spaces;\npub struct AppState { pub spaces: Option<Arc<Spaces>>, pub name: String }\n",
        ),
        (
            "src/routes.rs",
            "use crate::{db, state::AppState};\npub async fn upload(State(state): State<AppState>, Json(body): Json<String>) -> Result<(), ()> {\n    let spaces = state\n        .spaces\n        .as_ref()\n        .ok_or_else(|| ())?;\n    spaces.put();\n    db::chats::is_member().await;\n    Ok(())\n}\npub fn direct(state: &AppState) { state.spaces.get(); }\npub async fn looped(state: AppState) { loop { tokio::select! { _ = tick() => { state.spaces.put(); } } } }\n",
        ),
    ]);
    let call = |from: &str, to: &str| has(&p, "call", from, to);
    assert!(
        call("src/routes.rs#upload", "src/spaces.rs#Spaces.put"),
        "{:#?}",
        edges(&p)
    );
    assert!(call("src/routes.rs#direct", "src/spaces.rs#Spaces.get"));
    // Inside a macro's token tree (`tokio::select! { .. }`).
    assert!(call("src/routes.rs#looped", "src/spaces.rs#Spaces.put"));
    // Through a module binding into its submodules: `db::chats::is_member()`.
    assert!(call("src/routes.rs#upload", "src/db/chats.rs#is_member"));
}

#[test]
fn overview_lists_dirs_without_indexed_code_and_calls_show_lines_in_order() {
    let mut files = crate_files();
    files.push(("mobile/app/Main.kt", "fun main() {}\n"));
    files.push(("mobile/app/Other.kt", "fun other() {}\n"));
    files.push(("mobile/build.gradle.kts", "plugins {}\n"));
    files.push((
        "src/dup.rs",
        "pub struct P { pub root: u32 }\nimpl P { pub fn root(&self) -> u32 { self.root } }\n",
    ));
    files.push((
        "src/other.rs",
        "use crate::dup::P;\npub fn f(p: &P) -> u32 { p.root() }\n",
    ));
    let (_tmp, p) = project(&files);
    let ix = Index::load(&p).unwrap();
    let out = query::run(&p, &ix, &Target::Overview, Opts::default()).unwrap();
    assert!(
        out.contains("other dirs (files, not indexed): mobile/ 3 (.kt 2, .kts 1)\n"),
        "{out}"
    );
    // Each symbol once in "most used", even when a field and a method share
    // a name.
    let most: Vec<&str> = out
        .lines()
        .skip_while(|l| !l.starts_with("most used"))
        .skip(1)
        .take_while(|l| l.starts_with(' '))
        .collect();
    let unique: std::collections::HashSet<&&str> = most.iter().collect();
    assert_eq!(unique.len(), most.len(), "{out}");
    // Callees carry the line of the call and come in source order.
    let load = query::run(
        &p,
        &ix,
        &Target::Symbol("Index.load".into()),
        Opts::default(),
    )
    .unwrap();
    let calls = load.lines().find(|l| l.starts_with("calls (")).unwrap();
    let lines: Vec<usize> = calls
        .split(": ")
        .nth(1)
        .unwrap()
        .split(", ")
        .map(|c| c.rsplit(':').next().unwrap().parse().unwrap())
        .collect();
    assert!(lines.windows(2).all(|w| w[0] <= w[1]), "{calls}");
}
