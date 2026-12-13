//! `caldec query`: overview, directory, file and symbol views.

use caldec::index;
use caldec::project::Project;
use caldec::query::{self, Index, Opts, Target, tidy};
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn fixture() -> (TempDir, Project) {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(
        &d.join("src/models/user.ts"),
        "export interface User { id: string }
export class UserRepo {
  find(id: string): User { return this.load(id); }
  load(id: string): User { return { id }; }
}",
    );
    write(
        &d.join("src/util.ts"),
        "export function helper() {}\nfunction internal() {}",
    );
    write(
        &d.join("src/service.ts"),
        "import { UserRepo, User } from './models/user';
import { helper } from './util';
import { Injectable } from '@nestjs/common';
import { gone } from './missing';

@Injectable()
export class Svc {
  constructor(private readonly repo: UserRepo) {}
  run(
    id: string,
  ): User {
    helper();
    return this.repo.find(id);
  }
}
helper();",
    );
    index::run(&p).unwrap();
    (tmp, p)
}

fn q(p: &Project, target: Target) -> String {
    let ix = Index::load(p).unwrap();
    query::run(p, &ix, &target, Opts::default()).unwrap()
}

#[test]
fn overview() {
    let (_tmp, p) = fixture();
    assert_eq!(
        q(&p, Target::Overview),
        "project: 3 code files (3 tracked), 11 symbols
graph: 3 imports, 3 refs, 4 calls (calls are inferred by name)
dirs (code files):
 src/ 3 (models/ 1)
most used (←N: used in N other files):
 src/models/user.ts#User ←1
 src/models/user.ts#UserRepo ←1
 src/models/user.ts#UserRepo.find ←1
 src/util.ts#helper ←1
packages (files importing): @nestjs/common 1
next: caldec query <dir>/ | <file> | <symbol>
"
    );
}

#[test]
fn directory() {
    let (_tmp, p) = fixture();
    assert_eq!(
        q(&p, Target::Directory("src".into())),
        "src/ 3 code files
 service.ts: Svc
 util.ts: helper +1 internal
 models/ 1 file
next: caldec query src/<file> | src/<dir>/
"
    );
}

#[test]
fn file() {
    let (_tmp, p) = fixture();
    assert_eq!(
        q(&p, Target::File("src/service.ts".into())),
        "src/service.ts: 4 symbols, used in 0 other files
imports:
 src/models/: user.ts{UserRepo,User}
 src/: util.ts{helper}
packages: @nestjs/common{Injectable}
unresolved: ./missing
6-15 export @Injectable() class Svc
 8 constructor(private readonly repo: UserRepo)
 9-14 run(id: string,): User
   → UserRepo.find, helper
module code → helper
"
    );
}

#[test]
fn file_shows_incoming_use_and_members() {
    let (_tmp, p) = fixture();
    assert_eq!(
        q(&p, Target::File("src/models/user.ts".into())),
        "src/models/user.ts: 5 symbols, used in 1 other file
used by: src/service.ts
1 export interface User ←1
 1 id: string
2-5 export class UserRepo ←1
 3 find(id: string): User ←1
   → UserRepo.load
 4 load(id: string): User
"
    );
}

#[test]
fn symbol_detail() {
    let (_tmp, p) = fixture();
    assert_eq!(
        q(&p, Target::Symbol("UserRepo.find".into())),
        "src/models/user.ts#UserRepo.find :3
find(id: string): User
callers (1): Svc.run:13
calls (1): UserRepo.load:3
"
    );
    assert_eq!(
        q(&p, Target::Symbol("UserRepo".into())),
        "src/models/user.ts#UserRepo :2-5
export class UserRepo
 3 find(id: string): User ←1
 4 load(id: string): User
imported by (1): src/service.ts
"
    );
}

#[test]
fn symbol_lookup_forms() {
    let (tmp, p) = fixture();
    write(
        &tmp.path().join("src/other.ts"),
        "export class Other { find() {} }",
    );
    index::run(&p).unwrap();

    // A member name shared by two classes describes both...
    let out = q(&p, Target::Symbol("find".into()));
    assert!(
        out.starts_with("2 symbols match \"find\" (most used first):\n"),
        "{out}"
    );
    assert!(out.contains("src/models/user.ts#UserRepo.find :3\n"), "{out}");
    assert!(out.contains("src/other.ts#Other.find :1\n"), "{out}");
    // ... and one shared by many lists them.
    for i in 0..4 {
        write(&tmp.path().join(format!("src/o{i}.ts")), "export class O { find() {} }");
    }
    index::run(&p).unwrap();
    let out = q(&p, Target::Symbol("find".into()));
    assert!(out.starts_with("6 symbols match"), "{out}");
    assert!(
        out.contains(" src/models/user.ts#UserRepo.find  find(id: string): User ←1\n"),
        "{out}"
    );
    assert!(out.ends_with("next: caldec query '<file>#<name>'\n"));

    // A full id picks one.
    let out = q(&p, Target::Symbol("src/other.ts#Other.find".into()));
    assert!(out.starts_with("src/other.ts#Other.find :1\n"), "{out}");
    assert!(out.contains("no known users"));

    // Unknown names are an error with a hint.
    let ix = Index::load(&p).unwrap();
    let err = query::run(&p, &ix, &Target::Symbol("nope".into()), Opts::default()).unwrap_err();
    assert!(
        err.to_string()
            .contains("no symbol or file matches \"nope\""),
        "{err}"
    );
}

