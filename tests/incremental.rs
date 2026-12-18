//! Incremental graph updates must always equal a from-scratch rebuild.

use caldec::graph::{self, Deps, FileDeps, Stats};
use caldec::index;
use caldec::project::Project;
use caldec::state;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// Run `caldec index`, then assert the stored (incrementally updated) graph
/// equals one built from scratch. Returns the run's graph stats.
fn index_and_check(p: &Project) -> Stats {
    let report = index::run(p).unwrap();
    let stored = graph::load(p).unwrap().expect("graph exists");
    let files = state::load(p).unwrap();
    let (fresh, fresh_stats) = graph::build(p, &files).unwrap();
    assert_eq!(
        stored, fresh,
        "incremental graph differs from a full rebuild"
    );
    let stats = report.graph.expect("graph updated");
    assert_eq!(
        stats.unresolved, fresh_stats.unresolved,
        "unresolved count differs"
    );
    assert_eq!(stats.warnings, fresh_stats.warnings, "warnings differ");
    assert_eq!(
        (stats.imports, stats.refs, stats.calls),
        (fresh_stats.imports, fresh_stats.refs, fresh_stats.calls)
    );
    stats
}

fn edges_contain(p: &Project, needle: &str) -> bool {
    graph::serialize(&graph::load(p).unwrap().unwrap()).contains(needle)
}

fn fixture() -> (TempDir, Project) {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(
        &d.join("tsconfig.json"),
        r#"{ "compilerOptions": { "paths": { "@/*": ["./src/*"] } } }"#,
    );
    write(
        &d.join("src/util.ts"),
        "export function helper() {}\nexport function other() {}",
    );
    write(
        &d.join("src/models/user.ts"),
        "export class UserRepo { find() {} }",
    );
    write(&d.join("src/models/index.ts"), "export * from './user';");
    write(&d.join("src/leaf.ts"), "export const leaf = 1;");
    write(
        &d.join("src/service.ts"),
        "import { helper } from '@/util';
import { UserRepo } from './models';
import { gone } from './missing';
export class Svc {
  constructor(private repo: UserRepo) {}
  run() { helper(); this.repo.find(); gone(); }
}",
    );
    write(
        &d.join("src/page.tsx"),
        "import { Svc } from './service';\nexport function Page() { new Svc(null!).run(); return <Svc />; }",
    );
    (tmp, p)
}

#[test]
fn scripted_changes_match_full_rebuilds() {
    let (tmp, p) = fixture();
    let d = tmp.path();

    let s = index_and_check(&p);
    assert!(s.full);
    assert_eq!((s.resolved, s.files), (7, 7)); // with tsconfig.json, indexed as config
    assert_eq!(s.unresolved, 1, "./missing");

    // A file nothing depends on: only it is re-resolved.
    write(&d.join("src/leaf.ts"), "export const leaf = 2;");
    let s = index_and_check(&p);
    assert!(!s.full);
    assert_eq!(s.resolved, 1);

    // Renaming an export invalidates its importers.
    write(
        &d.join("src/util.ts"),
        "export function helper2() {}\nexport function other() {}",
    );
    let s = index_and_check(&p);
    assert!(s.resolved >= 2 && s.resolved < s.files, "{s:?}");
    assert!(!edges_contain(&p, "src/util.ts#helper\t"));

    // A new file satisfies a previously missing import.
    write(&d.join("src/missing.ts"), "export function gone() {}");
    let s = index_and_check(&p);
    assert_eq!(s.unresolved, 0);
    assert!(edges_contain(
        &p,
        "src/service.ts#Svc.run\tsrc/missing.ts#gone"
    ));

    // A new file that wins over an existing resolution: `./models` now means
    // `models.ts`, not `models/index.ts`.
    write(
        &d.join("src/models.ts"),
        "export class UserRepo { find() {} }",
    );
    index_and_check(&p);
    assert!(edges_contain(&p, "src/service.ts\tsrc/models.ts\t"));

    // Change at the end of a re-export chain reaches the importer.
    fs::remove_file(d.join("src/models.ts")).unwrap();
    index_and_check(&p);
    write(
        &d.join("src/models/user.ts"),
        "export class UserRepo { findOne() {} }",
    );
    index_and_check(&p);
    assert!(
        !edges_contain(&p, "UserRepo.find\t"),
        "typed call to the old method name must go"
    );

    // Delete the barrel, then rename a file.
    fs::remove_file(d.join("src/models/index.ts")).unwrap();
    index_and_check(&p);
    fs::rename(d.join("src/util.ts"), d.join("src/utils.ts")).unwrap();
    index_and_check(&p);

    // Config changes force a full rebuild.
    write(
        &d.join("tsconfig.json"),
        r#"{ "compilerOptions": { "paths": { "@/*": ["./lib/*"] } } }"#,
    );
    assert!(index_and_check(&p).full);
    write(
        &d.join("src/tsconfig.json"),
        r#"{ "compilerOptions": { "paths": { "@/*": ["./*"] } } }"#,
    );
    assert!(index_and_check(&p).full, "adding a tsconfig.json anywhere");
    write(&d.join("src/tsconfig.json"), "{ broken");
    let s = index_and_check(&p);
    assert!(s.full && !s.warnings.is_empty());
    // The warning persists on later incremental runs while the config is still broken.
    write(&d.join("src/leaf.ts"), "export const leaf = 3;");
    let s = index_and_check(&p);
    assert!(!s.full && !s.warnings.is_empty());
    fs::remove_file(d.join("src/tsconfig.json")).unwrap();
    let s = index_and_check(&p);
    assert!(
        s.full && s.warnings.is_empty(),
        "fixed config clears the warning"
    );
}

