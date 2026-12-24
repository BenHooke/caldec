//! Java: types and members, imports (class, package, static), the file's own
//! package in scope, calls through declared types, and incremental updates
//! when a package gains or loses a file.

use caldec::graph;
use caldec::index;
use caldec::lang::adapter_for;
use caldec::project::Project;
use caldec::state;
use std::fs;
use tempfile::TempDir;

fn symbols(src: &str) -> Vec<(&'static str, String, bool)> {
    let parsed = adapter_for("A.java").unwrap().parse("A.java", src.as_bytes()).unwrap();
    assert!(parsed.error_lines.is_empty(), "syntax errors in {src}");
    parsed.symbols.into_iter().map(|s| (s.kind.code(), s.name, s.exported)).collect()
}

fn s(kind: &'static str, name: &str, exported: bool) -> (&'static str, String, bool) {
    (kind, name.to_string(), exported)
}

#[test]
fn types_members_and_nesting() {
    let src = "package a;\npublic class A extends B {\n  private int x, y = 2;\n  static final String K = \"k\";\n  A() {}\n  void run() {}\n  static void util() {}\n  interface I { void go(); }\n  enum E { ON, OFF; int n() { return 0; } }\n}\nrecord R(int id) {}\n@interface Ann { String value(); }";
    assert_eq!(
        symbols(src),
        vec![
            s("class", "A", true),
            s("field", "A.x", false),
            s("field", "A.y", false),
            s("field", "A.K", true),
            s("method", "A.A", false),
            s("method", "A.run", false),
            s("method", "A.util", true),
            s("iface", "A.I", false),
            s("method", "A.I.go", false),
            s("enum", "A.E", false),
            s("field", "A.E.ON", true),
            s("field", "A.E.OFF", true),
            s("method", "A.E.n", false),
            s("class", "R", true),
            s("field", "R.id", false),
            s("iface", "Ann", true),
            s("method", "Ann.value", false),
        ]
    );
}

fn project_with(files: &[(&str, &str)]) -> (TempDir, Project) {
    let tmp = TempDir::new().unwrap();
    let p = Project::init(tmp.path()).unwrap().0;
    for (path, contents) in files {
        write(&tmp, path, contents);
    }
    (tmp, p)
}

fn write(tmp: &TempDir, path: &str, contents: &str) {
    let full = tmp.path().join(path);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, contents).unwrap();
}

fn has(p: &Project, kind: &str, from: &str, to: &str) -> bool {
    graph::load(p).unwrap().unwrap().iter().any(|e| e.kind.code() == kind && e.from == from && e.to == to)
}

const ROOT: &str = "app/src/main/java/com/acme";

fn at(rel: &str) -> String {
    format!("{ROOT}/{rel}")
}

#[test]
fn imports_and_calls_resolve() {
    let (_tmp, p) = project_with(&[
        (&at("util/Strings.java"), "package com.acme.util;\npublic class Strings { public static String trim(String s) { return s; } public static boolean blank(String s) { return trim(s).isEmpty(); } }"),
        (&at("users/Repo.java"), "package com.acme.users;\npublic interface Repo { User find(String id); }"),
        (&at("users/User.java"), "package com.acme.users;\npublic class User { public User rename(String n) { return this; } }"),
        (
            &at("users/Service.java"),
            "package com.acme.users;\nimport com.acme.util.Strings;\nimport static com.acme.util.Strings.blank;\npublic class Service {\n  private final Repo repo;\n  Service(Repo repo) { this.repo = repo; }\n  User go(String id, String n) {\n    if (blank(n)) return null;\n    User u = repo.find(id);\n    helper();\n    return u.rename(Strings.trim(n));\n  }\n  void helper() {}\n}",
        ),
        (&at("web/Controller.java"), "package com.acme.web;\nimport com.acme.users.*;\npublic class Controller { Service s; void h() { s.go(\"a\", \"b\"); new User(); } }"),
    ]);
    index::run(&p).unwrap();
    let svc = at("users/Service.java");
    let call = |from: &str, to: &str| has(&p, "call", &format!("{svc}#{from}"), to);
    assert!(call("Service.go", &format!("{}#Repo.find", at("users/Repo.java"))));
    assert!(call("Service.go", &format!("{}#User.rename", at("users/User.java"))));
    assert!(call("Service.go", &format!("{}#Strings.trim", at("util/Strings.java"))));
    assert!(call("Service.go", &format!("{}#Strings.blank", at("util/Strings.java"))));
    assert!(call("Service.go", &format!("{svc}#Service.helper")));
    // The own package needs no import; it gets an edge once a class is used.
    assert!(has(&p, "import", &svc, &at("users/Repo.java")));
    let ctl = at("web/Controller.java");
    assert!(has(&p, "call", &format!("{ctl}#Controller.h"), &format!("{svc}#Service.go")));
    assert!(has(&p, "call", &format!("{ctl}#Controller.h"), &at("users/User.java#User")));
    assert!(has(&p, "import", &ctl, &svc));
    assert!(!has(&p, "import", &ctl, &at("users/Repo.java")), "unused classes of a package get no edge");
}

#[test]
fn package_changes_update_incrementally() {
    let (tmp, p) = project_with(&[
        (&at("a/Main.java"), "package com.acme.a;\npublic class Main { void run() { Helper.go(); } }"),
    ]);
    index::run(&p).unwrap();
    let main = format!("{}#Main.run", at("a/Main.java"));
    let helper = format!("{}#Helper.go", at("a/Helper.java"));
    assert!(!has(&p, "call", &main, &helper));
    // A new class in the same package: Main's call now resolves.
    write(&tmp, &at("a/Helper.java"), "package com.acme.a;\npublic class Helper { static void go() {} }");
    index::run(&p).unwrap();
    assert!(has(&p, "call", &main, &helper));
    let stored = graph::load(&p).unwrap().unwrap();
    let (fresh, _) = graph::build(&p, &state::load(&p).unwrap()).unwrap();
    assert_eq!(stored, fresh, "incremental graph differs from a full rebuild");
    fs::remove_file(tmp.path().join(at("a/Helper.java"))).unwrap();
    index::run(&p).unwrap();
    assert!(!has(&p, "call", &main, &helper));
    let stored = graph::load(&p).unwrap().unwrap();
    let (fresh, _) = graph::build(&p, &state::load(&p).unwrap()).unwrap();
    assert_eq!(stored, fresh, "incremental graph differs from a full rebuild");
}