#[test]
fn long_user_lists_are_summarized_by_directory() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(&d.join("lib/core.ts"), "export function core() {}");
    for i in 0..12 {
        write(
            &d.join(format!("app/api/r{i}.ts")),
            "import { core } from '../../lib/core';\ncore();",
        );
    }
    write(
        &d.join("app/page.ts"),
        "import { core } from '../lib/core';\ncore();",
    );
    index::run(&p).unwrap();

    let out = q(&p, Target::File("lib/core.ts".into()));
    assert!(
        out.contains("used by: app/api/ 12, app/ 1 (--all to list)\n"),
        "{out}"
    );
    let out = q(&p, Target::Symbol("core".into()));
    assert!(
        out.contains("callers (13): app/api/ 12, app/ 1 (--all to list)\n"),
        "{out}"
    );

    let ix = Index::load(&p).unwrap();
    let all = query::run(&p, &ix, &Target::Symbol("core".into()), Opts { all: true, ..Opts::default() }).unwrap();
    assert!(all.contains("app/api/r0.ts:2"), "{all}");
    assert!(!all.contains("--all to list"));
}

#[test]
fn tidy_signatures() {
    assert_eq!(
        tidy("update( @Param('id') id: string, )"),
        "update(@Param('id') id: string,)"
    );
    assert_eq!(tidy("f( a , b )"), "f(a, b)");
    assert_eq!(tidy("g(x: [ string ])"), "g(x: [string])");
    // String contents are untouched.
    assert_eq!(tidy("@Get('( a , b )') h()"), "@Get('( a , b )') h()");
    assert_eq!(tidy(r#"k(s = "x\" ( y")"#), r#"k(s = "x\" ( y")"#);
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
fn query_refreshes_the_index_unless_told_not_to() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    caldec(d, &["init"]);
    write(&d.join("a.ts"), "export function first() {}");
    // No explicit `caldec index`: the query indexes first.
    let (ok, out, _) = caldec(d, &["query", "a.ts"]);
    assert!(ok && out.contains("export function first()"), "{out}");

    write(&d.join("a.ts"), "export function second() {}");
    let (_, stale, _) = caldec(d, &["query", "a.ts", "--no-refresh"]);
    assert!(
        stale.contains("first()"),
        "--no-refresh reads the stored index: {stale}"
    );
    let (_, fresh, _) = caldec(d, &["query", "a.ts"]);
    assert!(fresh.contains("second()"), "{fresh}");
}

#[test]
fn query_targets_resolve_relative_to_cwd() {
    let (tmp, _p) = fixture();
    let d = tmp.path();
    let (ok, out, _) = caldec(&d.join("src"), &["query", "util.ts"]);
    assert!(ok && out.starts_with("src/util.ts: 2 symbols"), "{out}");
    let (ok, out, _) = caldec(&d.join("src"), &["query", "models"]);
    assert!(ok && out.starts_with("src/models/ 1 code file\n"), "{out}");
    let (ok, out, _) = caldec(&d.join("src"), &["query", "."]);
    assert!(ok && out.starts_with("src/ 3 code files\n"), "{out}");
}

#[test]
fn query_respects_the_project_boundary() {
    let (tmp, _p) = fixture();
    let d = tmp.path();
    write(&d.join("packages/inner/x.ts"), "export const x = 1;");
    caldec(&d.join("packages/inner"), &["init"]);

    let (ok, _, err) = caldec(d, &["query", "packages/inner"]);
    assert!(!ok && err.contains("is a separate caldec project"), "{err}");

    let outside = TempDir::new().unwrap();
    write(&outside.path().join("o.ts"), "export const o = 1;");
    let (ok, _, err) = caldec(d, &["query", outside.path().join("o.ts").to_str().unwrap()]);
    assert!(!ok && err.contains("outside the project"), "{err}");

    let (ok, _, err) = caldec(d, &["query", "packages/inner/x.ts"]);
    assert!(
        !ok && err.contains("is in a separate caldec project (packages/inner/"),
        "{err}"
    );
    let (ok, _, err) = caldec(d, &["query", "packages/inner/x.ts#x"]);
    assert!(!ok && err.contains("separate caldec project"), "{err}");
    // The root-relative fallback can't step into the nested project either.
    let (ok, _, err) = caldec(&d.join("src"), &["query", "packages/inner"]);
    assert!(!ok && err.contains("separate caldec project"), "{err}");
}

#[test]
fn printed_paths_work_from_any_directory() {
    // Caldec prints root-relative paths; pasting them back must not need a `cd`.
    let (tmp, _p) = fixture();
    let d = tmp.path();
    let sub = d.join("src/models");
    let (ok, out, _) = caldec(&sub, &["query", "src/util.ts"]);
    assert!(ok && out.starts_with("src/util.ts: 2 symbols"), "{out}");
    let (ok, out, _) = caldec(&sub, &["query", "src/"]);
    assert!(ok && out.starts_with("src/ 3 code files\n"), "{out}");
    let (ok, out, err) = caldec(&sub, &["query", "src/models/user.ts#UserRepo.find"]);
    assert!(
        ok && out.starts_with("src/models/user.ts#UserRepo.find "),
        "{out}{err}"
    );
    // ... and the cwd-relative spelling still works.
    let (ok, out, _) = caldec(&sub, &["query", "user.ts#UserRepo.find"]);
    assert!(
        ok && out.starts_with("src/models/user.ts#UserRepo.find "),
        "{out}"
    );
    let (ok, out, _) = caldec(&sub, &["graph", "src/util.ts"]);
    assert!(ok && !out.is_empty(), "{out}");
    let (ok, out, _) = caldec(&sub, &["symbols", "src/util.ts"]);
    assert!(ok && !out.is_empty(), "{out}");
}

#[test]
fn cwd_relative_paths_win_over_root_relative() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    caldec(d, &["init", "--no-agent-files"]);
    write(&d.join("a.ts"), "export function top() {}");
    write(&d.join("pkg/a.ts"), "export function inner() {}");
    let (ok, out, _) = caldec(&d.join("pkg"), &["query", "a.ts"]);
    assert!(ok && out.starts_with("pkg/a.ts:"), "{out}");
    let (ok, out, _) = caldec(&d.join("pkg"), &["query", "."]);
    assert!(ok && out.starts_with("pkg/ "), "{out}");
}

/// The list of names that contain a word. On these small projects a plain
/// query answers with the source instead (`tests/gather.rs`).
fn names(p: &Project, word: &str) -> String {
    let opts = Opts { sites: true, ..Opts::default() };
    query::run(p, &Index::load(p).unwrap(), &Target::Symbol(word.into()), opts).unwrap()
}

#[test]
fn unknown_names_fall_back_to_a_substring_search() {
    let (_tmp, p) = fixture();
    let out = names(&p, "userre");
    let lines: Vec<&str> = out.lines().collect();
    assert!(
        lines[0].starts_with("no symbol named \"userre\"; "),
        "{out}"
    );
    // Most used first; unique names stand alone, ready to query.
    assert_eq!(lines[1], " UserRepo  class UserRepo ←1", "{out}");
    assert_eq!(
        lines[2], " UserRepo.find  find(id: string): User ←1",
        "{out}"
    );
    assert!(
        out.ends_with("or: caldec query userre <dir>/ (the source there that mentions it, if short)\n"),
        "{out}"
    );
    // Case-insensitive, and still an error when nothing contains it.
    assert!(names(&p, "HELP").contains(" helper  "));
    let ix = Index::load(&p).unwrap();
    assert!(query::run(&p, &ix, &Target::Symbol("zzz".into()), Opts::default()).is_err());
}

#[test]
fn name_search_ignores_separators_and_finds_modules() {
    let (_tmp, p) = fixture();
    // `user_repo` and `user repo` are how an agent might spell `UserRepo`.
    for spelling in ["user_repo", "user repo", "USER-REPO"] {
        let out = names(&p, spelling);
        assert!(
            out.contains(" UserRepo  class UserRepo"),
            "{spelling}: {out}"
        );
    }
    // A module name isn't a symbol, but its file is the answer.
    let out = names(&p, "service");
    assert!(out.contains("files named after it, outlined:\nsrc/service.ts:\n"), "{out}");
}

#[test]
fn near_misses_list_the_closest_names() {
    let (_tmp, p) = fixture();
    // A real owner with a missing member: its members, closest first.
    let out = q(&p, Target::Symbol("UserRepo.findUser".into()));
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines[0], "UserRepo has no member \"findUser\"; its 2 members, closest first:",
        "{out}"
    );
    assert!(lines[1].starts_with(" UserRepo.find "), "{out}");
    // Several words, none containing the whole: names sharing the most words.
    let out = q(&p, Target::Symbol("load_user_record".into()));
    assert!(
        out.starts_with("no symbol contains \"load_user_record\"; "),
        "{out}"
    );
    assert!(out.contains(" UserRepo.load "), "{out}");
    // `help` stands for `helper`; `hel` is too short to stand for anything.
    assert!(q(&p, Target::Symbol("help_me".into())).contains(" helper "));
    let ix = Index::load(&p).unwrap();
    assert!(query::run(&p, &ix, &Target::Symbol("hel_me".into()), Opts::default()).is_err());
}

