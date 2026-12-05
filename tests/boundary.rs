//! Project initialization, root discovery, the write guard, and walk boundaries.

use caldec::project::{InitOutcome, Project};
use caldec::walk::walk;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use tempfile::TempDir;

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn init(dir: &Path) -> Project {
    Project::init(dir).unwrap().0
}

// ---- init ----

#[test]
fn init_creates_caldec_dir() {
    let tmp = TempDir::new().unwrap();
    let (p, outcome) = Project::init(tmp.path()).unwrap();
    assert_eq!(outcome, InitOutcome::Created);
    assert!(p.caldec_dir().is_dir());
    assert!(p.caldec_dir().join("config").is_file());
}

#[test]
fn init_is_idempotent() {
    let tmp = TempDir::new().unwrap();
    init(tmp.path());
    let (_, outcome) = Project::init(tmp.path()).unwrap();
    assert_eq!(outcome, InitOutcome::AlreadyInitialized);
}

#[test]
fn init_refuses_non_directory_marker() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join(".caldec"), "").unwrap();
    assert!(Project::init(tmp.path()).is_err());
}

#[test]
fn init_refuses_symlinked_marker() {
    let tmp = TempDir::new().unwrap();
    let other = tmp.path().join("other");
    init(&{
        fs::create_dir(&other).unwrap();
        other.clone()
    });
    let here = tmp.path().join("here");
    fs::create_dir(&here).unwrap();
    symlink(other.join(".caldec"), here.join(".caldec")).unwrap();
    assert!(Project::init(&here).is_err());
}

// ---- discovery ----

#[test]
fn discover_fails_without_project() {
    let tmp = TempDir::new().unwrap();
    let err = Project::discover(tmp.path()).unwrap_err().to_string();
    assert!(err.contains("not a caldec project"), "{err}");
}

#[test]
fn discover_finds_root_from_subdirectory() {
    let tmp = TempDir::new().unwrap();
    let p = init(tmp.path());
    let deep = tmp.path().join("a/b/c");
    fs::create_dir_all(&deep).unwrap();
    assert_eq!(Project::discover(&deep).unwrap().root(), p.root());
}

#[test]
fn discover_picks_nearest_project() {
    let tmp = TempDir::new().unwrap();
    init(tmp.path());
    let inner_dir = tmp.path().join("vendor/inner");
    fs::create_dir_all(inner_dir.join("src")).unwrap();
    let inner = init(&inner_dir);
    let found = Project::discover(&inner_dir.join("src")).unwrap();
    assert_eq!(found.root(), inner.root());
}

#[test]
fn discover_ignores_symlinked_marker() {
    let tmp = TempDir::new().unwrap();
    let real = tmp.path().join("real");
    fs::create_dir(&real).unwrap();
    init(&real);
    let fake = tmp.path().join("fake");
    fs::create_dir(&fake).unwrap();
    symlink(real.join(".caldec"), fake.join(".caldec")).unwrap();
    assert!(Project::discover(&fake).is_err());
}

// ---- write guard ----

#[test]
fn write_internal_writes_inside_caldec() {
    let tmp = TempDir::new().unwrap();
    let p = init(tmp.path());
    p.write_internal("index/a/b", b"hi").unwrap();
    assert_eq!(fs::read(p.caldec_dir().join("index/a/b")).unwrap(), b"hi");
    assert_eq!(p.read_internal("index/a/b").unwrap().unwrap(), b"hi");
}

#[test]
fn remove_internal_prunes_only_empty_dirs() {
    let tmp = TempDir::new().unwrap();
    let p = init(tmp.path());
    p.write_internal("a/b/c/file", b"x").unwrap();
    p.write_internal("a/sibling", b"x").unwrap();

    p.remove_internal("a/b/c/file").unwrap();
    assert!(!p.caldec_dir().join("a/b").exists());
    assert!(p.caldec_dir().join("a/sibling").is_file());

    // Removing the last file never removes .caldec/ itself.
    p.remove_internal("a/sibling").unwrap();
    p.remove_internal("config").unwrap();
    assert!(p.caldec_dir().is_dir());
    // Missing files are fine.
    p.remove_internal("never/existed").unwrap();
}

#[test]
fn remove_internal_never_touches_symlink_targets() {
    let tmp = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join("victim"), "x").unwrap();
    let p = init(tmp.path());
    symlink(outside.path(), p.caldec_dir().join("link")).unwrap();
    assert!(p.remove_internal("link/victim").is_err());
    assert!(p.remove_internal("../escape").is_err());
    assert!(outside.path().join("victim").is_file());
}

#[test]
fn write_internal_rejects_escaping_paths() {
    let tmp = TempDir::new().unwrap();
    let p = init(tmp.path());
    for bad in ["", "../escape", "a/../../escape", "/etc/passwd", "./x"] {
        assert!(p.write_internal(bad, b"x").is_err(), "accepted {bad:?}");
    }
    assert!(!tmp.path().join("escape").exists());
}

#[test]
fn write_internal_refuses_symlinked_dirs() {
    let tmp = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let p = init(tmp.path());
    symlink(outside.path(), p.caldec_dir().join("link")).unwrap();
    assert!(p.write_internal("link/file", b"x").is_err());
    assert!(!outside.path().join("file").exists());
}

