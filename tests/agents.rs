//! Agent instruction files written by `caldec init`: AGENTS.md merging, the
//! skill, and the write guard for paths outside `.caldec/`.

use caldec::agents::{
    self, AGENTS_MD, AGENTS_SECTION, BEGIN, END, Outcome, SCOUT, SCOUT_MD, SKILL, WORKER, WORKER_MD, SKILL_MARKER, SKILL_MD,
    merge_agents_md,
};
use caldec::project::Project;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use tempfile::TempDir;

fn init(dir: &Path) -> Project {
    Project::init(dir).unwrap().0
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

fn outcomes(p: &Project) -> Vec<Outcome> {
    agents::install(p)
        .unwrap()
        .into_iter()
        .map(|(_, o)| o)
        .collect()
}

fn block() -> String {
    format!("{BEGIN}\n{AGENTS_SECTION}{END}\n")
}

// ---- install ----

#[test]
fn fresh_project_gets_every_file() {
    let tmp = TempDir::new().unwrap();
    let p = init(tmp.path());
    assert_eq!(outcomes(&p), [Outcome::Created, Outcome::Created, Outcome::Created, Outcome::Created]);
    assert_eq!(read(&tmp.path().join(AGENTS_MD)), block());
    assert_eq!(read(&tmp.path().join(SKILL_MD)), SKILL);
    assert_eq!(read(&tmp.path().join(SCOUT_MD)), SCOUT);
    assert_eq!(read(&tmp.path().join(WORKER_MD)), WORKER);
}

#[test]
fn install_is_idempotent() {
    let tmp = TempDir::new().unwrap();
    let p = init(tmp.path());
    agents::install(&p).unwrap();
    assert_eq!(outcomes(&p), [Outcome::Unchanged, Outcome::Unchanged, Outcome::Unchanged, Outcome::Unchanged]);
}

#[test]
fn existing_agents_md_keeps_its_content() {
    let tmp = TempDir::new().unwrap();
    let mine = "# Rules\n\nRun `npm test` before committing.";
    fs::write(tmp.path().join(AGENTS_MD), mine).unwrap();
    let p = init(tmp.path());
    assert_eq!(outcomes(&p)[0], Outcome::Updated);
    assert_eq!(
        read(&tmp.path().join(AGENTS_MD)),
        format!("{mine}\n\n{}", block())
    );
    assert_eq!(outcomes(&p)[0], Outcome::Unchanged);
}

#[test]
fn stale_section_is_replaced_in_place() {
    let tmp = TempDir::new().unwrap();
    let before = "# Top\n\n";
    let after = "\n## Mine\nkeep me\n";
    fs::write(
        tmp.path().join(AGENTS_MD),
        format!("{before}<!-- caldec:begin old wording -->\nold text\n{END}\n{after}"),
    )
    .unwrap();
    let p = init(tmp.path());
    assert_eq!(outcomes(&p)[0], Outcome::Updated);
    assert_eq!(
        read(&tmp.path().join(AGENTS_MD)),
        format!("{before}{}{after}", block())
    );
}

#[test]
fn damaged_markers_leave_agents_md_alone() {
    for text in [
        format!("{BEGIN}\nno end\n"),
        format!("{END}\n{BEGIN}\n"),
        format!("{}{}", block(), block()),
    ] {
        assert!(
            merge_agents_md(Some(&text), AGENTS_SECTION).is_err(),
            "{text}"
        );
    }
    let tmp = TempDir::new().unwrap();
    let damaged = format!("{BEGIN}\nno end\n");
    fs::write(tmp.path().join(AGENTS_MD), &damaged).unwrap();
    let p = init(tmp.path());
    assert!(matches!(outcomes(&p)[0], Outcome::Skipped(_)));
    assert_eq!(read(&tmp.path().join(AGENTS_MD)), damaged);
}

#[test]
fn empty_agents_md_gets_just_the_section() {
    assert_eq!(merge_agents_md(Some(""), AGENTS_SECTION).unwrap(), block());
}

#[test]
fn user_skill_is_never_overwritten() {
    let tmp = TempDir::new().unwrap();
    let p = init(tmp.path());
    let path = tmp.path().join(SKILL_MD);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "my own skill").unwrap();
    assert!(matches!(outcomes(&p)[1], Outcome::Skipped(_)));
    assert_eq!(read(&path), "my own skill");
}

#[test]
fn generated_skill_is_refreshed() {
    let tmp = TempDir::new().unwrap();
    let p = init(tmp.path());
    let path = tmp.path().join(SKILL_MD);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, format!("{SKILL_MARKER} -->\nold version")).unwrap();
    assert_eq!(outcomes(&p)[1], Outcome::Updated);
    assert_eq!(read(&path), SKILL);
}

// ---- guard ----

