//! Symbol extraction for TypeScript / TSX.

use caldec::lang::{Kind, Symbol, adapter_for};

fn parse(path: &str, src: &str) -> Vec<Symbol> {
    let parsed = adapter_for(path)
        .expect("adapter")
        .parse(path, src.as_bytes())
        .unwrap();
    assert!(
        parsed.error_lines.is_empty(),
        "unexpected syntax errors in {src}"
    );
    parsed.symbols
}

/// (kind, name, exported, signature) for compact assertions.
fn summary(path: &str, src: &str) -> Vec<(&'static str, String, bool, String)> {
    parse(path, src)
        .into_iter()
        .map(|s| (s.kind.code(), s.name, s.exported, s.signature))
        .collect()
}

fn one(src: &str) -> (&'static str, String, bool, String) {
    let mut all = summary("a.ts", src);
    assert_eq!(all.len(), 1, "{all:?}");
    all.remove(0)
}

fn t(
    kind: &'static str,
    name: &str,
    exported: bool,
    sig: &str,
) -> (&'static str, String, bool, String) {
    (kind, name.into(), exported, sig.into())
}

#[test]
fn adapter_selection_by_extension() {
    for p in [
        "a.ts",
        "a.tsx",
        "a.mts",
        "a.cts",
        "types/x.d.ts",
        "src/deep/b.ts",
    ] {
        assert_eq!(adapter_for(p).map(|a| a.name()), Some("typescript"), "{p}");
    }
    assert_eq!(adapter_for("src/main.rs").map(|a| a.name()), Some("rust"));
    for p in ["a.js", "a.jsx", "a.mjs", "a.cjs"] {
        assert_eq!(adapter_for(p).map(|a| a.name()), Some("javascript"), "{p}");
    }
    for p in ["README", "ts", "a.ts.bak", "a.rs.orig"] {
        assert!(adapter_for(p).is_none(), "{p}");
    }
}

#[test]
fn functions() {
    assert_eq!(
        one("function add(a: number, b: number): number { return a + b; }"),
        t(
            "fn",
            "add",
            false,
            "function add(a: number, b: number): number"
        )
    );
    assert_eq!(
        one("export async function load() {}"),
        t("fn", "load", true, "async function load()")
    );
    assert_eq!(
        one("function* gen() {}"),
        t("fn", "gen", false, "function* gen()")
    );
}

#[test]
fn arrow_and_function_expression_consts_are_functions() {
    assert_eq!(
        one("export const add = (a: number): number => a + 1;"),
        t("fn", "add", true, "const add = (a: number): number =>")
    );
    assert_eq!(
        one("let f = function named(x) { return x; };"),
        t("fn", "f", false, "let f = function named(x)")
    );
}

#[test]
fn variables_keep_type_but_not_value() {
    assert_eq!(
        one("export const routes: Route[] = [a, b];"),
        t("var", "routes", true, "const routes: Route[]")
    );
    assert_eq!(one("var count = 0;"), t("var", "count", false, "var count"));
    assert_eq!(
        summary("a.ts", "let a = 1, b = 2;"),
        [t("var", "a", false, "let a"), t("var", "b", false, "let b")]
    );
}

#[test]
fn object_destructuring_binds_each_name() {
    let src =
        "export const { handlers, auth: { signIn }, out: alias, dflt = 1, ...rest } = NextAuth(c);";
    assert_eq!(
        summary("a.ts", src),
        [
            t("var", "handlers", true, "const { handlers } = NextAuth(c)"),
            t("var", "signIn", true, "const { signIn } = NextAuth(c)"),
            t("var", "alias", true, "const { alias } = NextAuth(c)"),
            t("var", "dflt", true, "const { dflt } = NextAuth(c)"),
            t("var", "rest", true, "const { rest } = NextAuth(c)"),
        ]
    );
}

#[test]
fn array_destructuring_binds_each_name() {
    let names: Vec<String> = parse(
        "a.ts",
        "let [first, , [second], third = 2, ...others] = arr;",
    )
    .into_iter()
    .map(|s| s.signature)
    .collect();
    assert_eq!(
        names,
        [
            "let [ first ] = arr",
            "let [ second ] = arr",
            "let [ third ] = arr",
            "let [ others ] = arr"
        ]
    );
}

