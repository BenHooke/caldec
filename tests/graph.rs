//! The project graph: import/ref/call edges resolved across files.

use caldec::graph::{self, Confidence, Edge, EdgeKind};
use caldec::index;
use caldec::project::Project;
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// A small project exercising barrels, default/namespace imports, ESM `.js`
/// specifiers, packages, aliases, missing files, and several call forms.
fn fixture() -> (TempDir, Project) {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(
        &d.join("src/models/user.ts"),
        "export interface User { id: string }
export class UserRepo {
  static create(): UserRepo { return new UserRepo(); }
  find(id: string): User { return this.load(id); }
  load(id: string): User { return { id }; }
}",
    );
    write(
        &d.join("src/models/index.ts"),
        "export * from './user';\nexport { helper as h } from '../util';",
    );
    write(
        &d.join("src/util.ts"),
        "export function helper() {}\nexport default function main() { helper(); }",
    );
    write(
        &d.join("src/service.ts"),
        "import { UserRepo, type User } from './models';
import main, { helper } from './util';
import * as util from './util';
import { h } from './models';
import { Injectable } from '@nestjs/common';
import x from '@/alias';
import './missing';
import './styles.css';

@Injectable()
export class Svc {
  repo = new UserRepo();
  run(): User {
    this.go();
    util.helper();
    h();
    UserRepo.create();
    main();
    console.log(x);
    return this.repo.find('1');
  }
  go() {}
}
helper();",
    );
    write(&d.join("src/esm.ts"), "export { helper } from './util.js';");
    write(&d.join("src/styles.css"), ".a {}");
    (tmp, p)
}

fn edges_of(p: &Project, file: &str) -> Vec<(&'static str, &'static str, String, String, String)> {
    graph::load(p)
        .unwrap()
        .unwrap()
        .into_iter()
        .filter(|e| e.from == file || e.from.starts_with(&format!("{file}#")))
        .map(|e| (e.kind.code(), e.confidence.code(), e.from, e.to, e.detail))
        .collect()
}

fn e(
    kind: &'static str,
    conf: &'static str,
    from: &str,
    to: &str,
    detail: &str,
) -> (&'static str, &'static str, String, String, String) {
    (kind, conf, from.into(), to.into(), detail.into())
}

#[test]
fn fixture_graph_edges() {
    let (_tmp, p) = fixture();
    let r = index::run(&p).unwrap();
    let stats = r.graph.expect("graph built");
    assert_eq!(stats.unresolved, 2, "@/alias and ./missing");

    let s = "src/service.ts";
    assert_eq!(
        edges_of(&p, s),
        [
            e("import", "c", s, "pkg:@nestjs/common", "Injectable"),
            e("import", "c", s, "src/models/index.ts", "UserRepo,User,h"),
            e("import", "c", s, "src/styles.css", ""),
            e("import", "c", s, "src/util.ts", "default,helper,*"),
            // Through the barrel's `export *` and the renamed re-export `h`.
            e("ref", "c", s, "src/models/user.ts#User", "1"),
            e("ref", "c", s, "src/models/user.ts#UserRepo", "1"),
            e("ref", "c", s, "src/util.ts#helper", "2"),
            e("ref", "c", s, "src/util.ts#main", "2"),
            // Module-level call.
            e("call", "i", s, "src/util.ts#helper", "24"),
            e(
                "call",
                "i",
                "src/service.ts#Svc.repo",
                "src/models/user.ts#UserRepo",
                "12"
            ),
            e(
                "call",
                "i",
                "src/service.ts#Svc.run",
                "src/models/user.ts#UserRepo.create",
                "17"
            ),
            // `this.repo.find()` through `repo = new UserRepo()`.
            e(
                "call",
                "i",
                "src/service.ts#Svc.run",
                "src/models/user.ts#UserRepo.find",
                "20"
            ),
            e(
                "call",
                "i",
                "src/service.ts#Svc.run",
                "src/service.ts#Svc.go",
                "14"
            ),
            // `util.helper()` and `h()` both reach helper: every call line is kept.
            e(
                "call",
                "i",
                "src/service.ts#Svc.run",
                "src/util.ts#helper",
                "15,16"
            ),
            e(
                "call",
                "i",
                "src/service.ts#Svc.run",
                "src/util.ts#main",
                "18"
            ),
        ]
    );
}

