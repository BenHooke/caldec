//! Boundary-aware discovery of the files that belong to a project.

use crate::project::{MARKER, Project, is_project_root};
use ignore::WalkBuilder;

#[derive(Debug, Default)]
pub struct Walk {
    /// Project-relative paths using `/` separators, sorted.
    pub files: Vec<String>,
    /// Entries that couldn't be read or represented, with the reason.
    pub warnings: Vec<String>,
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
    let mut out = Walk::default();

    let walker = WalkBuilder::new(&root)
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
        .build();

    for entry in walker {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                out.warnings.push(e.to_string());
                continue;
            }
        };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(&root)
            .expect("walk stays under root");
        match rel.to_str() {
            Some(s) if !s.contains(['\n', '\t']) => out.files.push(s.replace('\\', "/")),
            _ => out
                .warnings
                .push(format!("skipped unrepresentable path {}", rel.display())),
        }
    }

    out.files.sort();
    out
}
