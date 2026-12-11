//! File state tracking and the `status` / `index` commands.

use caldec::state::{self, Change, FileRecord, FileState};
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn rec(hash: &str, size: u64) -> FileRecord {
    FileRecord {
        hash: hash.into(),
        size,
        mtime_ns: 0,
    }
}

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

// ---- diff ----

#[test]
fn diff_detects_each_change_kind() {
    let old: FileState = [
        ("same", rec("h1", 1)),
        ("edited", rec("h2", 1)),
        ("gone", rec("h3", 1)),
        ("old_name", rec("h4", 5)),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    let new: FileState = [
        ("same", rec("h1", 1)),
        ("edited", rec("h2b", 1)),
        ("new_name", rec("h4", 5)),
        ("fresh", rec("h5", 1)),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();

    assert_eq!(
        state::diff(&old, &new),
        [
            Change::Modified("edited".into()),
            Change::Added("fresh".into()),
            Change::Deleted("gone".into()),
            Change::Renamed {
                from: "old_name".into(),
                to: "new_name".into()
            },
        ]
    );
}

#[test]
fn diff_does_not_pair_empty_files_as_renames() {
    let old: FileState = [("a".to_string(), rec("empty", 0))].into();
    let new: FileState = [("b".to_string(), rec("empty", 0))].into();
    assert_eq!(
        state::diff(&old, &new),
        [Change::Deleted("a".into()), Change::Added("b".into())]
    );
}

#[test]
fn state_roundtrips_through_text() {
    let s: FileState = [
        ("src/a b.rs".to_string(), rec("abc", 3)),
        ("z".to_string(), rec("def", 0)),
    ]
    .into();
    assert_eq!(state::parse(&state::serialize(&s)).unwrap(), s);
}

#[test]
fn parse_rejects_unknown_format() {
    assert!(state::parse("something else\n").is_err());
    assert!(state::parse("caldec-files 2\nonly-one-field\n").is_err());
    assert!(state::parse("caldec-files 2\nabc\t1\tsoon\tpath\n").is_err());
}

#[test]
fn version_1_state_files_still_load() {
    let s = state::parse("caldec-files 1\nabc\t3\tsrc/a b.rs\n").unwrap();
    assert_eq!(s["src/a b.rs"], rec("abc", 3));
}

#[test]
fn diff_ignores_timestamps() {
    let old: FileState = [("a".to_string(), rec("h", 1))].into();
    let mut touched = rec("h", 1);
    touched.mtime_ns = 42;
    let new: FileState = [("a".to_string(), touched)].into();
    assert!(state::diff(&old, &new).is_empty());
}

// ---- CLI ----

#[test]
fn commands_fail_outside_a_project() {
    let tmp = TempDir::new().unwrap();
    for cmd in ["status", "index"] {
        let (ok, _, err) = caldec(tmp.path(), &[cmd]);
        assert!(!ok);
        assert!(err.contains("not a caldec project"), "{err}");
    }
    assert!(!tmp.path().join(".caldec").exists());
}

#[test]
fn status_and_index_track_changes() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    assert!(caldec(d, &["init", "--no-agent-files"]).0);
    fs::write(d.join("a.txt"), "aaa").unwrap();
    fs::write(d.join("b.txt"), "bbb").unwrap();
    fs::write(d.join("c.txt"), "ccc").unwrap();

    let (_, out, _) = caldec(d, &["status"]);
    assert_eq!(out, "A a.txt\nA b.txt\nA c.txt\n");

    let (ok, out, _) = caldec(d, &["index"]);
    assert!(ok);
    assert_eq!(
        out,
        "indexed 3 files, 3 changed, parsed 0 (0 symbols) (full rebuild)\n\
         graph: 0 imports (0 unresolved), 0 refs, 0 calls; re-resolved 0/0 files\n"
    );
    assert_eq!(caldec(d, &["status"]).1, "clean (3 files)\n");

    fs::write(d.join("a.txt"), "changed").unwrap();
    fs::remove_file(d.join("b.txt")).unwrap();
    fs::rename(d.join("c.txt"), d.join("moved.txt")).unwrap();
    fs::write(d.join("new.txt"), "new").unwrap();

    let (_, out, _) = caldec(d, &["status"]);
    assert_eq!(out, "M a.txt\nD b.txt\nR c.txt -> moved.txt\nA new.txt\n");
}

#[test]
fn index_from_subdirectory_uses_project_root() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    caldec(d, &["init"]);
    fs::create_dir(d.join("sub")).unwrap();
    fs::write(d.join("sub/x.txt"), "x").unwrap();
    caldec(&d.join("sub"), &["index"]);
    assert!(
        fs::read_to_string(d.join(".caldec/files"))
            .unwrap()
            .contains("\tsub/x.txt\n")
    );
    assert!(!d.join("sub/.caldec").exists());
}