#[test]
fn calls_within_a_file() {
    let (_tmp, p) = fixture();
    index::run(&p).unwrap();
    let u = "src/models/user.ts";
    assert_eq!(
        edges_of(&p, u),
        [
            e(
                "call",
                "i",
                "src/models/user.ts#UserRepo.create",
                "src/models/user.ts#UserRepo",
                "3"
            ),
            e(
                "call",
                "i",
                "src/models/user.ts#UserRepo.find",
                "src/models/user.ts#UserRepo.load",
                "4"
            ),
        ]
    );
    assert!(edges_of(&p, "src/util.ts").contains(&e(
        "call",
        "i",
        "src/util.ts#main",
        "src/util.ts#helper",
        "2"
    )));
}

#[test]
fn esm_js_specifier_resolves_to_ts_file() {
    let (_tmp, p) = fixture();
    index::run(&p).unwrap();
    assert_eq!(
        edges_of(&p, "src/esm.ts"),
        [
            e("import", "c", "src/esm.ts", "src/util.ts", "helper"),
            e("ref", "c", "src/esm.ts", "src/util.ts#helper", "1"),
        ]
    );
}

#[test]
fn graph_only_rebuilds_when_something_changed() {
    let (tmp, p) = fixture();
    assert!(index::run(&p).unwrap().graph.is_some());
    assert!(index::run(&p).unwrap().graph.is_none());

    // A change anywhere rebuilds; new edges appear without touching other files.
    write(
        &tmp.path().join("src/extra.ts"),
        "import { helper } from './util';\nhelper();",
    );
    let r = index::run(&p).unwrap();
    assert!(r.graph.is_some());
    assert!(edges_of(&p, "src/extra.ts").contains(&e(
        "call",
        "i",
        "src/extra.ts",
        "src/util.ts#helper",
        "2"
    )));

    // A missing graph file is rebuilt even with no changes.
    p.remove_internal("index/graph").unwrap();
    assert!(index::run(&p).unwrap().graph.is_some());
}

#[test]
fn deleting_a_file_removes_its_edges() {
    let (tmp, p) = fixture();
    index::run(&p).unwrap();
    fs::remove_file(tmp.path().join("src/util.ts")).unwrap();
    index::run(&p).unwrap();
    let edges = graph::load(&p).unwrap().unwrap();
    assert!(
        !edges.iter().any(|e| e.touches("src/util.ts")),
        "stale edges: {edges:?}"
    );
}

#[test]
fn imports_into_nested_projects_do_not_resolve() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let outer = Project::init(d).unwrap().0;
    write(
        &d.join("packages/inner/lib.ts"),
        "export function inner() {}",
    );
    Project::init(&d.join("packages/inner")).unwrap();
    write(
        &d.join("main.ts"),
        "import { inner } from './packages/inner/lib';\ninner();",
    );
    let r = index::run(&outer).unwrap();
    assert_eq!(r.graph.unwrap().unresolved, 1);
    let edges = graph::load(&outer).unwrap().unwrap();
    assert!(edges.is_empty(), "{edges:?}");
}

#[test]
fn reexport_cycles_terminate() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(&d.join("a.ts"), "export * from './b';");
    write(&d.join("b.ts"), "export * from './a';");
    write(
        &d.join("main.ts"),
        "import { nothing } from './a';\nnothing();",
    );
    let r = index::run(&p).unwrap();
    assert_eq!(r.graph.unwrap().refs, 0);
}

#[test]
fn graph_format_roundtrips_and_rejects_garbage() {
    let edges = vec![
        Edge {
            kind: EdgeKind::Import,
            from: "a.ts".into(),
            to: "pkg:react".into(),
            confidence: Confidence::Confirmed,
            detail: "default,useState".into(),
        },
        Edge {
            kind: EdgeKind::Call,
            from: "a.ts#f".into(),
            to: "b.ts#g".into(),
            confidence: Confidence::Inferred,
            detail: "3".into(),
        },
    ];
    assert_eq!(graph::parse(&graph::serialize(&edges)).unwrap(), edges);
    assert!(graph::parse("nope\n").is_err());
    assert!(graph::parse("caldec-graph 1\nimport\tc\ta\n").is_err());
    assert!(graph::parse("caldec-graph 1\nwat\tc\ta\tb\t\n").is_err());
    assert!(graph::parse("caldec-graph 1\ncall\tx\ta\tb\t\n").is_err());
}

#[test]
fn touches_matches_files_and_their_symbols_only() {
    let edge = Edge {
        kind: EdgeKind::Call,
        from: "src/a.ts#f".into(),
        to: "src/b.ts".into(),
        confidence: Confidence::Inferred,
        detail: String::new(),
    };
    assert!(edge.touches("src/a.ts"));
    assert!(edge.touches("src/b.ts"));
    assert!(!edge.touches("src/a"), "prefix of a path is not the file");
    assert!(!edge.touches("src/b.ts.bak"));
}