#[test]
fn partial_paths_resolve_to_files_and_directories() {
    let (_tmp, p) = fixture();
    let out = q(&p, Target::Symbol("user.ts".into()));
    assert!(out.starts_with("src/models/user.ts: "), "{out}");
    let out = q(&p, Target::Symbol("models/".into()));
    assert!(out.starts_with("src/models/ "), "{out}");
    let ix = Index::load(&p).unwrap();
    let err = query::run(
        &p,
        &ix,
        &Target::Symbol("lib/user.ts".into()),
        Opts::default(),
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("no indexed code file or directory ends in"),
        "{err}"
    );
    // Through the CLI, with grep's `-i` accepted out of habit.
    let (ok, out, err) = caldec(p.root(), &["query", "-i", "util.ts"]);
    assert!(ok && out.starts_with("src/util.ts: "), "{out}{err}");
}

#[test]
fn inherited_methods_dispatch_to_the_subclass() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(
        &d.join("src/base.ts"),
        "export abstract class Runner {
  execute() { this.check(); return this.run(); }
  protected check() {}
  protected abstract run(): number;
}",
    );
    write(
        &d.join("src/one.ts"),
        "import { Runner } from './base';
export class OneRunner extends Runner {
  protected run() { return 1; }
}
export class LoudRunner extends OneRunner {
  protected check() {}
}",
    );
    index::run(&p).unwrap();

    // An inherited method, seen from a subclass: `this.` calls go to its overrides.
    let out = q(&p, Target::Symbol("LoudRunner.execute".into()));
    assert!(
        out.starts_with("LoudRunner.execute is inherited; calls below are resolved for LoudRunner:\nsrc/base.ts#Runner.execute :2\n"),
        "{out}"
    );
    assert!(
        out.contains("calls (2): LoudRunner.check:2, OneRunner.run:2"),
        "{out}"
    );

    // The base method lists its overrides, and calls to it say they exist.
    let out = q(&p, Target::Symbol("Runner.run".into()));
    assert!(out.contains("overridden in (1): OneRunner.run :3"), "{out}");
    let out = q(&p, Target::Symbol("Runner.execute".into()));
    assert!(
        out.contains("Runner.check:2 (1 override), Runner.run:2 (1 override)"),
        "{out}"
    );
}

