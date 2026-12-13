//! `caldec apply`: batches of line edits, and what they refuse.

use caldec::{apply, index, project::Project};
use std::fs;

fn setup() -> (tempfile::TempDir, Project) {
    let tmp = tempfile::tempdir().unwrap();
    let p = Project::init(tmp.path()).unwrap().0;
    fs::write(tmp.path().join("a.ts"), "export function f() {\n  return 1;\n}\n").unwrap();
    fs::write(tmp.path().join("notes.md"), "hi\n").unwrap();
    index::run(&p).unwrap();
    (tmp, p)
}

#[test]
fn applies_and_reindexes() {
    let (tmp, p) = setup();
    let out = apply::run(&p, "a.ts:2 return 2;\n").unwrap();
    // The edited lines come back with their numbers: no need to read the file to check.
    assert_eq!(out, "applied 1 edit in 1 file: a.ts (1)\n== a.ts\n2   return 2;\n");
    assert_eq!(fs::read_to_string(tmp.path().join("a.ts")).unwrap(), "export function f() {\n  return 2;\n}\n");
    // The index saw it: a second batch on the same file is accepted.
    apply::run(&p, "a.ts:2 return 3;\n").unwrap();
}

#[test]
fn refuses_stale_untracked_internal_and_broken() {
    let (tmp, p) = setup();
    let err = |batch: &str| apply::run(&p, batch).unwrap_err().to_string();
    assert!(err("b.ts:1 x").contains("not a file Caldec tracks"));
    assert!(err(".caldec/config:1 x").contains("not a file Caldec tracks"));
    assert!(err("../a.ts:1 x").contains("not a file Caldec tracks"));
    assert!(err("a.ts:2 return (;").contains("doesn't parse"));
    fs::write(tmp.path().join("a.ts"), "export function f() {\n  return 9;\n}\n").unwrap();
    assert!(err("a.ts:2 return 2;").contains("changed since Caldec last read it"));
    // Nothing was written by any refused batch.
    assert!(fs::read_to_string(tmp.path().join("a.ts")).unwrap().contains("return 9"));
}

#[test]
fn rename_changes_only_that_symbols_sites() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    fs::write(d.join("util.ts"), "export function load(id: string) {\n  return id;\n}\n").unwrap();
    fs::write(
        d.join("main.ts"),
        "import { load } from './util';\nexport function run() {\n  load('a');\n  load('b'); // load twice\n  const loaded = 1;\n}\n",
    )
    .unwrap();
    // Another `load` in another class: not touched.
    fs::write(d.join("other.ts"), "export class Cache {\n  load() {}\n}\nnew Cache().load();\n").unwrap();
    // Edits made before the rename are picked up: it reindexes first.
    let out = apply::rename(&p, "util.ts#load", "fetchItem").unwrap();
    assert!(out.starts_with("renamed load → fetchItem on "), "{out}");
    assert_eq!(fs::read_to_string(d.join("util.ts")).unwrap(), "export function fetchItem(id: string) {\n  return id;\n}\n");
    let main = fs::read_to_string(d.join("main.ts")).unwrap();
    assert!(main.starts_with("import { fetchItem } from './util';\n"), "{main}");
    assert!(main.contains("  fetchItem('a');\n  fetchItem('b');"), "{main}");
    assert!(main.contains("const loaded = 1;"), "{main}");
    assert_eq!(fs::read_to_string(d.join("other.ts")).unwrap(), "export class Cache {\n  load() {}\n}\nnew Cache().load();\n");
}

#[test]
fn rename_refuses_bad_names_and_ambiguity() {
    let (_tmp, p) = setup();
    let err = |q: &str, n: &str| apply::rename(&p, q, n).unwrap_err().to_string();
    assert!(err("f", "not valid").contains("not a plain identifier"));
    assert!(err("nope", "x").contains("no symbol named"));
    assert!(err("f", "f").contains("already called"));
}

#[test]
fn edits_other_tracked_files_without_parsing_them() {
    let (tmp, p) = setup();
    apply::run(&p, "notes.md:1 hello").unwrap();
    assert_eq!(fs::read_to_string(tmp.path().join("notes.md")).unwrap(), "hello\n");
}

#[test]
fn rename_of_a_shared_name_leaves_a_variable_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    fs::create_dir(d.join("src")).unwrap();
    fs::write(d.join("src/state.rs"), "pub fn scan() -> u8 { 1 }\n").unwrap();
    fs::write(
        d.join("src/index.rs"),
        "use crate::state;\npub fn scan() -> u8 { state::scan() }\npub fn all() -> u8 {\n    let scan = scan();\n    scan + 1\n}\n",
    )
    .unwrap();
    apply::rename(&p, "src/index.rs#scan", "scan_all").unwrap();
    assert_eq!(
        fs::read_to_string(d.join("src/index.rs")).unwrap(),
        "use crate::state;\npub fn scan_all() -> u8 { state::scan() }\npub fn all() -> u8 {\n    let scan = scan_all();\n    scan + 1\n}\n"
    );
}

#[test]
fn a_block_replaces_a_range_keeps_blank_lines_and_comes_back_numbered() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Project::init(tmp.path()).unwrap().0;
    fs::write(
        tmp.path().join("m.py"),
        "class A:\n    def f(self):\n        return 1\n\n    def g(self):\n        return 2\n",
    )
    .unwrap();
    index::run(&p).unwrap();
    // A new method after line 3, written without indentation: it takes
    // line 3's, keeps its own inner indentation and its blank line.
    // Then lines 5-6 replaced by a block.
    let out = apply::run(
        &p,
        "m.py:3+\n\ndef h(self):\n    return 3\nm.py:5-6 def g(self, x):\n    return x\n\n",
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(tmp.path().join("m.py")).unwrap(),
        "class A:\n    def f(self):\n        return 1\n\n        def h(self):\n            return 3\n\n    def g(self, x):\n        return x\n"
    );
    assert!(out.contains("== m.py\n4 \n5         def h(self):\n6             return 3\n"), "{out}");
    assert!(out.contains("8     def g(self, x):\n9         return x\n"), "{out}");
    assert!(out.contains("lines moved"), "{out}");
    // A mistyped path is refused, never inserted as code.
    let err = apply::run(&p, "m.py:1 class B:\nm.yp:2 x\n").unwrap_err().to_string();
    assert!(err.contains("m.yp: not a file Caldec tracks"), "{err}");
}