// ---- CLI ----

fn caldec(dir: &Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_caldec"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[test]
fn graph_command_prints_edges_in_and_out() {
    let (tmp, _p) = fixture();
    let d = tmp.path();
    let (ok, _, err) = caldec(d, &["graph", "src/esm.ts"]);
    assert!(!ok && err.contains("no graph yet"), "{err}");

    let (_, out, _) = caldec(d, &["index"]);
    assert!(
        out.contains("graph: 7 imports (2 unresolved), 6 refs, 10 calls"),
        "{out}"
    );

    let (ok, out, _) = caldec(&d.join("src"), &["graph", "esm.ts"]);
    assert!(ok);
    assert_eq!(
        out,
        "import\tc\tsrc/esm.ts\tsrc/util.ts\thelper\nref\tc\tsrc/esm.ts\tsrc/util.ts#helper\t1\n"
    );

    // Incoming edges are included too.
    let (_, out, _) = caldec(d, &["graph", "src/util.ts"]);
    assert!(
        out.contains("import\tc\tsrc/esm.ts\tsrc/util.ts\thelper\n"),
        "{out}"
    );
}

// ---- Phase 3b ----

fn project_with(files: &[(&str, &str)]) -> (TempDir, Project) {
    let tmp = TempDir::new().unwrap();
    let p = Project::init(tmp.path()).unwrap().0;
    for (path, contents) in files {
        write(&tmp.path().join(path), contents);
    }
    (tmp, p)
}

fn all_edges(p: &Project) -> Vec<(&'static str, String, String)> {
    graph::load(p)
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|e| (e.kind.code(), e.from, e.to))
        .collect()
}

fn has(p: &Project, kind: &'static str, from: &str, to: &str) -> bool {
    all_edges(p).contains(&(kind, from.to_string(), to.to_string()))
}

#[test]
fn typed_member_calls_resolve_through_field_types() {
    let (_tmp, p) = project_with(&[
        (
            "src/users.service.ts",
            "export class UsersService { find(id: string) {} }",
        ),
        ("src/store.ts", "export interface Store { get(): void }"),
        ("src/repo.ts", "export class Repo { save() {} }"),
        (
            "src/users.controller.ts",
            "import { UsersService } from './users.service';
import { Store } from './store';
import { Repo } from './repo';
export class UsersController {
  private store = inject(Store);
  repo: Repo | null = null;
  constructor(private readonly users: UsersService) {}
  findOne(id: string) {
    this.users.find(id);
    this.store.get();
    this.repo.save();
    this.users.missing();
    this.unknown.find();
  }
}",
        ),
    ]);
    index::run(&p).unwrap();
    let c = "src/users.controller.ts#UsersController.findOne";
    assert!(has(&p, "call", c, "src/users.service.ts#UsersService.find"));
    assert!(
        has(&p, "call", c, "src/store.ts#Store.get"),
        "interface method"
    );
    assert!(
        has(&p, "call", c, "src/repo.ts#Repo.save"),
        "nullable union type"
    );
    let calls: Vec<_> = all_edges(&p)
        .into_iter()
        .filter(|(k, f, _)| *k == "call" && f == c)
        .collect();
    assert_eq!(
        calls.len(),
        3,
        "missing method / unknown field must not resolve: {calls:?}"
    );
}

#[test]
fn local_export_aliases_and_pass_through() {
    let (_tmp, p) = project_with(&[
        (
            "src/impl.ts",
            "export function realName() {}\nfunction hidden() {}\nexport { hidden as visible };",
        ),
        (
            "src/barrel.ts",
            "import { realName } from './impl';\nexport { realName as renamed };",
        ),
        (
            "src/main.ts",
            "import { visible } from './impl';\nimport { renamed } from './barrel';\nvisible();\nrenamed();",
        ),
    ]);
    index::run(&p).unwrap();
    assert!(
        has(&p, "ref", "src/main.ts", "src/impl.ts#hidden"),
        "export {{ a as b }}"
    );
    assert!(
        has(&p, "ref", "src/main.ts", "src/impl.ts#realName"),
        "import + export pass-through"
    );
    assert!(has(&p, "call", "src/main.ts", "src/impl.ts#hidden"));
    assert!(has(&p, "call", "src/main.ts", "src/impl.ts#realName"));
}