#[test]
fn destructuring_spans_the_whole_statement() {
    let src = "export const { a, b } = obj;";
    for s in parse("a.ts", src) {
        assert_eq!(&src[s.bytes.0..s.bytes.1], src);
    }
    // Default values and property keys are not bindings.
    let names: Vec<_> = parse("a.ts", "const { key: v = other } = o;")
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(names, ["v"]);
}

#[test]
fn types_interfaces_enums() {
    assert_eq!(
        one("export type Id = string | number;"),
        t("type", "Id", true, "type Id = string | number")
    );
    assert_eq!(
        one("enum Color { Red, Green }"),
        t("enum", "Color", false, "enum Color")
    );
    assert_eq!(
        summary(
            "a.ts",
            "export interface User { id: string; save(): Promise<void>; }"
        ),
        [
            t("iface", "User", true, "interface User"),
            t("field", "User.id", false, "id: string"),
            t("method", "User.save", false, "save(): Promise<void>"),
        ]
    );
}

#[test]
fn classes_and_members() {
    let src = "export abstract class Svc<T> extends Base implements I {
        private readonly x: number = 1;
        static s = 2;
        constructor(a: string) { super(); }
        async get(id: string): Promise<T> { return null!; }
        abstract run(): void;
    }";
    assert_eq!(
        summary("a.ts", src),
        [
            t(
                "class",
                "Svc",
                true,
                "abstract class Svc<T> extends Base implements I"
            ),
            t("field", "Svc.x", false, "private readonly x: number"),
            t("field", "Svc.s", false, "static s"),
            t("method", "Svc.constructor", false, "constructor(a: string)"),
            t(
                "method",
                "Svc.get",
                false,
                "async get(id: string): Promise<T>"
            ),
            t("method", "Svc.run", false, "abstract run(): void"),
        ]
    );
}

#[test]
fn decorators_are_part_of_signatures() {
    let src = "@Controller('users')
    export class Users {
        @Get(':id')
        @Auth()
        find(id: string): User { return null!; }
        plain() {}
    }";
    assert_eq!(
        summary("a.ts", src),
        [
            t("class", "Users", true, "@Controller('users') class Users"),
            t(
                "method",
                "Users.find",
                false,
                "@Get(':id') @Auth() find(id: string): User"
            ),
            t("method", "Users.plain", false, "plain()"),
        ]
    );
}

#[test]
fn method_spans_include_their_decorators() {
    let src = "class C {\n  @Get(':id')\n  @Auth()\n  find() {}\n  @Input() name: string;\n  plain() {}\n}";
    let syms = parse("a.ts", src);
    let span = |name: &str| {
        let s = syms.iter().find(|s| s.name == name).unwrap();
        (&src[s.bytes.0..s.bytes.1], s.lines)
    };
    assert_eq!(
        span("C.find"),
        ("@Get(':id')\n  @Auth()\n  find() {}", (2, 4))
    );
    // Tree-sitter leaves a field's trailing `;` outside the field node.
    assert_eq!(span("C.name"), ("@Input() name: string", (5, 5)));
    assert_eq!(span("C.plain"), ("plain() {}", (6, 6)));
    let field = syms.iter().find(|s| s.name == "C.name").unwrap();
    assert_eq!(field.signature, "@Input() name: string");
}

#[test]
fn export_lists_and_default_exports() {
    let src = "const a = 1; const b = 2; function c() {}
    export { a, b as bee };
    export default c;
    export * from './other';";
    let names: Vec<_> = parse("a.ts", src)
        .into_iter()
        .map(|s| (s.name, s.exported))
        .collect();
    assert_eq!(
        names,
        [("a".into(), true), ("b".into(), true), ("c".into(), true)]
    );

    assert_eq!(
        one("export default class {}"),
        t("class", "default", true, "class")
    );
    assert_eq!(
        one("export default function () {}"),
        t("fn", "default", true, "function ()")
    );
    assert!(parse("a.ts", "export default 42;").is_empty());
}

#[test]
fn ambient_declarations_and_namespaces() {
    assert_eq!(
        summary(
            "a.d.ts",
            "declare function ext(a: string): number;\ndeclare module \"foo\" {}\nnamespace NS {}"
        ),
        [
            t("fn", "ext", false, "function ext(a: string): number"),
            t("ns", "\"foo\"", false, "module \"foo\""),
            t("ns", "NS", false, "namespace NS"),
        ]
    );
}