#[test]
fn missing_or_corrupt_dependency_record() {
    let (tmp, p) = fixture();
    index_and_check(&p);

    // No deps record: the next update is a full rebuild.
    p.remove_internal("index/deps").unwrap();
    let s = index_and_check(&p);
    assert!(
        s.full,
        "rebuilt because the record was missing, even with no changes"
    );

    // A damaged record is reported, not silently trusted.
    p.write_internal("index/deps", b"caldec-deps 2\nzzz\n")
        .unwrap();
    write(&tmp.path().join("src/leaf.ts"), "export const leaf = 9;");
    let err = index::run(&p).unwrap_err();
    assert!(format!("{err:#}").contains("bad deps file"), "{err:#}");
}

#[test]
fn deps_format_roundtrips() {
    let mut deps = Deps::default();
    let file_deps = |unresolved, keys: &[&str]| FileDeps {
        unresolved,
        deps: keys.iter().map(|k| k.to_string()).collect(),
    };
    deps.insert("src/a.ts".into(), file_deps(2, &["src/b", "src/c"]));
    deps.insert("src/z.ts".into(), file_deps(0, &["src/c", "src/old"]));
    // Replaced: `src/old` is no longer used by any file, so it isn't written.
    deps.insert("src/z.ts".into(), file_deps(0, &["src/c"]));
    deps.insert("src/lone.ts".into(), FileDeps::default());
    deps.configs.insert("tsconfig.json".into());
    deps.warnings
        .push("tsconfig.json: not valid JSON (x)".into());
    let text = graph::serialize_deps(&deps);
    assert!(
        text.starts_with("caldec-deps 2\nk\tsrc/b\nk\tsrc/c\nf\tsrc/a.ts\t2\t0\t1\n"),
        "{text}"
    );
    assert!(!text.contains("src/old"), "{text}");
    let back = graph::parse_deps(&text).unwrap();
    assert_eq!(back, deps);
    assert_eq!(back.keys("src/z.ts").unwrap(), ["src/c"].into());
    assert!(graph::parse_deps("nope\n").is_err());
    assert!(graph::parse_deps("caldec-deps 2\nf\tonly-file\n").is_err());
    assert!(graph::parse_deps("caldec-deps 2\nf\ta.ts\tNaN\n").is_err());
    // Key numbers must refer to a key listed before them.
    assert!(graph::parse_deps("caldec-deps 2\nf\ta.ts\t0\t0\n").is_err());
}

