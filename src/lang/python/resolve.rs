//! Module resolution for Python, from the file layout.
//!
//! Sources come in the `::` form the adapter writes: `..::a::b` for
//! `from ..a import b`-style relative imports, `a::b` for absolute ones, and
//! `self::x` (from the graph builder) for a submodule of a package.
//!
//! A module `a.b` is `a/b.py` or the package `a/b/__init__.py`; a directory
//! without `__init__.py` is a namespace package. Absolute imports are looked
//! up from each enclosing directory that isn't itself a package (where a
//! script or the top package lives), nearest first, and its `src/`: a file in
//! `backend/app/api/` importing `app.models` finds `backend/app/models.py`.
//! Anything not found in the project is an external package.
//!
//! Only tracked project files are consulted (via [`ProjectFiles`]), so
//! resolution can't leave the project.

use crate::lang::{ImportResolver, ProjectFiles, Resolved};

pub(super) struct PythonResolver<'a> {
    files: &'a dyn ProjectFiles,
}

impl<'a> PythonResolver<'a> {
    pub(super) fn new(files: &'a dyn ProjectFiles) -> Self {
        PythonResolver { files }
    }

    /// The file of module `path` (`a/b`): `a/b.py`, `a/b.pyi` or `a/b/__init__.py`.
    fn module_file(&self, path: &str) -> Option<String> {
        ["py", "pyi"]
            .iter()
            .map(|ext| format!("{path}.{ext}"))
            .chain(["__init__.py", "__init__.pyi"].map(|f| join(path, f)))
            .find(|f| self.files.exists(f))
    }

    fn is_package(&self, dir: &str) -> bool {
        ["__init__.py", "__init__.pyi"]
            .iter()
            .any(|f| self.files.exists(&join(dir, f)))
    }

    /// A module or a namespace package (a directory of tracked files).
    fn is_module_or_dir(&self, path: &str) -> bool {
        self.module_file(path).is_some() || self.files.is_dir(path)
    }

    /// Where `segs` starts from, and how many leading segments that used:
    /// the package for `.`/`..`/`self`, else the root an absolute import
    /// resolves under. `None` for an absolute import of something that isn't
    /// in the project, or a relative one climbing out of it.
    fn base(&self, from: &str, segs: &[&str]) -> Option<(String, usize)> {
        let first = *segs.first()?;
        if first.starts_with('.') {
            let mut dir = parent(from).to_string();
            for _ in 1..first.len() {
                if dir.is_empty() {
                    return None;
                }
                dir = parent(&dir).to_string();
            }
            return Some((dir, 1));
        }
        if first == "self" {
            // Submodules live beside `__init__.py`; a plain module has none.
            let name = from.rsplit('/').next().unwrap_or(from);
            let dir = if name.starts_with("__init__.") {
                parent(from).to_string()
            } else {
                from.rsplit_once('.')
                    .map_or(from, |(stem, _)| stem)
                    .to_string()
            };
            return Some((dir, 1));
        }
        let mut dir = parent(from);
        loop {
            if !self.is_package(dir) {
                for root in [dir.to_string(), join(dir, "src")] {
                    if self.is_module_or_dir(&join(&root, first)) {
                        return Some((root, 0));
                    }
                }
            }
            if dir.is_empty() {
                return None;
            }
            dir = parent(dir);
        }
    }
}

impl ImportResolver for PythonResolver<'_> {
    fn resolve(&self, from: &str, specifier: &str) -> Resolved {
        let segs: Vec<&str> = specifier.split("::").collect();
        let Some((dir, used)) = self.base(from, &segs) else {
            return match segs.first() {
                Some(s) if !s.starts_with('.') && *s != "self" => Resolved::Package(s.to_string()),
                _ => Resolved::Unresolved,
            };
        };
        let rest = &segs[used..];
        let path = join(&dir, &rest.join("/"));
        let file = if rest.is_empty() {
            // `from . import x`: the package itself.
            ["__init__.py", "__init__.pyi"]
                .map(|f| join(&dir, f))
                .into_iter()
                .find(|f| self.files.exists(f))
        } else {
            self.module_file(&path)
        };
        if let Some(file) = file {
            return Resolved::File(file);
        }
        if self.files.is_dir(&path) || path.is_empty() {
            // A namespace package (or `from . import x` without an
            // `__init__.py`): its names can only be submodules, which the
            // graph builder looks up through `module`. Pointing at `from`
            // makes it try them without adding an edge.
            return Resolved::File(from.to_string());
        }
        Resolved::Unresolved
    }

    fn module(&self, from: &str, path: &[&str]) -> Option<String> {
        let (dir, used) = self.base(from, path)?;
        let rest = &path[used..];
        if rest.is_empty() {
            return None;
        }
        self.module_file(&join(&dir, &rest.join("/")))
    }
}

/// Directory part of a project-relative path (`""` at the root).
fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn join(dir: &str, name: &str) -> String {
    match (dir.is_empty(), name.is_empty()) {
        (true, _) => name.to_string(),
        (_, true) => dir.to_string(),
        _ => format!("{dir}/{name}"),
    }
}