#[test]
fn python_subclasses_dispatch_too() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(
        &d.join("app/base.py"),
        "class Job:\n    def start(self):\n        return self.work()\n\n    def work(self):\n        raise NotImplementedError\n",
    );
    write(
        &d.join("app/jobs.py"),
        "from app.base import Job\n\n\nclass Email(Job):\n    def work(self):\n        return 1\n",
    );
    index::run(&p).unwrap();
    let out = q(&p, Target::Symbol("Email.start".into()));
    assert!(out.contains("calls (1): Email.work:3"), "{out}");
    let out = q(&p, Target::Symbol("Job.work".into()));
    assert!(out.contains("overridden in (1): Email.work :5"), "{out}");
}

#[test]
fn ambiguous_names_keep_their_path() {
    // `fmt` is defined in two files, so a bare name wouldn't say which one.
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(
        &d.join("a/fmt.ts"),
        "export function fmt() {}\nexport function only() {}",
    );
    write(&d.join("b/fmt.ts"), "export function fmt() {}");
    write(
        &d.join("main.ts"),
        "import { fmt, only } from './a/fmt';\nexport function go() { fmt(); only(); }",
    );
    caldec::index::run(&p).unwrap();
    let out = q(&p, Target::File("main.ts".into()));
    assert!(out.contains("  → only, a/fmt.ts#fmt\n"), "{out}");
}

#[test]
fn field_decorators_are_left_out_of_views() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(
        &d.join("cfg.ts"),
        "export class Cfg {
  @Meta({ group: 'a)b', description: \"x\" })
  @IsOptional()
  PORT: number = 3000;
  @Get(':id') find(id: string) {}
}",
    );
    caldec::index::run(&p).unwrap();
    let out = q(&p, Target::File("cfg.ts".into()));
    assert!(out.contains("\n 2-4 PORT: number\n"), "{out}");
    // Method decorators carry meaning (routes): kept.
    assert!(out.contains("@Get(':id') find(id: string)"), "{out}");
    // The symbol view still has the whole signature.
    let detail = q(&p, Target::Symbol("Cfg.PORT".into()));
    assert!(detail.contains("@IsOptional() PORT"), "{detail}");
}