#[test]
fn default_export_of_an_imported_binding() {
    let (_tmp, p) = project_with(&[
        ("src/foo.ts", "export class Foo { static make() {} }"),
        (
            "src/reexport.ts",
            "import Foo from './foo-default';\nexport default Foo;",
        ),
        (
            "src/foo-default.ts",
            "import { Foo } from './foo';\nexport default Foo;",
        ),
        (
            "src/main.ts",
            "import Thing from './reexport';\nThing.make();",
        ),
    ]);
    index::run(&p).unwrap();
    assert!(has(&p, "ref", "src/main.ts", "src/foo.ts#Foo"));
    assert!(has(&p, "call", "src/main.ts", "src/foo.ts#Foo.make"));
}

#[test]
fn import_require_binds_a_namespace() {
    let (_tmp, p) = project_with(&[
        ("src/util.ts", "export function helper() {}"),
        (
            "src/main.ts",
            "import util = require('./util');\nutil.helper();",
        ),
    ]);
    index::run(&p).unwrap();
    assert!(has(&p, "import", "src/main.ts", "src/util.ts"));
    assert!(has(&p, "call", "src/main.ts", "src/util.ts#helper"));
}

#[test]
fn tsconfig_aliases_resolve_end_to_end() {
    let (_tmp, p) = project_with(&[
        (
            "tsconfig.json",
            "{\n  // Next.js style\n  \"compilerOptions\": { \"paths\": { \"@/*\": [\"./*\"] } },\n}",
        ),
        ("lib/db.ts", "export function query() {}"),
        (
            "app/page.tsx",
            "import { query } from '@/lib/db';\nexport default function Page() { query(); }",
        ),
    ]);
    let r = index::run(&p).unwrap();
    assert_eq!(r.graph.unwrap().unresolved, 0);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert!(has(&p, "import", "app/page.tsx", "lib/db.ts"));
    assert!(has(&p, "call", "app/page.tsx#Page", "lib/db.ts#query"));
}

#[test]
fn tsconfig_problems_are_reported_as_warnings() {
    let (_tmp, p) = project_with(&[
        ("tsconfig.json", "{ \"compilerOptions\": "),
        ("a.ts", "import { x } from '@/x';"),
    ]);
    let r = index::run(&p).unwrap();
    assert_eq!(r.graph.unwrap().unresolved, 1);
    assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
    assert!(r.warnings[0].starts_with("tsconfig.json: not valid JSON"));
}

#[test]
fn tsconfig_in_a_nested_project_is_not_used() {
    // The nested project's tsconfig (and files) belong to it, not to us.
    let (tmp, p) = project_with(&[
        (
            "packages/inner/tsconfig.json",
            r#"{ "compilerOptions": { "paths": { "@/*": ["./*"] } } }"#,
        ),
        ("packages/inner/x.ts", "export const x = 1;"),
        ("packages/inner/use.ts", "import { x } from '@/x';"),
        ("main.ts", "export const m = 1;"),
    ]);
    Project::init(&tmp.path().join("packages/inner")).unwrap();
    let r = index::run(&p).unwrap();
    assert_eq!(r.graph.unwrap().imports, 0);
}

#[test]
fn rendered_components_are_call_edges() {
    let (_tmp, p) = project_with(&[
        (
            "tsconfig.json",
            r#"{ "compilerOptions": { "paths": { "@/*": ["./*"] } } }"#,
        ),
        (
            "components/sidebar.tsx",
            "export default function Sidebar() { return <nav />; }",
        ),
        (
            "components/button.tsx",
            "export const Button = () => <button />;",
        ),
        (
            "app/page.tsx",
            "import Sidebar from '@/components/sidebar';\nimport { Button } from '@/components/button';\nexport default function Page() { return <main><Sidebar /><Button>Go</Button></main>; }",
        ),
    ]);
    index::run(&p).unwrap();
    assert!(
        has(
            &p,
            "call",
            "app/page.tsx#Page",
            "components/sidebar.tsx#Sidebar"
        ),
        "default import rendered"
    );
    assert!(has(
        &p,
        "call",
        "app/page.tsx#Page",
        "components/button.tsx#Button"
    ));
}