#[test]
fn agent_writes_are_limited_to_the_fixed_list() {
    let tmp = TempDir::new().unwrap();
    let p = init(tmp.path());
    for rel in [
        "README.md",
        "src/a.ts",
        "../AGENTS.md",
        "/AGENTS.md",
        ".caldec/config",
        ".claude/settings.json",
    ] {
        assert!(p.write_agent_file(rel, b"x").is_err(), "{rel}");
    }
    assert!(!tmp.path().join("README.md").exists());
}

#[test]
fn agent_writes_refuse_symlinked_dirs() {
    let tmp = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let p = init(tmp.path());
    symlink(outside.path(), tmp.path().join(".claude")).unwrap();
    assert!(p.write_agent_file(SKILL_MD, b"x").is_err());
    assert!(fs::read_dir(outside.path()).unwrap().next().is_none());
}

#[test]
fn agent_writes_refuse_symlinked_target() {
    let tmp = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let target = outside.path().join("victim.md");
    fs::write(&target, "untouched").unwrap();
    let p = init(tmp.path());
    symlink(&target, tmp.path().join(AGENTS_MD)).unwrap();
    assert!(p.write_agent_file(AGENTS_MD, b"x").is_err());
    assert!(matches!(outcomes(&p)[0], Outcome::Skipped(_)));
    assert_eq!(read(&target), "untouched");
}

#[test]
fn agents_md_linked_to_claude_md_writes_claude_md() {
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    fs::write(d.join("CLAUDE.md"), "# Project rules\n").unwrap();
    symlink("CLAUDE.md", d.join(AGENTS_MD)).unwrap();
    let p = init(d);
    assert_eq!(outcomes(&p)[0], Outcome::Updated);
    assert_eq!(
        read(&d.join("CLAUDE.md")),
        format!("# Project rules\n\n{}", block())
    );
    assert!(
        fs::symlink_metadata(d.join(AGENTS_MD))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(outcomes(&p)[0], Outcome::Unchanged);
}

#[test]
fn claude_md_is_only_reached_through_a_direct_link() {
    // CLAUDE.md itself a symlink out of the project: never written.
    let tmp = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let d = tmp.path();
    let victim = outside.path().join("CLAUDE.md");
    fs::write(&victim, "untouched").unwrap();
    symlink(&victim, d.join("CLAUDE.md")).unwrap();
    symlink("CLAUDE.md", d.join(AGENTS_MD)).unwrap();
    let p = init(d);
    assert!(matches!(outcomes(&p)[0], Outcome::Skipped(_)));
    assert_eq!(read(&victim), "untouched");

    // A link to some other file in the project: left alone.
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    fs::write(d.join("README.md"), "readme").unwrap();
    symlink("README.md", d.join(AGENTS_MD)).unwrap();
    let p = init(d);
    assert!(matches!(outcomes(&p)[0], Outcome::Skipped(_)));
    assert_eq!(read(&d.join("README.md")), "readme");
}

#[test]
fn init_warns_instead_of_failing_on_agent_file_problems() {
    let tmp = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let d = tmp.path();
    symlink(outside.path(), d.join(".claude")).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_caldec"))
        .arg("init")
        .current_dir(d)
        .output()
        .unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(out.status.success(), "{stderr}");
    assert!(stdout.contains("created AGENTS.md"), "{stdout}");
    assert!(
        stderr.contains("warning: .claude/skills/caldec/SKILL.md not written"),
        "{stderr}"
    );
    assert!(fs::read_dir(outside.path()).unwrap().next().is_none());
}

#[test]
fn agent_writes_refuse_nested_projects() {
    let tmp = TempDir::new().unwrap();
    let p = init(tmp.path());
    init(&{
        let d = tmp.path().join(".claude");
        fs::create_dir(&d).unwrap();
        d
    });
    assert!(p.write_agent_file(SKILL_MD, b"x").is_err());
    assert!(!tmp.path().join(".claude/skills").exists());
}

// ---- templates ----

#[test]
fn skill_starts_with_frontmatter_and_carries_marker() {
    assert!(SKILL.starts_with("---\nname: caldec\ndescription: "));
    let body = SKILL.splitn(3, "---\n").nth(2).unwrap();
    assert!(
        body.starts_with(SKILL_MARKER),
        "marker must follow the frontmatter"
    );
}

#[test]
fn templates_mention_every_command() {
    for cmd in ["query", "status", "index", "graph", "symbols"] {
        assert!(
            SKILL.contains(&format!("caldec {cmd}")),
            "skill misses {cmd}"
        );
    }
    assert!(AGENTS_SECTION.contains(SKILL_MD));
}

#[test]
fn agents_section_stays_small() {
    // Loaded into every agent session: keep it cheap.
    assert!(
        AGENTS_SECTION.len() < 2_000,
        "{} bytes",
        AGENTS_SECTION.len()
    );
}
