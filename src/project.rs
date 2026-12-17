//! Project root discovery and the write guard.
//!
//! A project is a directory containing a real (non-symlink) `.caldec/`
//! directory. Every write Caldec makes goes through [`Project::write_internal`],
//! which only permits paths inside `<root>/.caldec/`, or
//! [`Project::write_agent_file`], which only permits the fixed list of agent
//! instruction files in [`AGENT_WRITABLE`].

use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

pub const MARKER: &str = ".caldec";

/// Ignore files inside `.caldec/`, each containing `*` (see [`Project::ensure_ignored`]).
const IGNORE_FILES: &[&str] = &[".gitignore", ".ignore"];

/// The agent instruction files `caldec init` maintains, relative to the root.
pub const AGENT_FILES: &[&str] = &["AGENTS.md", ".claude/skills/caldec/SKILL.md", ".claude/agents/caldec-scout.md", ".claude/agents/caldec-worker.md"];

/// The only paths outside `.caldec/` that Caldec writes: [`AGENT_FILES`], plus
/// `CLAUDE.md` when `AGENTS.md` is a symlink to it (a common convention).
pub const AGENT_WRITABLE: &[&str] = &["AGENTS.md", "CLAUDE.md", ".claude/skills/caldec/SKILL.md", ".claude/agents/caldec-scout.md", ".claude/agents/caldec-worker.md"];

#[derive(Debug)]
pub struct Project {
    root: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub enum InitOutcome {
    Created,
    AlreadyInitialized,
}

/// True if `dir` contains a real `.caldec` directory (symlinks don't count).
pub fn is_project_root(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join(MARKER))
        .map(|m| m.is_dir())
        .unwrap_or(false)
}