#[test]
fn truncated_decorated_fields_show_their_name() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    let long = "x".repeat(300);
    write(
        &d.join("cfg.ts"),
        &format!(
            "export class Cfg {{\n  @Meta({{ d: '{long}' }})\n  LONG_SETTING_NAME: string;\n}}"
        ),
    );
    caldec::index::run(&p).unwrap();
    let out = q(&p, Target::File("cfg.ts".into()));
    assert!(out.contains("\n 2-3 LONG_SETTING_NAME\n"), "{out}");
}

#[test]
fn caller_summaries_drill_into_the_dominant_directory_and_all_lists_one_per_line() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(&d.join("src/lib/hook.ts"), "export function useThing() {}");
    // 12 callers under src/modules/a, 6 under src/modules/b, 2 under src/pages.
    let mut n = 0;
    for (dir, count) in [
        ("src/modules/a", 12),
        ("src/modules/b", 6),
        ("src/pages", 2),
    ] {
        for _ in 0..count {
            n += 1;
            write(
                &d.join(format!("{dir}/c{n}.ts")),
                &format!(
                    "import {{ useThing }} from '{}lib/hook';\nexport function c{n}() {{ useThing(); }}",
                    "../".repeat(dir.matches('/').count())
                ),
            );
        }
    }
    caldec::index::run(&p).unwrap();
    let out = q(&p, Target::Symbol("useThing".into()));
    // `src/` holds everything and `src/modules/` 18 of 20: split down to a/ and b/.
    assert!(
        out.contains(
            "callers (20): src/modules/a/ 12, src/modules/b/ 6, src/pages/ 2 (--all to list)\n"
        ),
        "{out}"
    );
    let ix = Index::load(&p).unwrap();
    let all = query::run(
        &p,
        &ix,
        &Target::Symbol("useThing".into()),
        Opts { all: true, ..Opts::default() },
    )
    .unwrap();
    assert!(
        all.contains("callers (20):\n  src/modules/a/c1.ts  c1:2\n"),
        "{all}"
    );
    assert_eq!(
        all.lines().filter(|l| l.starts_with("  src/")).count(),
        20,
        "{all}"
    );
}

#[test]
fn sites_list_every_definition_import_and_call_line() {
    let (_tmp, p) = fixture();
    let ix = Index::load(&p).unwrap();
    let sites = Opts { sites: true, ..Opts::default() };
    let out = query::run(&p, &ix, &Target::Symbol("helper".into()), sites).unwrap();
    assert!(out.starts_with("src/util.ts#helper :1\nsites (4 in 2 files):\n"), "{out}");
    assert!(out.contains("src/service.ts\n 2 import  import { helper } from './util';\n"), "{out}");
    // Both calls, not just the first per caller.
    assert!(out.contains(" 12 call  helper();\n"), "{out}");
    assert!(out.contains(" 16 call  helper();\n"), "{out}");
    assert!(out.contains("src/util.ts\n 1 def  export function helper() {}\n"), "{out}");
}

#[test]
fn sites_add_plain_mentions_only_for_unique_names() {
    let (_tmp, p) = fixture();
    let ix = Index::load(&p).unwrap();
    let sites = Opts { sites: true, ..Opts::default() };
    // `User` is unique: its use as a return type in service.ts is listed.
    let out = query::run(&p, &ix, &Target::Symbol("User".into()), sites).unwrap();
    assert!(out.contains(" 11 text  ): User {\n"), "{out}");
    assert!(out.contains("text: other lines in these files that mention the name\n"), "{out}");
    // A name two symbols share: only real calls and imports.
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(&d.join("a.ts"), "export function go() {}\n");
    write(&d.join("b.ts"), "export class B { go() {} }\n");
    write(&d.join("c.ts"), "import { go } from './a';\n// go somewhere\ngo();\n");
    index::run(&p).unwrap();
    let ix = Index::load(&p).unwrap();
    let out = query::run(&p, &ix, &Target::Symbol("a.ts#go".into()), sites).unwrap();
    assert!(out.contains("c.ts\n 1 import  import { go } from './a';\n 3 call  go();\n"), "{out}");
    assert!(!out.contains("go somewhere"), "{out}");
    assert!(out.contains("only calls and imports are listed"), "{out}");
}

