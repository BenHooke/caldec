//! JavaScript / JSX: symbols, CommonJS and ESM imports and exports, and the
//! graph they resolve to (shared with TypeScript, so only what differs).

use caldec::graph;
use caldec::index;
use caldec::lang::adapter_for;
use caldec::project::Project;
use std::fs;
use tempfile::TempDir;

/// (kind, name, exported) of every symbol in `src`.
fn symbols(path: &str, src: &str) -> Vec<(&'static str, String, bool)> {
    let parsed = adapter_for(path).unwrap().parse(path, src.as_bytes()).unwrap();
    assert!(parsed.error_lines.is_empty(), "syntax errors in {src}");
    parsed.symbols.into_iter().map(|s| (s.kind.code(), s.name, s.exported)).collect()
}

fn s(kind: &'static str, name: &str, exported: bool) -> (&'static str, String, bool) {
    (kind, name.to_string(), exported)
}

#[test]
fn declarations_and_class_fields() {
    let src = "function a() {}\nconst b = () => 1;\nexport class C {\n  items = new Map();\n  #n = 0;\n  run() {}\n}\nlet d = 2;";
    assert_eq!(
        symbols("x.js", src),
        vec![
            s("fn", "a", false),
            s("fn", "b", false),
            s("class", "C", true),
            s("field", "C.items", false),
            s("field", "C.#n", false),
            s("method", "C.run", false),
            s("var", "d", false),
        ]
    );
}

#[test]
fn jsx_parses_in_js_files() {
    let src = "export function App() { return <div><Panel n={1} /></div>; }";
    assert_eq!(symbols("x.jsx", src), vec![s("fn", "App", true)]);
    assert_eq!(symbols("x.js", src), vec![s("fn", "App", true)]);
}

#[test]
fn commonjs_exports_mark_and_create_symbols() {
    let src = "function add() {}\nfunction mul() {}\nconst hidden = 1;\nmodule.exports = { add, times: mul };\nexports.go = function () {};\nmodule.exports.LIMIT = 5;";
    let syms = symbols("x.cjs", src);
    assert!(syms.contains(&s("fn", "add", true)), "{syms:?}");
    assert!(syms.contains(&s("fn", "mul", true)), "{syms:?}");
    assert!(syms.contains(&s("var", "hidden", false)), "{syms:?}");
    assert!(syms.contains(&s("fn", "go", true)), "{syms:?}");
    assert!(syms.contains(&s("var", "LIMIT", true)), "{syms:?}");
}

#[test]
fn require_is_an_import_not_a_variable() {
    let path = "x.js";
    let src = "const fs = require('fs');\nconst { a, b: c } = require('./m');\nconst f = require('./m').f;";
    let parsed = adapter_for(path).unwrap().parse(path, src.as_bytes()).unwrap();
    assert!(parsed.symbols.is_empty(), "{:?}", parsed.symbols);
    let imports: Vec<(String, Vec<(String, String)>)> = parsed
        .imports
        .into_iter()
        .map(|i| (i.source, i.names.into_iter().map(|n| (n.imported, n.local)).collect()))
        .collect();
    let n = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert_eq!(
        imports,
        vec![
            ("fs".into(), vec![n("*", "fs")]),
            ("./m".into(), vec![n("a", "a"), n("b", "c")]),
            ("./m".into(), vec![n("f", "f")]),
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
    graph::load(p)
        .unwrap()
        .unwrap()
        .iter()
        .any(|e| e.kind.code() == kind && e.from == from && e.to == to)
}

#[test]
fn require_and_module_exports_resolve() {
    let (_tmp, p) = project_with(&[
        ("src/math.js", "function add() {}\nfunction mul() {}\nmodule.exports = { add, times: mul };"),
        (
            "src/main.js",
            "const math = require('./math');\nconst { times } = require('./math.js');\nfunction run() { math.add(); times(); }",
        ),
    ]);
    index::run(&p).unwrap();
    assert!(has(&p, "import", "src/main.js", "src/math.js"));
    assert!(has(&p, "call", "src/main.js#run", "src/math.js#add"));
    assert!(has(&p, "call", "src/main.js#run", "src/math.js#mul"));
}

#[test]
fn esm_between_js_and_ts_files() {
    let (_tmp, p) = project_with(&[
        ("src/store.mjs", "export default function make() {}\nexport class Store {}"),
        ("src/util.ts", "export function helper() {}"),
        (
            "src/app.jsx",
            "import make, { Store } from './store.mjs';\nimport { helper } from './util';\nexport function App() { make(); helper(); return <Panel />; }\nfunction Panel() {}",
        ),
        ("src/use.ts", "import { App } from './app';\nApp();"),
    ]);
    index::run(&p).unwrap();
    assert!(has(&p, "call", "src/app.jsx#App", "src/store.mjs#make"));
    assert!(has(&p, "call", "src/app.jsx#App", "src/util.ts#helper"));
    assert!(has(&p, "call", "src/app.jsx#App", "src/app.jsx#Panel"));
    assert!(has(&p, "call", "src/use.ts", "src/app.jsx#App"));
}

#[test]
fn jsconfig_paths_resolve() {
    let (_tmp, p) = project_with(&[
        ("jsconfig.json", r#"{ "compilerOptions": { "baseUrl": ".", "paths": { "@/*": ["src/*"] } } }"#),
        ("src/lib/api.js", "export function get() {}"),
        ("src/page.js", "import { get } from '@/lib/api';\nget();"),
    ]);
    index::run(&p).unwrap();
    assert!(has(&p, "call", "src/page.js", "src/lib/api.js#get"));
}

#[test]
fn members_assigned_to_top_level_names() {
    let src = "var res = Object.create(null);\nres.send = function send(body) { this.status(200); };\nres.status = function (code) {};\nres.alias = res.send;\nfunction Point(x) { this.x = x; }\nPoint.prototype.norm = function () {};\nPoint.ORIGIN = 0;\nPoint.prototype = { scale(k) {}, add: function (p) {} };\nwindow.global = function () {};\nmodule.exports = res;";
    let syms = symbols("x.js", src);
    for want in [
        s("method", "res.send", false),
        s("method", "res.status", false),
        s("field", "res.alias", false),
        s("method", "Point.norm", false),
        s("field", "Point.ORIGIN", false),
        s("method", "Point.scale", false),
        s("method", "Point.add", false),
    ] {
        assert!(syms.contains(&want), "missing {want:?} in {syms:?}");
    }
    assert!(!syms.iter().any(|(_, n, _)| n.starts_with("window")), "{syms:?}");
}

#[test]
fn calls_to_assigned_members_resolve() {
    let (_tmp, p) = project_with(&[
        (
            "lib/response.js",
            "var res = Object.create(null);\nmodule.exports = res;\nres.send = function send(body) {};\nres.json = function json(obj) {\n  return this.send(obj);\n};",
        ),
        ("lib/app.js", "var res = require('./response');\nfunction reply() { res.json({}); }"),
    ]);
    index::run(&p).unwrap();
    assert!(has(&p, "call", "lib/response.js#res.json", "lib/response.js#res.send"));
    assert!(has(&p, "call", "lib/app.js#reply", "lib/response.js#res.json"));
}
