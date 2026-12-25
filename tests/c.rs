//! C and C++: declarations, includes, and calls landing on definitions
//! rather than header prototypes.

use caldec::graph;
use caldec::index;
use caldec::lang::adapter_for;
use caldec::project::Project;
use std::fs;
use tempfile::TempDir;

fn symbols(path: &str, src: &str) -> Vec<(&'static str, String, (usize, usize))> {
    let parsed = adapter_for(path).unwrap().parse(path, src.as_bytes()).unwrap();
    assert!(parsed.error_lines.is_empty(), "syntax errors in {src}");
    parsed.symbols.into_iter().map(|s| (s.kind.code(), s.name, s.lines)).collect()
}

fn s(kind: &'static str, name: &str, lines: (usize, usize)) -> (&'static str, String, (usize, usize)) {
    (kind, name.to_string(), lines)
}

#[test]
fn adapter_selection() {
    for p in ["a.c", "a.h", "a.cc", "a.cpp", "a.hpp", "a.cxx", "a.hh"] {
        assert_eq!(adapter_for(p).map(|a| a.name()), Some("c"), "{p}");
    }
}

#[test]
fn c_declarations() {
    let src = "#define MAX 4\n#define SQ(x) ((x)*(x))\ntypedef struct node {\n  int v;\n} node_t;\nstruct list { node_t *head; };\nenum color { RED };\ntypedef int id;\nextern int count;\nint count = 0;\nstatic int helper(void) { return 1; }\nnode_t *push(struct list *l, int v);\nnode_t *push(struct list *l, int v) {\n  return 0;\n}\nint (*handler)(int);";
    assert_eq!(
        symbols("a.c", src),
        vec![
            s("var", "MAX", (1, 1)),
            s("fn", "SQ", (2, 2)),
            s("class", "node_t", (3, 5)),
            s("field", "node_t.v", (4, 4)),
            s("class", "list", (6, 6)),
            s("field", "list.head", (6, 6)),
            s("enum", "color", (7, 7)),
            s("field", "color.RED", (7, 7)),
            s("type", "id", (8, 8)),
            s("var", "count", (9, 9)),
            s("fn", "helper", (11, 11)),
            s("fn", "push", (12, 12)),
            s("fn", "push", (13, 15)),
            s("var", "handler", (16, 16)),
        ]
    );
}

#[test]
fn cpp_classes_and_out_of_line_methods() {
    let src = "namespace app {\nclass Repo : public Base {\npublic:\n  Repo();\n  void save(int v);\nprivate:\n  int n_ = 0;\n};\nvoid Repo::save(int v) { n_ = v; }\ntemplate <typename T>\nT clamp(T v) { return v; }\n}";
    assert_eq!(
        symbols("a.cpp", src),
        vec![
            s("class", "Repo", (2, 8)),
            s("method", "Repo.Repo", (4, 4)),
            s("method", "Repo.save", (5, 5)),
            s("field", "Repo.n_", (7, 7)),
            s("method", "Repo.save", (9, 9)),
            s("fn", "clamp", (10, 11)),
        ]
    );
}

fn project_with(files: &[(&str, &str)]) -> (TempDir, Project) {
    let tmp = TempDir::new().unwrap();
    let p = Project::init(tmp.path()).unwrap().0;
    for (path, contents) in files {
        let full = tmp.path().join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, contents).unwrap();
    }
    (tmp, p)
}

fn has(p: &Project, kind: &str, from: &str, to: &str) -> bool {
    graph::load(p).unwrap().unwrap().iter().any(|e| e.kind.code() == kind && e.from == from && e.to == to)
}