#[test]
fn top_level_statements_are_not_symbols() {
    assert!(
        parse(
            "a.ts",
            "import x from 'y';\nconsole.log(1);\n(() => {})();\nif (a) { function hidden() {} }"
        )
        .is_empty()
    );
}

#[test]
fn spans_cover_the_whole_statement() {
    let src = "// header\n\nexport function f() {\n  return 1;\n}\n";
    let s = &parse("a.ts", src)[0];
    assert_eq!(s.lines, (3, 5));
    assert_eq!(
        &src[s.bytes.0..s.bytes.1],
        "export function f() {\n  return 1;\n}"
    );
    assert_eq!(s.kind, Kind::Function);
}

#[test]
fn long_signatures_are_truncated() {
    let fields: Vec<String> = (0..100).map(|i| format!("f{i}: string")).collect();
    let src = format!("type Big = {{ {} }};", fields.join("; "));
    let sig = &parse("a.ts", &src)[0].signature;
    assert!(sig.len() <= 203 && sig.ends_with("..."), "{sig}");
}

#[test]
fn tsx_parses_jsx() {
    let src = "export const App = (): JSX.Element => <div className=\"x\">{1}</div>;";
    assert_eq!(
        summary("a.tsx", src),
        [t("fn", "App", true, "const App = (): JSX.Element =>")]
    );
}

#[test]
fn syntax_errors_are_reported_not_fatal() {
    let parsed = adapter_for("a.ts")
        .unwrap()
        .parse("a.ts", b"function ok() {}\nfunction broken( {")
        .unwrap();
    assert_eq!(parsed.error_lines, [2]);
    assert!(parsed.symbols.iter().any(|s| s.name == "ok"));
}

#[test]
fn error_lines_are_sorted_and_deduplicated() {
    // Two errors on line 1 are reported once; the valid line 2 is not reported.
    let src = b"const a = ; const b = ;\nconst ok = 1;\nconst c = ;\n";
    let parsed = adapter_for("a.ts").unwrap().parse("a.ts", src).unwrap();
    assert_eq!(parsed.error_lines, [1, 3]);
}

// ---- imports, default export, calls (Phase 3 facts) ----

use caldec::lang::{Parsed, ProjectFiles, Resolved};

fn facts(src: &str) -> Parsed {
    adapter_for("src/a.ts")
        .unwrap()
        .parse("src/a.ts", src.as_bytes())
        .unwrap()
}

/// (source, flags, "imported:local,...") for compact assertions.
fn imports(src: &str) -> Vec<(String, String, String)> {
    facts(src)
        .imports
        .into_iter()
        .map(|i| {
            let flags = format!(
                "{}{}",
                if i.reexport { "r" } else { "" },
                if i.type_only { "t" } else { "" }
            );
            let names: Vec<String> = i
                .names
                .iter()
                .map(|n| format!("{}:{}", n.imported, n.local))
                .collect();
            (i.source, flags, names.join(","))
        })
        .collect()
}

fn imp(source: &str, flags: &str, names: &str) -> (String, String, String) {
    (source.into(), flags.into(), names.into())
}

#[test]
fn import_forms() {
    let src = "import D, { a, b as c, type T } from './x';
import * as ns from '../y';
import type { U } from \"./types\";
import './side.css';";
    assert_eq!(
        imports(src),
        [
            imp("./x", "", "default:D,a:a,b:c,T:T"),
            imp("../y", "", "*:ns"),
            imp("./types", "t", "U:U"),
            imp("./side.css", "", ""),
        ]
    );
}

#[test]
fn reexport_forms() {
    let src = "export { e, f as g } from './z';
export * from './all';
export * as nsx from './w';
export type { T } from './t';";
    assert_eq!(
        imports(src),
        [
            imp("./z", "r", "e:e,f:g"),
            imp("./all", "r", "*:*"),
            imp("./w", "r", "*:nsx"),
            imp("./t", "rt", "T:T"),
        ]
    );
    // A local export list is not an import.
    assert!(imports("const a = 1; export { a };").is_empty());
}