#[test]
fn inherited_methods_resolve_through_extends() {
    let (tmp, p) = project_with(&[
        (
            "src/base.ts",
            "export abstract class Runner<T> {\n  execute(x: T) { return this.run(x); }\n  run(x: T) {}\n}",
        ),
        (
            "src/mid.ts",
            "import { Runner } from './base';\nexport class Mid<T extends object> extends Runner<T> {}",
        ),
        (
            "src/create.ts",
            "import { Mid } from './mid';\nexport class CreateRunner extends Mid<{ a: 1 }> {\n  go() { this.execute({ a: 1 }); }\n}",
        ),
        (
            "src/resolver.ts",
            "import { CreateRunner } from './create';\nexport class Resolver {\n  constructor(private readonly runner: CreateRunner) {}\n  handle() { return this.runner.execute({ a: 1 }); }\n}",
        ),
    ]);
    caldec::index::run(&p).unwrap();
    // Through a typed field, two levels up, past `<T extends object>`.
    assert!(has(
        &p,
        "call",
        "src/resolver.ts#Resolver.handle",
        "src/base.ts#Runner.execute"
    ));
    // `this.method()` defined on a base class.
    assert!(has(
        &p,
        "call",
        "src/create.ts#CreateRunner.go",
        "src/base.ts#Runner.execute"
    ));

    // Incremental: the edge follows the base class when it changes.
    write(
        &tmp.path().join("src/mid.ts"),
        "import { Runner } from './base';\nexport class Mid<T extends object> extends Runner<T> {\n  execute(x: T) {}\n}",
    );
    caldec::index::run(&p).unwrap();
    assert!(has(
        &p,
        "call",
        "src/resolver.ts#Resolver.handle",
        "src/mid.ts#Mid.execute"
    ));
    assert!(!has(
        &p,
        "call",
        "src/resolver.ts#Resolver.handle",
        "src/base.ts#Runner.execute"
    ));
}

#[test]
fn base_class_parsing() {
    use caldec::graph::base_class;
    assert_eq!(base_class("export class A extends B"), Some("B"));
    assert_eq!(
        base_class("@Injectable() class A extends B<C, D> implements E"),
        Some("B")
    );
    assert_eq!(
        base_class("class A<T extends X<Y>> extends Base<T>"),
        Some("Base")
    );
    assert_eq!(base_class("class A implements B"), None);
    assert_eq!(base_class("class A extends mixin(B)"), None);
    assert_eq!(base_class("class A extends ns.B"), None);
    assert_eq!(base_class("interface A extends B"), None);
}

#[test]
fn workspace_packages_resolve_to_their_source() {
    let (tmp, p) = project_with(&[
        (
            "packages/shared/package.json",
            r#"{"name": "@acme/shared", "main": "dist/index.cjs",
                "exports": {".": {"types": "./dist/index.d.ts", "import": "./dist/index.mjs"},
                            "./utils": {"types": "./dist/utils/index.d.ts", "require": "./dist/utils/index.cjs"}}}"#,
        ),
        ("packages/shared/src/index.ts", "export * from './utils';"),
        (
            "packages/shared/src/utils/index.ts",
            "export { isDefined } from './validation/isDefined';",
        ),
        (
            "packages/shared/src/utils/validation/isDefined.ts",
            "export const isDefined = (v: unknown) => v != null;",
        ),
        // No exports: subpaths fall back to src/<sub>.
        (
            "packages/ui/package.json",
            r#"{"name": "ui", "main": "dist/index.js"}"#,
        ),
        (
            "packages/ui/src/button/index.ts",
            "export function Button() {}",
        ),
        // Two packages claim `dup`: left to the package manager.
        ("packages/a/package.json", r#"{"name": "dup"}"#),
        ("packages/a/src/index.ts", "export const x = 1;"),
        ("packages/b/package.json", r#"{"name": "dup"}"#),
        ("packages/b/src/index.ts", "export const x = 2;"),
        (
            "packages/front/src/app.ts",
            "import { isDefined } from '@acme/shared/utils';\nimport { isDefined as d2 } from '@acme/shared';\nimport { Button } from 'ui/button';\nimport { x } from 'dup';\nimport { y } from 'react';\nexport function app() { isDefined(1); d2(2); Button(); }",
        ),
    ]);
    caldec::index::run(&p).unwrap();
    let app = "packages/front/src/app.ts";
    let def = "packages/shared/src/utils/validation/isDefined.ts#isDefined";
    assert!(
        has(&p, "import", app, "packages/shared/src/utils/index.ts"),
        "{:?}",
        all_edges(&p)
    );
    assert!(has(&p, "import", app, "packages/shared/src/index.ts"));
    assert!(has(&p, "call", &format!("{app}#app"), def));
    assert!(has(&p, "import", app, "packages/ui/src/button/index.ts"));
    assert!(has(&p, "import", app, "pkg:dup"));
    assert!(has(&p, "import", app, "pkg:react"));

    // Renaming the package is a config change: imports go back to the package.
    write(
        &tmp.path().join("packages/ui/package.json"),
        r#"{"name": "ui-kit", "main": "dist/index.js"}"#,
    );
    let r = caldec::index::run(&p).unwrap();
    assert!(r.graph.unwrap().full);
    assert!(has(&p, "import", app, "pkg:ui"));
}