#[test]
fn many_sites_point_to_caldec_apply() {
    let (_tmp, p) = fixture();
    let ix = Index::load(&p).unwrap();
    let sites = Opts { sites: true, ..Opts::default() };
    // 4 sites: below the threshold, no hint.
    let out = query::run(&p, &ix, &Target::Symbol("helper".into()), sites).unwrap();
    assert!(!out.contains("caldec apply"), "{out}");
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    let calls = "go();\n".repeat(query::APPLY_HINT_SITES);
    write(&d.join("a.ts"), &format!("export function go() {{}}\nfunction f() {{\n{calls}}}\n"));
    index::run(&p).unwrap();
    let ix = Index::load(&p).unwrap();
    let out = query::run(&p, &ix, &Target::Symbol("go".into()), sites).unwrap();
    assert!(out.lines().last().unwrap().starts_with("to change many of these lines, use one `caldec apply"), "{out}");
}

#[test]
fn file_view_names_repeated_calls() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(&d.join("log.ts"), "export function log() {}\nexport function once() {}\n");
    // `log` on 5 lines across two functions; `once` on 1.
    write(
        &d.join("a.ts"),
        "import { log, once } from './log';\nfunction f() {\nlog();\nlog();\nlog();\n}\nfunction g() {\nlog();\nlog(); log();\nonce();\n}\n",
    );
    index::run(&p).unwrap();
    let ix = Index::load(&p).unwrap();
    let out = query::run(&p, &ix, &Target::File("a.ts".into()), Opts::default()).unwrap();
    assert!(out.contains("repeated calls: log ×5 (`caldec query --sites <name>`"), "{out}");
    assert!(!out.contains("once ×"), "{out}");
    let out = query::run(&p, &ix, &Target::File("log.ts".into()), Opts::default()).unwrap();
    assert!(!out.contains("repeated calls"), "{out}");
}

#[test]
fn code_shows_numbered_source_capped() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    let body: String = (0..100).map(|i| format!("  const v{i} = {i};\n")).collect();
    write(&d.join("a.ts"), &format!("export function small() {{\n  return 1;\n}}\nexport function big() {{\n{body}}}\n"));
    index::run(&p).unwrap();
    let ix = Index::load(&p).unwrap();
    let code = Opts { code: true, ..Opts::default() };
    let out = query::run(&p, &ix, &Target::Symbol("small".into()), code).unwrap();
    assert_eq!(out, "a.ts#small :1-3\nno known users (calls are matched by name; dynamic use isn't seen)\ncode:\n1 export function small() {\n2   return 1;\n3 }\n");
    let out = query::run(&p, &ix, &Target::Symbol("big".into()), code).unwrap();
    assert!(out.contains("code, folded (102 lines; read the ranges you need, or --all):\n4 export function big() {\n"), "{out}");
    assert!(out.ends_with("… (up to 105)\n"), "{out}");
    let all = Opts { code: true, all: true, ..Opts::default() };
    let out = query::run(&p, &ix, &Target::Symbol("big".into()), all).unwrap();
    assert!(out.ends_with("105 }\n"), "{out}");
}

#[test]
fn names_can_be_written_as_in_code() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(&d.join("src/project.rs"), "pub struct Project;\nimpl Project {\n    pub fn init() {}\n}\n");
    write(&d.join("src/query.rs"), "pub fn run() {}\n");
    write(&d.join("src/index/mod.rs"), "pub fn run() {}\n");
    index::run(&p).unwrap();
    let ix = Index::load(&p).unwrap();
    for (name, id) in [
        ("Project::init", "src/project.rs#Project.init"),
        ("caldec::project::Project::init()", "src/project.rs#Project.init"),
        ("src/project.rs#Project::init", "src/project.rs#Project.init"),
        ("query::run", "src/query.rs#run"),
        ("crate::index::run", "src/index/mod.rs#run"),
        ("init()", "src/project.rs#Project.init"),
    ] {
        let out = query::run(&p, &ix, &Target::Symbol(name.into()), Opts::default()).unwrap();
        assert!(out.starts_with(&format!("{id} :")), "{name}: {out}");
    }
}

#[test]
fn the_code_of_a_long_class_stops_at_its_methods() {
    let body: String = (0..90).map(|i| format!("        x{i} = {i}\n")).collect();
    let src = format!("class Big:\n    \"\"\"Does it.\"\"\"\n    LIMIT = 3\n\n    def first(self):\n{body}\n    def second(self):\n        return 2\n");
    let small = "class Small:\n    def only(self):\n        return 1\n".to_string();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("big.py"), src).unwrap();
    std::fs::write(tmp.path().join("small.py"), small).unwrap();
    let p = caldec::project::Project::init(tmp.path()).unwrap().0;
    caldec::index::run(&p).unwrap();
    let ix = caldec::query::Index::load(&p).unwrap();
    let ask = |name: &str, all: bool| {
        let opts = Opts { code: true, all, ..Opts::default() };
        caldec::query::run(&p, &ix, &caldec::query::Target::Symbol(name.into()), opts).unwrap()
    };
    let out = ask("Big", false);
    assert!(out.contains(" def second(self)"), "the outline stays: {out}");
    assert!(out.ends_with("3     LIMIT = 3\nits methods' source, several at once: caldec query Big.first Big.<other> --code\n"), "{out}");
    assert!(ask("Big", true).contains("x89 = 89"));
    assert!(ask("Big.second", false).contains("        return 2\n"));
    assert!(ask("Small", false).contains("        return 1\n"));
}