impl Project {
    /// Initialize a project in `dir`. Idempotent.
    pub fn init(dir: &Path) -> Result<(Project, InitOutcome)> {
        let root = dir
            .canonicalize()
            .with_context(|| format!("cannot resolve {}", dir.display()))?;
        let marker = root.join(MARKER);
        match fs::symlink_metadata(&marker) {
            Ok(m) if m.is_dir() => return Ok((Project { root }, InitOutcome::AlreadyInitialized)),
            Ok(_) => bail!("{} exists but is not a directory", marker.display()),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).context(format!("cannot inspect {}", marker.display())),
        }
        fs::create_dir(&marker).with_context(|| format!("cannot create {}", marker.display()))?;
        let project = Project { root };
        project.write_internal("config", b"version=1\n")?;
        Ok((project, InitOutcome::Created))
    }

    /// Find the project containing `start`: the nearest ancestor (or `start`
    /// itself) with a real `.caldec/` directory.
    pub fn discover(start: &Path) -> Result<Project> {
        let start = start
            .canonicalize()
            .with_context(|| format!("cannot resolve {}", start.display()))?;
        match start.ancestors().find(|dir| is_project_root(dir)) {
            Some(root) => Ok(Project {
                root: root.to_path_buf(),
            }),
            None => bail!(
                "not a caldec project: no .caldec/ in {} or any parent (run `caldec init`)",
                start.display()
            ),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolve a path the user (or an agent) typed to a project-relative,
    /// `/`-separated path. This is the one place user-supplied paths enter
    /// Caldec, so every command interprets them the same way.
    ///
    /// `arg` is tried relative to `cwd` first, then relative to the project
    /// root, so paths copied from Caldec's output (always root-relative) work
    /// from any directory. Returns `None` if neither exists.
    ///
    /// Errors, rather than falling back, when the path that exists is outside
    /// the root or inside a nested project: those are never ours.
    pub fn locate(&self, cwd: &Path, arg: &str) -> Result<Option<String>> {
        let candidates = [cwd.join(arg), self.root.join(arg)];
        let Some(abs) = candidates.iter().find_map(|p| p.canonicalize().ok()) else {
            return Ok(None);
        };
        let Ok(rel) = abs.strip_prefix(&self.root) else {
            bail!("{} is outside the project", abs.display());
        };
        if let Some(nested) = abs
            .ancestors()
            .take_while(|dir| *dir != self.root)
            .find(|dir| is_project_root(dir))
        {
            if nested == abs {
                bail!(
                    "{}/ is a separate caldec project (run caldec from inside it)",
                    display_rel(rel)
                );
            }
            let nested = nested.strip_prefix(&self.root).expect("under root");
            bail!(
                "{} is in a separate caldec project ({}/, run caldec from inside it)",
                display_rel(rel),
                display_rel(nested)
            );
        }
        Ok(Some(display_rel(rel)))
    }

    /// Make `.caldec/` invisible to git and to search tools. Without this,
    /// an agent's `grep -r`/ripgrep search for a symbol also returns its lines
    /// in the index files, often several times the size of the real hits.
    /// `.gitignore` covers git and ripgrep inside a git repository; `.ignore`
    /// covers ripgrep and fd outside one. Written only when missing, so
    /// projects initialized before this existed get them on their next index.
    pub fn ensure_ignored(&self) -> Result<()> {
        for name in IGNORE_FILES {
            if !self.exists_internal(name)? {
                self.write_internal(
                    name,
                    b"# Caldec's index: not source, not for search or version control.\n*\n",
                )?;
            }
        }
        Ok(())
    }

    pub fn caldec_dir(&self) -> PathBuf {
        self.root.join(MARKER)
    }

    /// Atomically write `contents` to `<root>/.caldec/<rel>`.
    pub fn write_internal(&self, rel: &str, contents: &[u8]) -> Result<()> {
        let path = self.resolve_internal(rel, true)?;
        write_atomic(&path, contents)
    }

    /// Atomically write `contents` to `<root>/<rel>`, where `rel` must be one
    /// of [`AGENT_WRITABLE`].
    ///
    /// Same rules as [`Project::write_internal`]: no symlinks anywhere on the
    /// way, and it never writes into a nested project.
    pub fn write_agent_file(&self, rel: &str, contents: &[u8]) -> Result<()> {
        let path = self.resolve_agent_file(rel, true)?;
        write_atomic(&path, contents)
    }

    /// Read a project source file (`caldec apply`), with the checks of
    /// [`Project::write_source`]. `None` if it doesn't exist.
    pub fn read_source(&self, rel: &str) -> Result<Option<Vec<u8>>> {
        let path = self.resolve_source(rel)?;
        read_optional(&path)
    }

    /// Atomically overwrite an existing project source file (`caldec apply`).
    ///
    /// The third and last kind of write: never inside `.caldec/`, never
    /// through a symlink, never into a nested project, never outside the
    /// root, and only a file that already exists (new files are the
    /// agent's editor's job). The caller checks that Caldec tracks it.
    pub fn write_source(&self, rel: &str, contents: &[u8]) -> Result<()> {
        let path = self.resolve_source(rel)?;
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            bail!("refusing {rel:?}: not an existing regular file");
        }
        write_atomic(&path, contents)
    }

    fn resolve_source(&self, rel: &str) -> Result<PathBuf> {
        if Path::new(rel).components().next().is_some_and(|c| c.as_os_str() == MARKER) {
            bail!("refusing {rel:?}: inside .caldec/");
        }
        let path = resolve_under(&self.root, rel, false, "source file")?;
        for dir in path.ancestors().skip(1) {
            if dir == self.root {
                break;
            }
            if is_project_root(dir) {
                bail!("refusing {}: inside a nested caldec project", path.display());
            }
        }
        Ok(path)
    }

    /// Read `<root>/<rel>` for one of [`AGENT_WRITABLE`]. `None` if it doesn't exist.
    pub fn read_agent_file(&self, rel: &str) -> Result<Option<Vec<u8>>> {
        let path = self.resolve_agent_file(rel, false)?;
        read_optional(&path)
    }

    /// Read `<root>/.caldec/<rel>`. Returns `None` if it doesn't exist.
    /// A reader for many files under `.caldec/`: see [`InternalReader`].
    pub fn reader(&self) -> InternalReader<'_> {
        InternalReader {
            base: self.caldec_dir(),
            checked: HashSet::new(),
            _project: self,
        }
    }

    pub fn read_internal(&self, rel: &str) -> Result<Option<Vec<u8>>> {
        let path = self.resolve_internal(rel, false)?;
        read_optional(&path)
    }

    /// True if `<root>/.caldec/<rel>` exists (same path rules as reads).
    pub fn exists_internal(&self, rel: &str) -> Result<bool> {
        let path = self.resolve_internal(rel, false)?;
        Ok(fs::symlink_metadata(path).is_ok())
    }

    /// Remove the file `<root>/.caldec/<rel>`. Missing files are fine.
    ///
    /// Removes a single file, then any parent directories inside `.caldec/`
    /// that are left empty. Directories are only removed with
    /// `fs::remove_dir`, which refuses anything that isn't empty, so this can
    /// never delete more than the one file. `.caldec/` itself is never removed.
    pub fn remove_internal(&self, rel: &str) -> Result<()> {
        let path = self.resolve_internal(rel, false)?;
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).context(format!("cannot remove {}", path.display())),
        }
        let caldec = self.caldec_dir();
        for dir in path.ancestors().skip(1) {
            // Stops at .caldec/ itself, and at the first directory that isn't
            // empty (or can't be removed for any other reason).
            if dir == caldec || fs::remove_dir(dir).is_err() {
                break;
            }
        }
        Ok(())
    }

    /// Validate `rel` and map it to a path inside `.caldec/`.
    ///
    /// Rejects anything that isn't a plain relative path, and refuses to pass
    /// through symlinks, so the result can't point outside `.caldec/`.
    /// With `create_dirs`, missing parent directories are created.
    fn resolve_internal(&self, rel: &str, create_dirs: bool) -> Result<PathBuf> {
        resolve_under(&self.caldec_dir(), rel, create_dirs, "internal path")
    }

    /// Map one of [`AGENT_WRITABLE`] to its path under the root, with the same
    /// checks as [`Project::resolve_internal`]. Also refuses to go through a
    /// directory that is a nested project.
    fn resolve_agent_file(&self, rel: &str, create_dirs: bool) -> Result<PathBuf> {
        if !AGENT_WRITABLE.contains(&rel) {
            bail!("refusing {rel:?}: not an agent instruction file");
        }
        // Check for nested projects before any directory is created.
        let path = resolve_under(&self.root, rel, false, "agent file")?;
        for dir in path.ancestors().skip(1) {
            if dir == self.root {
                break;
            }
            if is_project_root(dir) {
                bail!(
                    "refusing {}: inside a nested caldec project",
                    path.display()
                );
            }
        }
        if create_dirs {
            resolve_under(&self.root, rel, true, "agent file")?;
        }
        Ok(path)
    }
}

