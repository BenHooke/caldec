//! Incremental symbol indexing and the `symbols` command.

use caldec::index;
use caldec::lang::{Call, ExportAlias, Import, ImportName, Kind, MemberType, Parsed, Symbol};
use caldec::project::Project;
use caldec::symbols;
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn project() -> (TempDir, Project) {
    let tmp = TempDir::new().unwrap();
    let p = Project::init(tmp.path()).unwrap().0;
    (tmp, p)
}

fn names(p: &Project, file: &str) -> Option<Vec<String>> {
    symbols::load(p, file)
        .unwrap()
        .map(|p| p.symbols.into_iter().map(|s| s.name).collect())
}

fn sym_file(p: &Project, file: &str) -> std::path::PathBuf {
    p.caldec_dir().join(format!("index/files/{file}.sym"))
}

#[test]
fn first_index_parses_supported_files_only() {
    let (tmp, p) = project();
    write(&tmp.path().join("src/a.ts"), "export function a() {}");
    write(
        &tmp.path().join("src/b.tsx"),
        "export const B = () => null;",
    );
    write(&tmp.path().join("notes.txt"), "# hi");

    let r = index::run(&p).unwrap();
    assert!(r.full);
    assert_eq!((r.files, r.parsed, r.symbols), (3, 2, 2));
    assert_eq!(names(&p, "src/a.ts").unwrap(), ["a"]);
    assert_eq!(names(&p, "src/b.tsx").unwrap(), ["B"]);
    assert_eq!(names(&p, "notes.txt"), None);
}

#[test]
fn reindex_parses_only_changed_files() {
    let (tmp, p) = project();
    write(&tmp.path().join("a.ts"), "function a() {}");
    write(&tmp.path().join("b.ts"), "function b() {}");
    index::run(&p).unwrap();

    let r = index::run(&p).unwrap();
    assert!(!r.full);
    assert_eq!((r.changed, r.parsed), (0, 0));

    write(&tmp.path().join("a.ts"), "function a2() {}");
    let r = index::run(&p).unwrap();
    assert_eq!((r.changed, r.parsed), (1, 1));
    assert_eq!(names(&p, "a.ts").unwrap(), ["a2"]);
    assert_eq!(names(&p, "b.ts").unwrap(), ["b"]);
}

#[test]
fn deleted_files_lose_their_symbols() {
    let (tmp, p) = project();
    write(&tmp.path().join("gone.ts"), "function g() {}");
    index::run(&p).unwrap();
    assert!(sym_file(&p, "gone.ts").exists());

    fs::remove_file(tmp.path().join("gone.ts")).unwrap();
    index::run(&p).unwrap();
    assert!(!sym_file(&p, "gone.ts").exists());
}

#[test]
fn syntax_warning_caps_listed_lines() {
    let (tmp, p) = project();
    let src = "const a = ;\n".repeat(8);
    write(&tmp.path().join("bad.ts"), &src);
    let r = index::run(&p).unwrap();
    assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
    assert_eq!(
        r.warnings[0],
        "bad.ts: syntax errors at lines 1, 2, 3, 4, 5 (+3 more), symbols may be incomplete"
    );
}

#[test]
fn deleting_files_prunes_empty_index_dirs() {
    let (tmp, p) = project();
    write(&tmp.path().join("src/old/deep/a.ts"), "function a() {}");
    write(&tmp.path().join("src/keep.ts"), "function k() {}");
    index::run(&p).unwrap();
    let files = p.caldec_dir().join("index/files");
    assert!(files.join("src/old/deep").is_dir());

    fs::remove_file(tmp.path().join("src/old/deep/a.ts")).unwrap();
    index::run(&p).unwrap();
    assert!(!files.join("src/old").exists(), "empty dirs left behind");
    assert!(
        files.join("src/keep.ts.sym").is_file(),
        "non-empty dir was touched"
    );
}