#[test]
fn includes_resolve_and_calls_reach_definitions() {
    let (_tmp, p) = project_with(&[
        ("include/util/list.h", "int list_len(void);\nint list_push(int v);"),
        ("src/list.c", "#include \"util/list.h\"\nint list_len(void) { return 0; }\nint list_push(int v) { return list_len(); }"),
        ("src/main.c", "#include <stdio.h>\n#include \"../include/util/list.h\"\nint main(void) { list_push(1); return list_len(); }"),
        ("cpp/repo.hpp", "class Repo {\npublic:\n  void save(int v);\n  void flush();\n  int get() const { return 1; }\n};"),
        ("cpp/repo.cpp", "#include \"repo.hpp\"\nvoid Repo::save(int v) { flush(); }\nvoid Repo::flush() {}"),
        (
            "cpp/service.cpp",
            "#include \"repo.hpp\"\nclass Service {\n  Repo* repo;\npublic:\n  void run(Repo& other) { repo->save(1); other.get(); helper(); }\n  void helper() {}\n};",
        ),
    ]);
    index::run(&p).unwrap();
    assert!(has(&p, "import", "src/main.c", "include/util/list.h"));
    assert!(has(&p, "import", "src/list.c", "include/util/list.h"), "include by suffix (an -I path)");
    assert!(has(&p, "call", "src/main.c#main", "src/list.c#list_push"), "the definition, not the prototype");
    assert!(has(&p, "call", "src/list.c#list_push", "src/list.c#list_len"));
    assert!(has(&p, "call", "cpp/service.cpp#Service.run", "cpp/repo.cpp#Repo.save"));
    assert!(has(&p, "call", "cpp/service.cpp#Service.run", "cpp/repo.hpp#Repo.get"), "an inline method");
    assert!(has(&p, "call", "cpp/service.cpp#Service.run", "cpp/service.cpp#Service.helper"));
    assert!(has(&p, "call", "cpp/repo.cpp#Repo.save", "cpp/repo.cpp#Repo.flush"), "a definition in the same file, not the header's");
}

#[test]
fn namespace_macros_and_cplusplus_guards() {
    // abseil and nlohmann open namespaces with a bare macro line.
    let src = "namespace absl {\nABSL_NAMESPACE_BEGIN\nclass Foo {\n public:\n  void f();\n};\nvoid Foo::f() {}\nABSL_NAMESPACE_END\n}";
    assert_eq!(
        symbols("a.cc", src),
        vec![s("class", "Foo", (3, 6)), s("method", "Foo.f", (5, 5)), s("method", "Foo.f", (7, 7))]
    );
    // In C, the `__cplusplus` branch is never compiled: its braces don't balance.
    let src = "#ifdef __cplusplus\nextern \"C\" {\nnamespace r {\n#endif\nint a(void);\n#if defined(__cplusplus)\nint cpp_only;\n#else\nint c_only;\n#endif\n#ifdef __cplusplus\n}\n}\n#endif\nenum e {\n  E_ONE, /* first */\n  /* the count */\n  E_COUNT\n};\nenum f\n{\n  F_MAX\n};";
    assert_eq!(
        symbols("a.c", src),
        vec![
            s("fn", "a", (5, 5)),
            s("var", "c_only", (9, 9)),
            s("enum", "e", (15, 19)),
            s("field", "e.E_ONE", (16, 16)),
            s("field", "e.E_COUNT", (18, 18)),
            s("enum", "f", (20, 23)),
            s("field", "f.F_MAX", (22, 22)),
        ]
    );
}

#[test]
fn calls_reach_definitions_through_nested_includes() {
    // `main.cc` sees `Log` only through `api.h`, which includes `log.h`:
    // the call lands on the definition in `log.cc`.
    let (_tmp, p) = project_with(&[
        ("log.h", "class Log {\npublic:\n  void Write(int v);\n};"),
        ("log.cc", "#include \"log.h\"\nvoid Log::Write(int v) {}"),
        ("api.h", "#include \"log.h\"\nint api_version();"),
        ("main.cc", "#include \"api.h\"\nvoid run() {\n  Log log;\n  log.Write(api_version());\n}"),
    ]);
    index::run(&p).unwrap();
    assert!(has(&p, "call", "main.cc#run", "log.cc#Log.Write"));
    assert!(has(&p, "call", "main.cc#run", "api.h#api_version"));
}

#[test]
fn shadowed_locals_use_the_nearest_declaration() {
    let (_tmp, p) = project_with(&[
        ("a.hpp", "class A {\npublic:\n  void Go();\n};\nclass B {\npublic:\n  void Go();\n};"),
        ("main.cpp", "#include \"a.hpp\"\nvoid run(bool f) {\n  if (f) {\n    A x;\n    x.Go();\n  } else {\n    B x;\n    x.Go();\n  }\n}"),
    ]);
    index::run(&p).unwrap();
    let edges = graph::load(&p).unwrap().unwrap();
    let lines = |to: &str| edges.iter().find(|e| e.kind.code() == "call" && e.from == "main.cpp#run" && e.to == to).map(|e| e.detail.clone());
    assert_eq!(lines("a.hpp#A.Go").as_deref(), Some("5"));
    assert_eq!(lines("a.hpp#B.Go").as_deref(), Some("8"));
}