#[test]
fn a_long_function_is_folded_to_its_outline() {
    let inner = |n: usize| -> String { (0..n).map(|i| format!("    step{i}();\n")).collect() };
    let src = format!(
        "export function big() {{\n  const a = 1;\n\n  const save = () => {{\n{}  }};\n  if (a) {{\n    save();\n  }}\n  return a;\n}}\n",
        inner(100)
    );
    let lines: Vec<String> = src.lines().map(str::to_string).collect();
    let view = caldec::fold::fold(&lines, 1, lines.len(), 80);
    assert_eq!(
        view,
        [
            "1 export function big() {",
            "2   const a = 1;",
            "4-105   const save = () => { … };",
            "106   if (a) {",
            "107     save();",
            "108   }",
            "109   return a;",
            "110 }",
        ]
    );
    // What fits is shown as it is.
    assert_eq!(caldec::fold::fold(&lines, 1, 4, 80).len(), 3);
}

#[test]
fn a_big_files_outline_is_shortened() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    let fns: String = (0..60)
        .map(|i| format!("pub fn handler_{i}(State(state): State<AppState>, f: fn(u8) -> u8, ids: HashMap<String, Vec<u32>>) -> Result<u32, String> {{\n    other()\n}}\n"))
        .collect();
    write(&d.join("src/big.rs"), &format!("pub struct Row {{\n    pub id: u32,\n    pub name: Option<String>,\n}}\nfn other() {{}}\n{fns}"));
    write(&d.join("src/small.rs"), "pub struct Cell {\n    pub id: u32,\n}\n");
    index::run(&p).unwrap();
    let ix = Index::load(&p).unwrap();
    let ask = |f: &str, all: bool| {
        query::run(&p, &ix, &Target::File(f.into()), Opts { all, ..Opts::default() }).unwrap()
    };
    let out = ask("src/big.rs", false);
    assert!(out.contains("\nshortened: "), "{out}");
    assert!(out.contains("1-4 pub struct Row\n id, name\n"), "{out}");
    assert!(out.contains("\n6-8 pub fn handler_0(State(state), f, ids) -> Result<u32, String>\n9-11 "), "{out}");
    let all = ask("src/big.rs", true);
    assert!(!all.contains("shortened") && all.contains(" 2 pub id: u32\n") && all.contains("→ other"), "{all}");
    assert!(ask("src/small.rs", false).ends_with("1-3 pub struct Cell\n 2 pub id: u32\n"));
}

#[test]
fn a_name_search_in_a_directory_stays_there() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(&d.join("web/src/Side.ts"), "export interface Side {\n  jobs: string[]\n}\n");
    let filler: String = (0..90).map(|i| format!("    jobs = load_jobs({i}, 'a long enough line to make it too much source')\n")).collect();
    write(&d.join("api/job_service.py"), &format!("class JobService:\n    def list(self, db: Db, limit: int = 5) -> list:\n        return []\n\ndef run_jobs():\n{filler}"));
    write(&d.join("api/main.py"), &format!("def start():\n{filler}\ndef stop_jobs():\n{filler}"));
    write(&d.join("api/tests/test_jobs.py"), "def test_jobs():\n    pass\n");
    index::run(&p).unwrap();
    let mut ix = Index::load(&p).unwrap();
    ix.scope = "api".into();
    let out = query::run(&p, &ix, &Target::Symbol("jobs".into()), Opts::default()).unwrap();
    // The only symbol with that exact name is in web/, so it's just mentioned.
    assert!(out.starts_with("\"jobs\" is web/src/Side.ts#Side.jobs; 4 symbols in api/ contain \"jobs\""), "{out}");
    assert!(out.contains(" stop_jobs  def stop_jobs()\n") && !out.contains("test_jobs"), "{out}");
    assert!(out.contains("files named after it, outlined:\napi/job_service.py:\n1-3 class JobService\n 2-3 def list(self, db, limit) -> list\n"), "{out}");
    // A route is about its last fixed part.
    for route in ["/jobs", "GET /jobs/{id}", "/api/jobs/:id?all=1"] {
        assert_eq!(query::run(&p, &ix, &Target::Symbol(route.into()), Opts::default()).unwrap(), out, "{route}");
    }
    assert!(query::run(&p, &ix, &Target::Symbol("src/nope.ts".into()), Opts::default()).is_err());
    // A directory that holds just one other: that one's content.
    let out = query::run(&p, &ix, &Target::Directory("web".into()), Opts::default()).unwrap();
    assert!(out.contains("web/src/ 1 code file\n Side.ts: Side\n"), "{out}");
}