/// Deterministic pseudo-random edits across a small generated project; the
/// graph must equal a full rebuild after every step.
#[test]
fn random_edit_sequence_matches_full_rebuilds() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    let mut rng = Lcg(0x5eed);
    let names = ["alpha", "beta", "gamma", "delta"];
    let file = |i: u64| format!("src/m{i}.ts");

    // Each module exports a couple of functions and imports/calls others,
    // sometimes through a barrel or a missing file.
    let module = |rng: &mut Lcg| {
        let mut src = String::new();
        for _ in 0..2 {
            let (target, name) = (rng.below(8), names[rng.below(4) as usize]);
            let spec = match rng.below(4) {
                0 => "./barrel".to_string(),
                _ => format!("./m{target}"),
            };
            src.push_str(&format!(
                "import {{ {name} as {name}{target} }} from '{spec}';\n"
            ));
            src.push_str(&format!(
                "export function use{target}() {{ {name}{target}(); }}\n"
            ));
        }
        for name in names.iter().filter(|_| rng.below(2) == 0) {
            src.push_str(&format!("export function {name}() {{}}\n"));
        }
        src
    };

    for i in 0..6 {
        write(&d.join(file(i)), &module(&mut rng));
    }
    write(
        &d.join("src/barrel.ts"),
        "export * from './m0';\nexport * from './m1';\n",
    );
    index_and_check(&p);

    for step in 0..40 {
        let i = rng.below(8);
        let path = d.join(file(i));
        match rng.below(5) {
            0 | 1 => write(&path, &module(&mut rng)),
            2 if path.exists() => fs::remove_file(&path).unwrap(),
            3 if path.exists() => {
                let to = d.join(file(rng.below(8)));
                if !to.exists() {
                    fs::rename(&path, &to).unwrap();
                }
            }
            _ => write(
                &d.join("src/barrel.ts"),
                &format!(
                    "export * from './m{}';\nexport * from './m{}';\n",
                    rng.below(8),
                    rng.below(8)
                ),
            ),
        }
        let report = index::run(&p).unwrap();
        if report.graph.is_none() {
            continue; // the edit was a no-op
        }
        let stored = graph::load(&p).unwrap().unwrap();
        let (fresh, _) = graph::build(&p, &state::load(&p).unwrap()).unwrap();
        assert_eq!(
            stored, fresh,
            "step {step}: incremental graph differs from a full rebuild"
        );
    }
}

/// Small deterministic generator, so failures are reproducible.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

#[test]
fn unchanged_index_run_writes_nothing() {
    // Concurrent read-only queries must not race on `.caldec/` writes.
    let tmp = tempfile::TempDir::new().unwrap();
    let p = caldec::project::Project::init(tmp.path()).unwrap().0;
    std::fs::write(tmp.path().join("a.ts"), "export const a = 1;").unwrap();
    caldec::index::run(&p).unwrap();
    let state = tmp.path().join(".caldec/files");
    let before = std::fs::metadata(&state).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let r = caldec::index::run(&p).unwrap();
    assert_eq!(r.changed, 0);
    assert_eq!(
        std::fs::metadata(&state).unwrap().modified().unwrap(),
        before
    );
}

#[test]
fn graph_from_an_older_resolver_is_rebuilt() {
    let tmp = tempfile::TempDir::new().unwrap();
    let p = caldec::project::Project::init(tmp.path()).unwrap().0;
    std::fs::write(tmp.path().join("a.ts"), "export const a = 1;").unwrap();
    caldec::index::run(&p).unwrap();
    assert!(
        caldec::index::run(&p).unwrap().graph.is_none(),
        "nothing to do"
    );
    // An index written before the resolver version existed (or by an older one).
    p.remove_internal("index/graph-version").unwrap();
    let r = caldec::index::run(&p).unwrap();
    let g = r.graph.expect("graph rebuilt");
    assert_eq!((g.resolved, g.files), (1, 1));
    assert!(caldec::index::run(&p).unwrap().graph.is_none());
}

#[test]
fn body_edits_leave_dependents_alone() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(
        &d.join("src/hub.ts"),
        "export function hub(a: number) {\n  return a;\n}\n",
    );
    for i in 0..5 {
        write(
            &d.join(format!("src/user{i}.ts")),
            "import { hub } from './hub';\nexport function use() { return hub(1); }\n",
        );
    }
    index_and_check(&p);

    // Only the body (and line numbers) change: only the hub is re-resolved.
    write(
        &d.join("src/hub.ts"),
        "// a comment moves every line\nexport function hub(a: number) {\n  return a + 1;\n}\n",
    );
    let stats = index_and_check(&p);
    assert_eq!(stats.resolved, 1, "{stats:?}");

    // A new export changes what dependents can see: they're re-resolved too.
    write(
        &d.join("src/hub.ts"),
        "export function hub(a: number) {\n  return a;\n}\nexport const extra = 1;\n",
    );
    let stats = index_and_check(&p);
    assert_eq!(stats.resolved, 6, "{stats:?}");
}