/// Validate `rel` and map it to a path under `base` (a real directory).
///
/// Rejects anything that isn't a plain relative path, and refuses to pass
/// through symlinks, so the result can't point outside `base`.
/// With `create_dirs`, missing parent directories are created.
fn resolve_under(base: &Path, rel: &str, create_dirs: bool, what: &str) -> Result<PathBuf> {
    resolve_checked(base, rel, create_dirs, what, None)
}

/// [`resolve_under`], skipping directories already in `checked` (and adding
/// the ones it checks).
fn resolve_checked(
    base: &Path,
    rel: &str,
    create_dirs: bool,
    what: &str,
    mut checked: Option<&mut HashSet<PathBuf>>,
) -> Result<PathBuf> {
    let rel_path = Path::new(rel);
    let parts: Vec<_> = rel_path.components().collect();
    if parts.is_empty() || !parts.iter().all(|c| matches!(c, Component::Normal(_))) {
        bail!("refusing {what} {rel:?}: must be a plain relative path");
    }

    let mut dir = base.to_path_buf();
    let known = |checked: &Option<&mut HashSet<PathBuf>>, dir: &Path| {
        checked.as_ref().is_some_and(|c| c.contains(dir))
    };
    if !known(&checked, &dir) {
        ensure_real_dir(&dir)?;
        if let Some(c) = checked.as_mut() {
            c.insert(dir.clone());
        }
    }
    for part in &parts[..parts.len() - 1] {
        dir.push(part);
        if known(&checked, &dir) {
            continue;
        }
        match fs::symlink_metadata(&dir) {
            Ok(_) => {
                ensure_real_dir(&dir)?;
                if let Some(c) = checked.as_mut() {
                    c.insert(dir.clone());
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound && create_dirs => {
                match fs::create_dir(&dir) {
                    Ok(()) => {}
                    // Another writer (a parser thread, or a second process)
                    // created it in between: fine if it's a real directory.
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => ensure_real_dir(&dir)?,
                    Err(e) => {
                        return Err(e).context(format!("cannot create {}", dir.display()));
                    }
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => break,
            Err(e) => return Err(e).context(format!("cannot inspect {}", dir.display())),
        }
    }

    let path = base.join(rel_path);
    if let Ok(m) = fs::symlink_metadata(&path)
        && m.file_type().is_symlink()
    {
        bail!("refusing {}: is a symlink", path.display());
    }
    Ok(path)
}

/// Atomically write `contents` to `path` (temp file + rename). Callers must
/// have validated `path` with [`resolve_under`].
///
/// The temp name is unique per process and call, so concurrent writers (e.g.
/// several agents' queries) never share one; the last rename wins and every
/// version is complete. It is created with `create_new`, which refuses to
/// follow anything already at that name.
fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let file_name = path
        .file_name()
        .expect("validated non-empty")
        .to_string_lossy();
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{file_name}.{}.{n}.tmp", std::process::id()));

    // A leftover from a crashed process that had the same id: remove it (a
    // symlink is removed, never followed) so create_new can't be redirected.
    match fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e).context(format!("cannot remove {}", tmp.display())),
    }
    let written = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .with_context(|| format!("cannot create {}", tmp.display()))?;
        f.write_all(contents)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Reads files under `.caldec/` with the checks of [`Project::read_internal`],
/// but inspects each directory once rather than once per file: a query on a
/// large project reads tens of thousands of symbol files that share a few
/// thousand directories, and re-checking every path component of every one of
/// them was a third of the query's time. The file itself is still checked
/// every time.
pub struct InternalReader<'a> {
    base: PathBuf,
    checked: HashSet<PathBuf>,
    _project: &'a Project,
}

impl InternalReader<'_> {
    pub fn read(&mut self, rel: &str) -> Result<Option<Vec<u8>>> {
        let path = resolve_checked(
            &self.base,
            rel,
            false,
            "internal path",
            Some(&mut self.checked),
        )?;
        read_optional(&path)
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).context(format!("cannot read {}", path.display())),
    }
}

fn ensure_real_dir(dir: &Path) -> Result<()> {
    let m =
        fs::symlink_metadata(dir).with_context(|| format!("cannot inspect {}", dir.display()))?;
    if !m.is_dir() {
        bail!("refusing {}: not a real directory", dir.display());
    }
    Ok(())
}

/// A project-relative path as Caldec prints it: `/`-separated, `.` for the root.
fn display_rel(rel: &Path) -> String {
    let s = rel.to_string_lossy().replace('\\', "/");
    if s.is_empty() { ".".into() } else { s }
}