#[test]
fn sites_of_a_field_list_the_lines_that_use_it() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(
        &d.join("app/models.py"),
        "class Check:\n    desc = ''\n    name = ''\n\n    def to_dict(self):\n        return {\"desc\": self.desc}\n",
    );
    write(
        &d.join("app/views.py"),
        "from app.models import Check\n\n\ndef copy(check):\n    new = Check(desc=check.desc)\n    desc = 'a local'\n    return new\n",
    );
    // Names neither the class nor a `check` variable: left out.
    write(&d.join("app/other.py"), "def f(item):\n    return item.desc\n");
    // Another class declaring the same field: its methods are named under the line.
    write(
        &d.join("app/api.py"),
        "from app.models import Check\n\n\nclass Spec:\n    desc: str = ''\n\n    def check_desc(self):\n        return True\n",
    );
    write(&d.join("app/migrations/0002.py"), "from app.models import Check\nFIELD = 'desc'\n");
    write(&d.join("app/tests/test_views.py"), "from app.models import Check\nassert Check().desc == ''\n");
    write(
        &d.join("templates/details.html"),
        "<p class=\"desc\">{{ check.desc }}</p>\n<textarea name=\"desc\"></textarea>\n<p>desc</p>\n",
    );
    index::run(&p).unwrap();
    let ix = Index::load(&p).unwrap();
    let sites = Opts { sites: true, ..Opts::default() };
    let out = query::run(&p, &ix, &Target::Symbol("Check.desc".into()), sites).unwrap();
    assert!(out.starts_with("app/models.py#Check.desc :2\nsites (6 in 4 files):\n"), "{out}");
    assert!(out.contains("app/models.py\n 2 def  desc = ''\n 6 use  return {\"desc\": self.desc}\n"), "{out}");
    // The keyword argument and the attribute, not the local variable.
    assert!(out.contains("app/views.py\n 5 use  new = Check(desc=check.desc)\n"), "{out}");
    assert!(!out.contains("a local"), "{out}");
    assert!(out.contains("app/api.py\n 5 use  desc: str = ''\n   in Spec :4-8, which also has check_desc :7\n"), "{out}");
    // Not for the field's own class.
    assert!(!out.contains("in Check"), "{out}");
    // In markup, the template expression and the form field, not the CSS class line's plain word.
    assert!(out.contains("templates/details.html\n 1 use  <p class=\"desc\">{{ check.desc }}</p>\n 2 use  <textarea name=\"desc\"></textarea>\n"), "{out}");
    assert!(!out.contains("other.py") && !out.contains("app/migrations") && !out.contains(" 3 use  <p>desc"), "{out}");
    assert!(out.contains("(migrations skipped; 1 more in tests aren't listed)"), "{out}");
}

#[test]
fn sites_of_a_field_in_two_languages_list_both_together() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    let p = Project::init(d).unwrap().0;
    write(
        &d.join("backend/src/user.rs"),
        "pub struct User {\n    pub id: u32,\n    pub city: Option<String>,\n}\n\npub struct UserRecord {\n    pub city: Option<String>,\n}\n\npub fn show(user: &User) -> String {\n    user.city.clone().unwrap_or_default()\n}\n",
    );
    write(
        &d.join("frontend/src/types.ts"),
        "export interface User {\n  id: number;\n  city: string | null;\n}\n\nexport function label(user: User) {\n  return user.city ?? '';\n}\n",
    );
    index::run(&p).unwrap();
    let ix = Index::load(&p).unwrap();
    let sites = Opts { sites: true, ..Opts::default() };
    let out = query::run(&p, &ix, &Target::Symbol("User.city".into()), sites).unwrap();
    assert!(
        out.starts_with(
            "User.city is a field in 2 places, listed together:\n backend/src/user.rs#User.city :3 (Rust)\n frontend/src/types.ts#User.city :3 (TypeScript)\nsites (5 in 2 files):\n"
        ),
        "{out}"
    );
    // Both definitions, a same-named field in another struct with its struct, and the uses.
    assert!(
        out.contains("backend/src/user.rs\n 3 def  pub city: Option<String>,\n 7 use  pub city: Option<String>,\n   in UserRecord :6-8\n 11 use  user.city.clone().unwrap_or_default()\n"),
        "{out}"
    );
    assert!(out.contains("frontend/src/types.ts\n 3 def  city: string | null;\n 7 use  return user.city ?? '';\n"), "{out}");
    // Without `--sites`, the two are still told apart.
    let plain = query::run(&p, &ix, &Target::Symbol("User.city".into()), Opts::default()).unwrap();
    assert!(!plain.contains("listed together"), "{plain}");
}