#[test]
fn default_export_is_recorded() {
    assert_eq!(
        facts("export default function main() {}")
            .default_export
            .as_deref(),
        Some("main")
    );
    assert_eq!(
        facts("export default class Foo {}")
            .default_export
            .as_deref(),
        Some("Foo")
    );
    assert_eq!(
        facts("class Foo {}\nexport default Foo;")
            .default_export
            .as_deref(),
        Some("Foo")
    );
    assert_eq!(
        facts("export default () => 1;").default_export.as_deref(),
        Some("default")
    );
    assert_eq!(facts("export default { a: 1 };").default_export, None);
    assert_eq!(
        facts("export function notDefault() {}").default_export,
        None
    );
}

/// (caller or "-", callee) pairs.
fn calls(src: &str) -> Vec<(String, String)> {
    facts(src)
        .calls
        .into_iter()
        .map(|c| (c.caller.unwrap_or_else(|| "-".into()), c.callee))
        .collect()
}

fn c(caller: &str, callee: &str) -> (String, String) {
    (caller.into(), callee.into())
}

#[test]
fn call_sites_are_attributed_to_the_enclosing_symbol() {
    let src = "setup();
function run() { foo(); ns.bar(1); foo(); }
const go = () => helper();
class C {
  repo = new Repo();
  m() { this.n(); this.svc.find(); new Klass(); }
  n() { const inner = () => deep(); }
}";
    assert_eq!(
        calls(src),
        [
            c("-", "setup"),
            c("run", "foo"),
            c("run", "ns.bar"),
            c("go", "helper"),
            c("C.repo", "new Repo"),
            c("C.m", "this.n"),
            c("C.m", "this.svc.find"),
            c("C.m", "new Klass"),
            c("C.n", "deep"),
        ]
    );
}

#[test]
fn unsupported_callees_are_skipped() {
    // Deep chains, call results, computed members, super. In `getX()()` the
    // inner `getX()` is a real call; only the outer one is skipped.
    let src = "function f() { a.b.c.d(); getX()(); arr[0](); this(); }
class D extends B { constructor() { super(); } }";
    assert_eq!(calls(src), [c("f", "getX")]);
}

#[test]
fn every_call_line_is_kept_once() {
    // Two calls on separate lines, and two on one line (kept once).
    let p = facts("function f() {\n  g();\n  g(); g();\n}");
    let lines: Vec<usize> = p.calls.iter().map(|c| c.line).collect();
    assert_eq!(lines, [2, 3]);
}

/// Tracked files for resolver tests: path → contents.
struct Files(Vec<(&'static str, &'static str)>);

impl ProjectFiles for Files {
    fn exists(&self, path: &str) -> bool {
        self.0.iter().any(|(p, _)| *p == path)
    }
    fn read(&self, path: &str) -> Option<String> {
        self.0
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, c)| c.to_string())
    }
}

fn resolve_in(from: &str, spec: &str, files: &Files) -> Resolved {
    adapter_for(from)
        .unwrap()
        .resolver(files)
        .resolve(from, spec)
}