#[test]
fn indexing_nested_project_leaves_parent_untouched() {
    let tmp = TempDir::new().unwrap();
    let outer = tmp.path();
    let inner = outer.join("inner");
    fs::create_dir(&inner).unwrap();
    caldec(outer, &["init"]);
    caldec(&inner, &["init"]);
    fs::write(outer.join("o.txt"), "o").unwrap();
    fs::write(inner.join("i.txt"), "i").unwrap();

    caldec(&inner, &["index"]);
    assert!(
        !outer.join(".caldec/files").exists(),
        "inner index wrote to outer project"
    );
    assert!(
        !fs::read_to_string(inner.join(".caldec/files"))
            .unwrap()
            .contains("o.txt")
    );

    caldec(outer, &["index"]);
    let outer_state = fs::read_to_string(outer.join(".caldec/files")).unwrap();
    assert!(outer_state.contains("\to.txt\n"));
    assert!(
        !outer_state.contains("i.txt"),
        "outer index included nested project"
    );
}

#[test]
fn same_size_edit_right_after_indexing_is_detected() {
    // Racy timestamps: an edit in the same clock tick as the index must not
    // be hidden by the size + mtime shortcut.
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    assert!(caldec(d, &["init", "--no-agent-files"]).0);
    fs::write(d.join("a.txt"), "aaa").unwrap();
    assert!(caldec(d, &["index"]).0);
    fs::write(d.join("a.txt"), "bbb").unwrap();
    assert_eq!(caldec(d, &["status"]).1, "M a.txt\n");
}

#[test]
fn settled_files_are_not_rehashed() {
    // An old, unchanged file keeps its recorded hash without being read: the
    // proof is that a recorded hash we planted survives a refresh.
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = caldec::project::Project::init(d).unwrap().0;
    fs::write(d.join("a.txt"), "aaa").unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(d.join("a.txt"))
        .unwrap()
        .set_modified(old)
        .unwrap();
    caldec::index::run(&p).unwrap();
    let mut s = state::load(&p).unwrap();
    assert_ne!(
        s["a.txt"].mtime_ns, 0,
        "an hour-old file gets a trusted timestamp"
    );
    s.get_mut("a.txt").unwrap().hash = "planted".into();
    state::save(&p, &s).unwrap();
    caldec::index::run(&p).unwrap();
    assert_eq!(state::load(&p).unwrap()["a.txt"].hash, "planted");
}

#[cfg(unix)]
#[test]
fn an_unreadable_file_is_skipped_with_a_warning() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::TempDir::new().unwrap();
    let d = tmp.path();
    let p = caldec::project::Project::init(d).unwrap().0;
    std::fs::write(d.join("a.ts"), "export function a() {}\n").unwrap();
    std::fs::write(d.join("locked.ts"), "export function b() {}\n").unwrap();
    std::fs::set_permissions(d.join("locked.ts"), std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(d.join("locked.ts")).is_ok() {
        return; // running as root: nothing is unreadable
    }
    let r = caldec::index::run(&p).unwrap();
    assert_eq!(r.files, 1);
    assert_eq!(r.warnings, ["locked.ts: not readable, skipped"]);
    // Readable again: picked up like a new file.
    std::fs::set_permissions(d.join("locked.ts"), std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(caldec::index::run(&p).unwrap().files, 2);
}
