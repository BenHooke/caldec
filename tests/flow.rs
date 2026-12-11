//! Data flow: type usage and traces (kept for the visualizer, not in the CLI).

use caldec::flow;
use caldec::index;
use caldec::project::Project;
use caldec::query::Index;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn traced(ix: &Index, id: &str) -> String {
    let (file, s) = ix.symbol(id).unwrap();
    flow::trace(ix, file, s, false)
}

#[test]
fn types_show_what_takes_returns_and_holds_them() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(&d.join("user.ts"), "export interface User { id: string }\n");
    write(
        &d.join("svc.ts"),
        "import { User } from './user';\nexport function load(id: string): Promise<User> { return null!; }\nexport function save(u: User): void {}\nexport class Holder {\n  owner: User;\n}\n",
    );
    // Another `User`, not imported by other.ts's users: not counted for user.ts#User.
    write(&d.join("other.ts"), "export class User {}\nexport function make(): User { return new User(); }\n");
    index::run(&p).unwrap();
    let ix = Index::load(&p).unwrap();
    let (file, s) = ix.symbol("user.ts#User").unwrap();
    let usage = flow::type_usage(&ix, file, s);
    assert_eq!(usage.taken, [("svc.ts", "save:3".to_string())]);
    assert_eq!(usage.returned, [("svc.ts", "load:2".to_string())]);
    assert_eq!(usage.held, [("svc.ts", "Holder.owner:5".to_string())]);
}

#[test]
fn trace_follows_calls_and_groups_leaves() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(
        &d.join("a.ts"),
        "export function top() {\n  mid();\n  leaf();\n}\nfunction mid() {\n  leaf();\n  low();\n}\nfunction low() {\n  leaf();\n}\nfunction leaf() {}\n",
    );
    index::run(&p).unwrap();
    let ix = Index::load(&p).unwrap();
    let out = traced(&ix, "a.ts#top");
    assert_eq!(
        out,
        "a.ts#top :1-4  function top()\nuses: leaf :12\n→ mid :5-8  function mid()\n  uses: leaf\n  → low :9-11  function low()\n    uses: leaf\ncalls are matched by name: dynamic or injected calls may be missing\n"
    );
}

#[test]
fn trace_names_the_overrides_of_a_dispatched_call() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(
        &d.join("a.ts"),
        "export class Base {\n  go() {\n    this.run();\n  }\n  run() {}\n}\nexport class Impl extends Base {\n  run() {\n    help();\n  }\n}\nfunction help() {}\n",
    );
    index::run(&p).unwrap();
    let ix = Index::load(&p).unwrap();
    let out = traced(&ix, "a.ts#Base.go");
    assert!(out.contains("→ Base.run :5  run()\n  overridden by (1): Impl.run :8-10; trace the one you need\n"), "{out}");
}