#[test]
fn renamed_files_move_their_symbols() {
    let (tmp, p) = project();
    write(&tmp.path().join("old.ts"), "export class Thing {}");
    index::run(&p).unwrap();

    fs::create_dir(tmp.path().join("lib")).unwrap();
    fs::rename(tmp.path().join("old.ts"), tmp.path().join("lib/new.ts")).unwrap();
    index::run(&p).unwrap();
    assert_eq!(names(&p, "old.ts"), None);
    assert_eq!(names(&p, "lib/new.ts").unwrap(), ["Thing"]);
}

#[test]
fn renaming_to_unsupported_extension_drops_symbols() {
    let (tmp, p) = project();
    write(&tmp.path().join("a.ts"), "export class Thing {}");
    index::run(&p).unwrap();
    fs::rename(tmp.path().join("a.ts"), tmp.path().join("a.txt")).unwrap();
    index::run(&p).unwrap();
    assert!(!sym_file(&p, "a.ts").exists());
    assert_eq!(names(&p, "a.txt"), None);
}

#[test]
fn phase1_index_without_symbols_triggers_full_rebuild() {
    let (tmp, p) = project();
    write(&tmp.path().join("a.ts"), "function a() {}");
    index::run(&p).unwrap();
    // Simulate an index made before symbol extraction existed (or an older format).
    p.remove_internal("index/version").unwrap();
    p.remove_internal("index/files/a.ts.sym").unwrap();

    let r = index::run(&p).unwrap();
    assert!(r.full);
    assert_eq!(r.parsed, 1);
    assert_eq!(names(&p, "a.ts").unwrap(), ["a"]);
}

#[test]
fn an_index_from_before_the_formats_rebuilds_them() {
    let (tmp, p) = project();
    write(&tmp.path().join("a.ts"), "function a() {}");
    write(&tmp.path().join("site.css"), ".card { color: red; }");
    index::run(&p).unwrap();
    // An index from version 10, which tracked site.css without parsing it:
    // its hash is current, but it has no symbols.
    p.write_internal("index/version", b"10").unwrap();
    p.remove_internal("index/files/site.css.sym").unwrap();

    let r = index::run(&p).unwrap();
    assert!(r.full);
    assert_eq!(names(&p, "site.css").unwrap(), ["card"]);
}

#[test]
fn syntax_errors_produce_a_warning() {
    let (tmp, p) = project();
    write(
        &tmp.path().join("bad.ts"),
        "function ok() {}\nfunction broken( {",
    );
    let r = index::run(&p).unwrap();
    assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
    assert_eq!(
        r.warnings[0],
        "bad.ts: syntax errors at line 2, symbols may be incomplete"
    );
    assert!(names(&p, "bad.ts").unwrap().contains(&"ok".to_string()));
}

#[test]
fn nested_project_files_are_not_indexed_by_parent() {
    let (tmp, outer) = project();
    let inner_dir = tmp.path().join("packages/inner");
    write(&inner_dir.join("i.ts"), "function inner() {}");
    write(&tmp.path().join("o.ts"), "function outer() {}");
    let inner = Project::init(&inner_dir).unwrap().0;

    index::run(&outer).unwrap();
    assert_eq!(names(&outer, "packages/inner/i.ts"), None);
    assert!(
        !inner.caldec_dir().join("index").exists(),
        "outer index wrote into inner project"
    );

    index::run(&inner).unwrap();
    assert_eq!(names(&inner, "i.ts").unwrap(), ["inner"]);
    // Escaping the project through the symbol store is refused by the write guard.
    assert!(symbols::load(&inner, "../../o.ts").is_err());
}