#[test]
fn bulk_reader_refuses_symlinks_like_read_internal() {
    let tmp = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    write(&outside.path().join("secret"), "outside");
    let p = init(tmp.path());
    p.write_internal("index/files/a/one", b"1").unwrap();
    p.write_internal("index/files/a/two", b"2").unwrap();
    symlink(outside.path(), p.caldec_dir().join("index/files/link")).unwrap();
    symlink(outside.path().join("secret"), p.caldec_dir().join("index/files/a/three")).unwrap();

    let mut reader = p.reader();
    // A directory checked once serves later reads...
    assert_eq!(reader.read("index/files/a/one").unwrap().unwrap(), b"1");
    assert_eq!(reader.read("index/files/a/two").unwrap().unwrap(), b"2");
    // ...but a symlinked directory or file is still refused, every time.
    assert!(reader.read("index/files/link/secret").is_err());
    assert!(reader.read("index/files/a/three").is_err());
    assert!(reader.read("index/files/a/missing").unwrap().is_none());
}

#[test]
fn write_internal_refuses_symlinked_target() {
    let tmp = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let target = outside.path().join("victim");
    fs::write(&target, "original").unwrap();
    let p = init(tmp.path());
    symlink(&target, p.caldec_dir().join("files")).unwrap();
    assert!(p.write_internal("files", b"x").is_err());
    assert!(p.read_internal("files").is_err());
    assert_eq!(fs::read_to_string(&target).unwrap(), "original");
}

#[test]
fn write_internal_ignores_planted_temp_symlink() {
    let tmp = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let target = outside.path().join("victim");
    fs::write(&target, "original").unwrap();
    let p = init(tmp.path());
    symlink(&target, p.caldec_dir().join(".files.tmp")).unwrap();
    p.write_internal("files", b"new").unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "original");
    assert_eq!(fs::read(p.caldec_dir().join("files")).unwrap(), b"new");
}

// ---- walk ----

#[test]
fn walk_lists_project_files_sorted() {
    let tmp = TempDir::new().unwrap();
    let p = init(tmp.path());
    write(&tmp.path().join("src/main.rs"), "fn main() {}");
    write(&tmp.path().join("README.md"), "hi");
    write(&tmp.path().join(".github/ci.yml"), "x");
    assert_eq!(
        walk(&p).files,
        [".github/ci.yml", "README.md", "src/main.rs"]
    );
}

#[test]
fn walk_skips_caldec_and_git() {
    let tmp = TempDir::new().unwrap();
    let p = init(tmp.path());
    write(&tmp.path().join(".git/HEAD"), "ref");
    write(&tmp.path().join("a.txt"), "a");
    assert_eq!(walk(&p).files, ["a.txt"]);
}

#[test]
fn walk_skips_nested_projects() {
    let tmp = TempDir::new().unwrap();
    let outer = init(tmp.path());
    write(&tmp.path().join("outer.rs"), "");
    let nested = tmp.path().join("libs/nested");
    write(&nested.join("inner.rs"), "");
    write(&tmp.path().join("libs/shared.rs"), "");
    let inner = init(&nested);

    assert_eq!(walk(&outer).files, ["libs/shared.rs", "outer.rs"]);
    assert_eq!(walk(&inner).files, ["inner.rs"]);
}

#[test]
fn walk_does_not_follow_symlinks() {
    let tmp = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    write(&outside.path().join("secret.txt"), "s");
    let p = init(tmp.path());
    write(&tmp.path().join("real.txt"), "r");
    symlink(outside.path(), tmp.path().join("linkdir")).unwrap();
    symlink(
        outside.path().join("secret.txt"),
        tmp.path().join("linkfile"),
    )
    .unwrap();
    assert_eq!(walk(&p).files, ["real.txt"]);
}

#[test]
fn walk_honors_gitignore_inside_project_only() {
    let tmp = TempDir::new().unwrap();
    // A .gitignore above the project root must not affect it.
    write(&tmp.path().join(".gitignore"), "keep.txt\n");
    let root = tmp.path().join("proj");
    let p = init(&{
        fs::create_dir(&root).unwrap();
        root.clone()
    });
    write(&root.join(".gitignore"), "target/\n*.log\n");
    write(&root.join("target/out"), "");
    write(&root.join("debug.log"), "");
    write(&root.join("keep.txt"), "");
    assert_eq!(walk(&p).files, [".gitignore", "keep.txt"]);
}

#[test]
fn concurrent_writers_all_succeed() {
    // Several agents querying at once may all record the state file.
    let tmp = TempDir::new().unwrap();
    let p = init(tmp.path());
    std::thread::scope(|s| {
        for i in 0..16 {
            let p = &p;
            s.spawn(move || {
                p.write_internal("files", format!("v{i}").as_bytes())
                    .unwrap()
            });
        }
    });
    let content = fs::read_to_string(p.caldec_dir().join("files")).unwrap();
    assert!(content.starts_with('v'), "{content}");
    let leftovers: Vec<_> = fs::read_dir(p.caldec_dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}
