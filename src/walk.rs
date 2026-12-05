//! Boundary-aware discovery of the files that belong to a project.

use crate::project::{MARKER, Project, is_project_root};
use ignore::{DirEntry, WalkBuilder, WalkState};
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Default)]
pub struct Walk {
    /// Project-relative paths using `/` separators, sorted.
    pub files: Vec<String>,
    /// Entries that couldn't be read or represented, with the reason.
    pub warnings: Vec<String>,
}

/// One walker thread's findings, merged into the shared [`Walk`] when the
/// thread finishes (on drop).
struct Collector<'a> {
    root: &'a Path,
    walk: Walk,
    into: &'a Mutex<Walk>,
}

impl Collector<'_> {
    fn add(&mut self, entry: Result<DirEntry, ignore::Error>) {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                self.walk.warnings.push(e.to_string());
                return;
            }
        };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            return;
        }
        let rel = entry
            .path()
            .strip_prefix(self.root)
            .expect("walk stays under root");
        match rel.to_str() {
            Some(s) if !s.contains(['\n', '\t']) => self.walk.files.push(s.replace('\\', "/")),
            _ => self
                .walk
                .warnings
                .push(format!("skipped unrepresentable path {}", rel.display())),
        }
    }
}

impl Drop for Collector<'_> {
    fn drop(&mut self) {
        let mut into = self.into.lock().expect("walk collector poisoned");
        into.files.append(&mut self.walk.files);
        into.warnings.append(&mut self.walk.warnings);
    }
}

/// List every regular file that belongs to `project`.
///
/// - Never follows symlinks.
/// - Never descends into `.git/`, `.caldec/`, or a nested project
///   (a subdirectory with its own `.caldec/`).
/// - Honors `.gitignore` files inside the project, but not ones above the
///   root or the user's global gitignore, so results depend only on the project.
pub fn walk(project: &Project) -> Walk {
    let root = project.root().to_path_buf();

    // Directories are read on all cores: on a large project the walk was most
    // of a no-op refresh (and so of every query).
    let found = Mutex::new(Walk::default());
    WalkBuilder::new(&root)
        .hidden(false)
        .follow_links(false)
        .parents(false)
        .git_global(false)
        .require_git(false)
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name();
            if name == ".git" || name == MARKER {
                return false;
            }
            let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
            !(is_dir && is_project_root(entry.path()))
        })
        .build_parallel()
        .run(|| {
            // Each worker collects on its own and hands over once, at the end.
            let mut mine = Collector {
                root: &root,
                walk: Walk::default(),
                into: &found,
            };
            Box::new(move |entry| {
                mine.add(entry);
                WalkState::Continue
            })
        });
    let mut out = found.into_inner().expect("walk collector poisoned");

    out.files.sort();
    // Threads finish in any order.
    out.warnings.sort();
    out
}