fn resolve(from: &str, spec: &str, files: &[&'static str]) -> Resolved {
    resolve_in(from, spec, &Files(files.iter().map(|f| (*f, "")).collect()))
}

fn file(p: &str) -> Resolved {
    Resolved::File(p.into())
}

#[test]
fn resolve_relative_imports() {
    let files = [
        "src/a.ts",
        "src/b.tsx",
        "src/lib/index.ts",
        "src/data.json",
        "src/types.d.ts",
        "util.ts",
    ];
    assert_eq!(resolve("src/x.ts", "./a", &files), file("src/a.ts"));
    assert_eq!(resolve("src/x.ts", "./a.ts", &files), file("src/a.ts"));
    assert_eq!(resolve("src/x.ts", "./b", &files), file("src/b.tsx"));
    assert_eq!(
        resolve("src/x.ts", "./lib", &files),
        file("src/lib/index.ts")
    );
    assert_eq!(
        resolve("src/x.ts", "./lib/", &files),
        file("src/lib/index.ts")
    );
    assert_eq!(
        resolve("src/x.ts", "./data.json", &files),
        file("src/data.json")
    );
    assert_eq!(
        resolve("src/x.ts", "./types", &files),
        file("src/types.d.ts")
    );
    assert_eq!(
        resolve("src/deep/x.ts", "../../util", &files),
        file("util.ts")
    );
    assert_eq!(
        resolve("src/x.ts", "./missing", &files),
        Resolved::Unresolved
    );
}

#[test]
fn resolve_esm_js_extensions_to_ts() {
    let files = ["src/a.ts", "src/b.tsx", "src/c.mts"];
    assert_eq!(resolve("src/x.ts", "./a.js", &files), file("src/a.ts"));
    assert_eq!(resolve("src/x.ts", "./b.js", &files), file("src/b.tsx"));
    assert_eq!(resolve("src/x.ts", "./b.jsx", &files), file("src/b.tsx"));
    assert_eq!(resolve("src/x.ts", "./c.mjs", &files), file("src/c.mts"));
}

#[test]
fn resolve_never_leaves_the_project() {
    let files = ["a.ts"];
    assert_eq!(resolve("src/x.ts", "../../a", &files), Resolved::Unresolved);
    assert_eq!(resolve("x.ts", "../a", &files), Resolved::Unresolved);
}

#[test]
fn resolve_packages_and_aliases() {
    let pkg = |p: &str| Resolved::Package(p.into());
    assert_eq!(resolve("a.ts", "react", &[]), pkg("react"));
    assert_eq!(resolve("a.ts", "react-dom/client", &[]), pkg("react-dom"));
    assert_eq!(
        resolve("a.ts", "@nestjs/common", &[]),
        pkg("@nestjs/common")
    );
    assert_eq!(
        resolve("a.ts", "@nestjs/common/decorators", &[]),
        pkg("@nestjs/common")
    );
    assert_eq!(resolve("a.ts", "node:fs", &[]), pkg("node:fs"));
    for alias in ["@/components/x", "~/x", "#internal", "/abs/path", "@scope"] {
        assert_eq!(resolve("a.ts", alias, &[]), Resolved::Unresolved, "{alias}");
    }
}

// ---- Phase 3b: require imports, export aliases, member types ----

#[test]
fn import_require_is_a_namespace_import() {
    assert_eq!(
        imports("import fs = require('fs');"),
        [imp("fs", "", "*:fs")]
    );
}

#[test]
fn local_export_lists_become_aliases() {
    let p = facts("const a = 1; import { y } from './y';\nexport { a as b, y };");
    let aliases: Vec<(String, String)> = p
        .export_aliases
        .into_iter()
        .map(|e| (e.local, e.exported))
        .collect();
    assert_eq!(
        aliases,
        [("a".into(), "b".into()), ("y".into(), "y".into())]
    );
}

/// (member, type) pairs.
fn member_types(src: &str) -> Vec<(String, String)> {
    facts(src)
        .member_types
        .into_iter()
        .map(|m| (m.member, m.type_name))
        .collect()
}

fn mt(member: &str, ty: &str) -> (String, String) {
    (member.into(), ty.into())
}

#[test]
fn parameter_properties_are_fields_with_types() {
    let src = "class C {
  constructor(private readonly users: UsersService, @Inject(T) public cfg?: Config, readonly r: Repo<User>, plain: number) {}
}";
    let fields: Vec<(String, String)> = parse("a.ts", src)
        .into_iter()
        .filter(|s| s.kind == Kind::Field)
        .map(|s| (s.name, s.signature))
        .collect();
    assert_eq!(
        fields,
        [
            (
                "C.users".into(),
                "private readonly users: UsersService".into()
            ),
            ("C.cfg".into(), "@Inject(T) public cfg?: Config".into()),
            ("C.r".into(), "readonly r: Repo<User>".into()),
        ]
    );
    assert_eq!(
        member_types(src),
        [
            mt("C.users", "UsersService"),
            mt("C.cfg", "Config"),
            mt("C.r", "Repo")
        ]
    );
}

#[test]
fn field_types_from_annotations_and_initializers() {
    let src = "class C {
  a: Svc;
  b = new Repo();
  c = inject(Store);
  d: Cache | null = null;
  e: string;
  f = compute();
  g: A | B;
}";
    assert_eq!(
        member_types(src),
        [
            mt("C.a", "Svc"),
            mt("C.b", "Repo"),
            mt("C.c", "Store"),
            mt("C.d", "Cache")
        ]
    );
}

// ---- tsconfig resolution ----