#[test]
fn symbol_format_roundtrips() {
    let name = |i: &str, l: &str| ImportName {
        imported: i.into(),
        local: l.into(),
    };
    let parsed = Parsed {
        symbols: vec![Symbol {
            kind: Kind::Method,
            name: "A.b".into(),
            exported: false,
            lines: (3, 9),
            bytes: (10, 99),
            signature: "async b(x: string): Promise<void>".into(),
        }],
        imports: vec![
            Import {
                line: 1,
                source: "./x".into(),
                names: vec![name("default", "D"), name("a", "a"), name("*", "ns")],
                reexport: false,
                type_only: true,
            },
            Import {
                line: 2,
                source: "./side.css".into(),
                names: vec![],
                reexport: false,
                type_only: false,
            },
            Import {
                line: 3,
                source: "./all".into(),
                names: vec![name("*", "*")],
                reexport: true,
                type_only: false,
            },
        ],
        calls: vec![
            Call {
                line: 5,
                caller: Some("A.b".into()),
                callee: "this.c".into(),
            },
            Call {
                line: 9,
                caller: None,
                callee: "new Thing".into(),
            },
        ],
        export_aliases: vec![ExportAlias {
            local: "a".into(),
            exported: "b".into(),
        }],
        member_types: vec![MemberType {
            member: "A.repo".into(),
            type_name: "Repo".into(),
        }],
        default_export: Some("A".into()),
        error_lines: vec![],
    };
    assert_eq!(
        symbols::parse(&symbols::serialize(&parsed)).unwrap(),
        parsed
    );
    assert!(symbols::parse("nope\n").is_err());
    assert!(
        symbols::parse("caldec-sym 2\n").is_err(),
        "old format must be rejected"
    );
    assert!(symbols::parse("caldec-sym 3\nfn\tx\n").is_err());
    assert!(symbols::parse("caldec-sym 3\nimp\t1\n").is_err());
    assert!(symbols::parse("caldec-sym 3\nmtype\tA.b\n").is_err());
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
fn symbols_command_prints_stored_symbols() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    caldec(d, &["init"]);
    write(
        &d.join("src/a.ts"),
        "export function hello(name: string): string { return name; }\n",
    );
    write(&d.join("notes.txt"), "x");
    caldec(d, &["index"]);

    let (ok, out, _) = caldec(&d.join("src"), &["symbols", "a.ts"]);
    assert!(ok);
    assert_eq!(
        out,
        "fn\thello\tx\t1-1\t0-60\tfunction hello(name: string): string\n"
    );

    let (ok, _, err) = caldec(d, &["symbols", "notes.txt"]);
    assert!(!ok && err.contains("not indexed"), "{err}");

    let outside = TempDir::new().unwrap();
    write(&outside.path().join("x.ts"), "function x() {}");
    let (ok, _, err) = caldec(
        d,
        &["symbols", outside.path().join("x.ts").to_str().unwrap()],
    );
    assert!(!ok && err.contains("outside the project"), "{err}");
}

#[test]
fn index_dir_is_hidden_from_git_and_search_tools() {
    // Otherwise an agent's grep for a symbol also hits the index files.
    let tmp = TempDir::new().unwrap();
    let p = Project::init(tmp.path()).unwrap().0;
    let caldec = tmp.path().join(".caldec");
    std::fs::remove_file(caldec.join(".gitignore")).ok(); // as before this existed
    index::run(&p).unwrap();
    for name in [".gitignore", ".ignore"] {
        let text = std::fs::read_to_string(caldec.join(name)).unwrap();
        assert!(text.lines().any(|l| l == "*"), "{name}: {text}");
    }
}

#[test]
fn query_answers_several_targets() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    caldec(d, &["init", "--no-agent-files"]);
    fs::write(d.join("a.ts"), "export function one() {}\nexport function two() {}\n").unwrap();
    let (ok, out, _) = caldec(d, &["query", "one", "two", "nope_zzz"]);
    assert!(ok, "{out}");
    assert!(out.starts_with("a.ts#one :1\n"), "{out}");
    assert!(out.contains("\n\na.ts#two :2\n"), "{out}");
    assert!(out.contains("nope_zzz: error: "), "{out}");
    let (ok, _, _) = caldec(d, &["query", "nope_zzz", "nope_yyy"]);
    assert!(!ok);
}
