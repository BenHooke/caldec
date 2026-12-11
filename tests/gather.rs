//! `caldec query <word>` for a word that names no symbol: the source that
//! mentions it, and what it leaves out.

use caldec::query::{self, Index, Opts, Target};
use caldec::{index, project::Project};
use std::fs;

/// The answer to `caldec query <word> <dir>`.
fn ask(files: &[(&str, String)], word: &str, dir: &str, code: bool) -> anyhow::Result<String> {
    let tmp = tempfile::tempdir().unwrap();
    let p = Project::init(tmp.path()).unwrap().0;
    for (f, text) in files {
        let path = tmp.path().join(f);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    index::run(&p).unwrap();
    let mut ix = Index::load(&p).unwrap();
    ix.scope = dir.into();
    query::run(&p, &ix, &Target::Symbol(word.into()), Opts { code, ..Opts::default() })
}

fn repo() -> Vec<(&'static str, String)> {
    let filler: String = (0..40).map(|i| format!("    x{i} = {i}\n")).collect();
    vec![
        ("app/models.py", "import sa\n\nclass User:\n    id: int\n\nclass PostReport:\n    id: int\n    reason: str\n".into()),
        (
            "app/admin.py",
            format!(
                "\"\"\"Admin pages, reports (too).\"\"\"\nfrom app.models import PostReport\n\ndef other():\n    return 1\n\ndef dashboard(db):\n{filler}    if db.has(PostReport):\n        y = 1\n        z = 2\n        w = 3\n        v = 4\n{filler}    return x1\n"
            ),
        ),
        ("web/report.ts", "export function sendReport() {\n  return 1;\n}\n".into()),
        ("tests/test_report.py", "def test_report():\n    assert True\n".into()),
        ("README.md", "Reports are kept.\n".into()),
    ]
}

#[test]
fn shows_definitions_whole_and_long_ones_cut() {
    let out = ask(&repo(), "REPORT", "", false).unwrap();
    // Files with those come first, whatever their path.
    assert!(out.find("== app/models.py") < out.find("== app/admin.py"), "{out}");
    // Named after the word: whole, exactly as written. Its neighbour: not.
    assert!(out.contains("== app/models.py\n@ 6-8\nclass PostReport:\n    id: int\n    reason: str\n"), "{out}");
    assert!(!out.contains("class User"), "{out}");
    assert!(out.contains("export function sendReport() {\n  return 1;\n}\n"), "{out}");
    // Too long: the line naming it, then the mention with the block it opens.
    assert!(out.contains("@ 7-7\ndef dashboard(db):\n@ 46-"), "{out}");
    assert!(out.contains("    if db.has(PostReport):\n        y = 1\n        z = 2\n        w = 3\n        v = 4\n"), "{out}");
    assert!(!out.contains("x20 = 20"), "{out}");
    // Imports and docstrings aren't source to edit.
    assert!(!out.contains("from app.models") && !out.contains("Admin pages"), "{out}");
    assert!(out.contains("tests with matching lines: tests/test_report.py (1)\n"), "{out}");
    assert!(out.contains("other files with matching lines: README.md (1)\n"), "{out}");
}

#[test]
fn a_path_narrows_it_and_no_match_is_an_error() {
    let out = ask(&repo(), "report", "web", false).unwrap();
    assert!(out.contains("== web/report.ts") && !out.contains("app/") && !out.contains("README"), "{out}");
    assert!(out.starts_with("the source in web/ that mentions \"report\", complete, "), "{out}");
    assert!(ask(&repo(), "zzz", "", false).unwrap_err().to_string().starts_with("no symbol or file matches"));
}

#[test]
fn past_the_size_limit_the_rest_is_listed() {
    let body: String = (0..20).map(|i| format!("    value_{i} = \"{}\"\n", "a".repeat(60))).collect();
    let mut files: Vec<(&str, String)> = ["a.py", "b.py", "c.py", "d.py", "e.py", "f.py"]
        .iter()
        .map(|f| (*f, format!("def use_{}():\n    x = \"archive\"\n{body}", &f[..1])))
        .collect();
    files.push(("z.py", "def archive_all():\n    return 1\n".into()));
    let out = ask(&files, "archive", "", true).unwrap();
    // Definitions named after the word come first, wherever they are.
    assert!(out.contains("def archive_all():"), "{out}");
    assert!(out.contains("not shown (over the size limit; add a directory to narrow it): "), "{out}");
    assert!(out.contains("f.py use_f:1"), "{out}");
    assert!(out.len() < 8000, "{}", out.len());
    // Without `--code`, too much source means the names instead.
    let out = ask(&files, "archive", "", false).unwrap();
    assert!(out.contains("archive_all") && !out.contains("x = "), "{out}");
}

#[test]
fn a_word_only_found_in_code_and_a_typo() {
    let files = [("a.ts", "export function route(k: string) {\n  return k === 'archive:';\n}\n".to_string())];
    let out = ask(&files, "archive:", "", false).unwrap();
    assert!(out.contains("== a.ts\n@ 1-3\nexport function route"), "{out}");
    assert!(ask(&files, "archved", "", false).is_err());
    // An exact name is still that symbol.
    assert!(ask(&files, "route", "", false).unwrap().starts_with("a.ts#route :1-3\n"));
}

#[test]
fn a_few_symbols_with_the_same_name_are_described_at_once() {
    let files = [
        ("a.ts", "export function go() {}\n".to_string()),
        ("b.ts", "export function go() {}\ngo();\n".to_string()),
    ];
    let out = ask(&files, "go", "", false).unwrap();
    assert!(out.starts_with("2 symbols match \"go\""), "{out}");
    assert!(out.contains("a.ts#go :1\n") && out.contains("b.ts#go :1\n") && out.contains("callers (1)"), "{out}");
}

#[test]
fn a_field_and_a_name_from_elsewhere_show_the_source() {
    let files = [
        ("api/m.py", "class Post:\n    expires: int\n\ndef live(p):\n    return p.expires > 1\n\ndef report(p):\n    return send_report(p)\n".to_string()),
        ("web/r.ts", "export interface Report { id: string }\n".to_string()),
    ];
    let out = ask(&files, "expires", "", false).unwrap();
    assert!(out.starts_with("\"expires\" is api/m.py#Post.expires; the source that mentions \"expires\", complete, "), "{out}");
    assert!(out.contains("def live(p):\n    return p.expires > 1\n"), "{out}");
    // Asked from api/: what's there, and where the exact name is.
    let out = ask(&files, "Report", "api", false).unwrap();
    assert!(out.starts_with("\"Report\" is web/r.ts#Report; the source in api/"), "{out}");
    assert!(out.contains("def report(p):"), "{out}");
    // Nothing there mentions it: the symbol, as usual.
    assert!(ask(&files, "live", "web", false).unwrap().starts_with("api/m.py#live :4-5\n"));
}

#[test]
fn a_word_in_another_style_and_longer_words() {
    let files = [
        ("a.py", "class Job:\n    due_date: str\n".to_string()),
        ("b.ts", "export function show(dueDate: string) {\n  return dueDate;\n}\n".to_string()),
        ("c.ts", "export function late() {\n  return overdueDateless;\n}\n".to_string()),
    ];
    let out = ask(&files, "due_date", "", false).unwrap();
    assert!(out.contains("export function show(dueDate: string)"), "{out}");
    assert!(!out.contains("function late") && out.contains("only inside a longer word: c.ts\n"), "{out}");
    // Unless that's all there is.
    let out = ask(&files[2..], "duedate", "", false).unwrap();
    assert!(out.contains("function late"), "{out}");
}

#[test]
fn a_main_file_that_is_one_long_definition_is_named() {
    let step: String = (0..40).map(|i| format!("    if (badge{i}) {{\n      use(badge);\n      other();\n    }}\n")).collect();
    let files = [
        ("types.ts", "export interface Item {\n  badge: string\n}\n".to_string()),
        ("a/Big.ts", format!("export function Big() {{\n  const run = () => {{\n{step}{step}{step}  }}\n}}\n")),
        ("web/BadgeForm.ts", format!("export function Form() {{\n  const badge = 1\n  const save = () => {{\n{step}{step}  }}\n  return badge\n}}\n")),
    ];
    let out = ask(&files, "badge", "", false).unwrap();
    // Named after the word, so it's the main file, although Big.ts has more mentions.
    assert!(out.contains("\nmain file: web/BadgeForm.ts (326 lines, 5 KB, 162 mention it; not shown: to edit it, read it once, whole)\n"), "{out}");
    assert!(!out.contains("== web/BadgeForm.ts") && out.contains("== types.ts\n"), "{out}");
    // Not all of it, so it doesn't claim to be.
    assert!(out.contains("the main source that mentions \"badge\"") && !out.contains("no need to read"), "{out}");
    assert!(out.contains("a/Big.ts Big:1"), "{out}");
}