fn files(list: &[(&'static str, &'static str)]) -> Files {
    Files(list.to_vec())
}

#[test]
fn tsconfig_paths_with_wildcards() {
    let f = files(&[
        (
            "tsconfig.json",
            r#"{ "compilerOptions": { "paths": { "@/*": ["./src/*"], "@lib/*": ["./libs/*", "./vendor/*"] } } }"#,
        ),
        ("src/components/button.tsx", ""),
        ("src/lib/index.ts", ""),
        ("vendor/x.ts", ""),
    ]);
    assert_eq!(
        resolve_in("app/page.ts", "@/components/button", &f),
        file("src/components/button.tsx")
    );
    assert_eq!(
        resolve_in("app/page.ts", "@/lib", &f),
        file("src/lib/index.ts")
    );
    // Second target is tried when the first doesn't exist.
    assert_eq!(resolve_in("app/page.ts", "@lib/x", &f), file("vendor/x.ts"));
    // Matched an alias but no file: unresolved, never a package.
    assert_eq!(
        resolve_in("app/page.ts", "@/missing", &f),
        Resolved::Unresolved
    );
}

#[test]
fn tsconfig_exact_beats_wildcard_and_longest_prefix_wins() {
    let f = files(&[
        (
            "tsconfig.json",
            r#"{ "compilerOptions": { "paths": {
            "*": ["./types/*"],
            "@app/*": ["./a/*"],
            "@app/core/*": ["./core/*"],
            "@app/core/special": ["./special.ts"]
        } } }"#,
        ),
        ("a/core/x.ts", ""),
        ("core/x.ts", ""),
        ("special.ts", ""),
        ("types/thing.d.ts", ""),
    ]);
    assert_eq!(resolve_in("m.ts", "@app/core/x", &f), file("core/x.ts"));
    assert_eq!(
        resolve_in("m.ts", "@app/core/special", &f),
        file("special.ts")
    );
    assert_eq!(resolve_in("m.ts", "thing", &f), file("types/thing.d.ts"));
    // A catch-all `*` that finds nothing falls back to packages, like tsc.
    assert_eq!(
        resolve_in("m.ts", "react", &f),
        Resolved::Package("react".into())
    );
}

#[test]
fn tsconfig_base_url_and_paths_relative_to_it() {
    let f = files(&[
        (
            "tsconfig.json",
            r#"{ "compilerOptions": { "baseUrl": "./src", "paths": { "~/*": ["app/*"] } } }"#,
        ),
        ("src/app/x.ts", ""),
        ("src/utils/date.ts", ""),
    ]);
    assert_eq!(resolve_in("src/m.ts", "~/x", &f), file("src/app/x.ts"));
    // Bare specifiers are tried against baseUrl before packages.
    assert_eq!(
        resolve_in("src/m.ts", "utils/date", &f),
        file("src/utils/date.ts")
    );
    assert_eq!(
        resolve_in("src/m.ts", "lodash", &f),
        Resolved::Package("lodash".into())
    );
}

