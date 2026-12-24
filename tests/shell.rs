//! Bash / shell: functions and variables, `source`, and calls to functions.

use caldec::graph;
use caldec::index;
use caldec::lang::adapter_for;
use caldec::project::Project;
use std::fs;
use tempfile::TempDir;

fn symbols(src: &str) -> Vec<(&'static str, String, String)> {
    let parsed = adapter_for("a.sh").unwrap().parse("a.sh", src.as_bytes()).unwrap();
    assert!(parsed.error_lines.is_empty(), "syntax errors in {src}");
    parsed.symbols.into_iter().map(|s| (s.kind.code(), s.name, s.signature)).collect()
}

#[test]
fn adapter_selection() {
    for p in ["a.sh", "scripts/b.bash"] {
        assert_eq!(adapter_for(p).map(|a| a.name()), Some("shell"), "{p}");
    }
}

#[test]
fn functions_and_top_level_variables() {
    let src = "A=1\nexport B=\"x\"\nreadonly C=3\nf() { local d=1; echo; }\nfunction g {\n  :\n}\nA=2";
    let t = |k: &'static str, n: &str, s: &str| (k, n.to_string(), s.to_string());
    assert_eq!(
        symbols(src),
        vec![
            t("var", "A", "A"),
            t("var", "B", "export B"),
            t("var", "C", "readonly C"),
            t("fn", "f", "f()"),
            t("fn", "g", "function g"),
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
fn sourced_functions_are_called() {
    let (_tmp, p) = project_with(&[
        ("scripts/lib/log.sh", "log() { :; }\ndie() { log x; exit 1; }"),
        (
            "scripts/run.sh",
            "source \"$(dirname \"$0\")/lib/log.sh\"\nbuild() { make || die no; }\nbuild",
        ),
        ("tools/other.sh", ". scripts/lib/log.sh\nlog hi"),
        ("tools/third.sh", "source \"${BASH_SOURCE%/*}/../scripts/lib/log.sh\"\nlog"),
    ]);
    index::run(&p).unwrap();
    assert!(has(&p, "import", "scripts/run.sh", "scripts/lib/log.sh"));
    assert!(has(&p, "call", "scripts/run.sh#build", "scripts/lib/log.sh#die"));
    assert!(has(&p, "call", "scripts/run.sh", "scripts/run.sh#build"));
    assert!(has(&p, "call", "scripts/lib/log.sh#die", "scripts/lib/log.sh#log"));
    assert!(has(&p, "call", "tools/other.sh", "scripts/lib/log.sh#log"));
    assert!(has(&p, "call", "tools/third.sh", "scripts/lib/log.sh#log"));
}