#[test]
fn tsconfig_extends_chain() {
    let f = files(&[
        (
            "tsconfig.json",
            r#"{ "extends": "./config/base", "compilerOptions": { "strict": true } }"#,
        ),
        (
            "config/base.json",
            r#"{ "extends": ["./paths.json"], "compilerOptions": { "baseUrl": ".." } }"#,
        ),
        (
            "config/paths.json",
            r#"{ "compilerOptions": { "paths": { "@/*": ["../src/*"] } } }"#,
        ),
        ("src/a.ts", ""),
    ]);
    // `paths` is inherited from paths.json; baseUrl (from base.json) is the
    // root, so targets resolve against it, not against config/.
    assert_eq!(
        resolve_in("x.ts", "@/a", &f),
        Resolved::Unresolved,
        "../src from the root climbs out"
    );

    let f = files(&[
        ("tsconfig.json", r#"{ "extends": "./config/base.json" }"#),
        (
            "config/base.json",
            r#"{ "compilerOptions": { "paths": { "@/*": ["../src/*"] } } }"#,
        ),
        ("src/a.ts", ""),
    ]);
    // No baseUrl: targets are relative to the config that defined `paths`.
    assert_eq!(resolve_in("x.ts", "@/a", &f), file("src/a.ts"));
}

#[test]
fn nearest_tsconfig_applies() {
    let f = files(&[
        (
            "tsconfig.json",
            r#"{ "compilerOptions": { "paths": { "@/*": ["./root/*"] } } }"#,
        ),
        (
            "apps/web/tsconfig.json",
            r#"{ "compilerOptions": { "paths": { "@/*": ["./src/*"] } } }"#,
        ),
        ("apps/web/src/a.ts", ""),
        ("root/a.ts", ""),
    ]);
    assert_eq!(
        resolve_in("apps/web/pages/x.ts", "@/a", &f),
        file("apps/web/src/a.ts")
    );
    assert_eq!(resolve_in("other/x.ts", "@/a", &f), file("root/a.ts"));
}

#[test]
fn tsconfig_jsonc_comments_and_trailing_commas() {
    let f = files(&[
        (
            "tsconfig.json",
            "\u{feff}{
  // line comment with \"quotes\"
  \"compilerOptions\": {
    /* block
       comment */
    \"paths\": { \"@/*\": [\"./src/*\",], },
    \"homepage\": \"http://example.com/a,]\", // not a comment inside a string
  },
}",
        ),
        ("src/a.ts", ""),
    ]);
    let resolver = adapter_for("x.ts").unwrap().resolver(&f);
    assert_eq!(resolver.resolve("x.ts", "@/a"), file("src/a.ts"));
    assert!(resolver.warnings().is_empty(), "{:?}", resolver.warnings());
}

#[test]
fn broken_tsconfig_warns_and_is_ignored() {
    let f = files(&[
        ("tsconfig.json", "{ \"compilerOptions\": { "),
        ("src/a.ts", ""),
    ]);
    let resolver = adapter_for("x.ts").unwrap().resolver(&f);
    assert_eq!(resolver.resolve("x.ts", "@/a"), Resolved::Unresolved);
    assert_eq!(
        resolver.resolve("x.ts", "./src/a"),
        file("src/a.ts"),
        "relative imports still work"
    );
    let w = resolver.warnings();
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(w[0].starts_with("tsconfig.json: not valid JSON"), "{w:?}");
}

#[test]
fn circular_extends_terminates_with_a_warning() {
    let f = files(&[
        ("tsconfig.json", r#"{ "extends": "./a.json" }"#),
        ("a.json", r#"{ "extends": "./b.json" }"#),
        ("b.json", r#"{ "extends": "./a.json" }"#),
    ]);
    let resolver = adapter_for("x.ts").unwrap().resolver(&f);
    assert_eq!(resolver.resolve("x.ts", "@/a"), Resolved::Unresolved);
    assert!(
        resolver.warnings().iter().any(|w| w.contains("circular")),
        "{:?}",
        resolver.warnings()
    );
}

#[test]
fn tsconfig_cannot_point_outside_the_project() {
    let f = files(&[
        (
            "tsconfig.json",
            r#"{ "extends": "../outside.json", "compilerOptions": { "paths": { "@x/*": ["../../*"] } } }"#,
        ),
        ("a.ts", ""),
    ]);
    // The alias target climbs out, so it finds no file; like tsc, resolution
    // then falls back to packages. It must never become a file outside.
    assert_eq!(
        resolve_in("src/m.ts", "@x/a", &f),
        Resolved::Package("@x/a".into())
    );
    let f = files(&[(
        "tsconfig.json",
        r#"{ "compilerOptions": { "baseUrl": "../.." } }"#,
    )]);
    let resolver = adapter_for("x.ts").unwrap().resolver(&f);
    assert_eq!(resolver.resolve("x.ts", "a"), Resolved::Package("a".into()));
    assert!(resolver.warnings()[0].contains("baseUrl points outside the project"));
}

#[test]
fn jsx_components_are_calls() {
    let src = "export const Page = () => (
  <Layout title=\"x\">
    <Card.Header />
    <div><Button onClick={go}>Hi</Button></div>
    <motion.div /><ui:icon />
  </Layout>
);";
    let p = adapter_for("a.tsx")
        .unwrap()
        .parse("a.tsx", src.as_bytes())
        .unwrap();
    let callees: Vec<String> = p.calls.into_iter().map(|c| c.callee).collect();
    assert_eq!(callees, ["Layout", "Card.Header", "Button"]);
}
