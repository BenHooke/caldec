//! Module path resolution for Rust, from the file layout: `crate::`,
//! `self::`, `super::`, child modules (`a/b.rs` or `a/b/mod.rs`), and other
//! crates in the project by name (from their `Cargo.toml`). Crate roots are
//! `src/lib.rs`, `src/main.rs`, `src/bin/*`, and the files in `tests/`,
//! `examples/` and `benches/`. `#[path]` attributes aren't followed.
//!
//! Only tracked project files are ever read or returned (via
//! [`ProjectFiles`]), so resolution can't leave the project.

use crate::lang::{ImportResolver, ProjectFiles, Resolved};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

pub(super) struct RustResolver<'a> {
    files: &'a dyn ProjectFiles,
    /// Library crate name (`my_crate`) → its root file, loaded on first use.
    crates: RefCell<Option<Rc<HashMap<String, String>>>>,
}

/// Where a module path landed.
enum Walk {
    /// A module (its directory and crate root), after `consumed` segments.
    Module {
        dir: String,
        root: Root,
        consumed: usize,
    },
    /// The first segment names something outside the project (`std`, `serde`).
    External(String),
}

/// A crate root: the directory its top-level modules live in, and its root
/// file (`None` for `tests/` helpers, which belong to several test crates).
#[derive(Clone)]
struct Root {
    dir: String,
    file: Option<String>,
}

impl<'a> RustResolver<'a> {
    pub(super) fn new(files: &'a dyn ProjectFiles) -> Self {
        RustResolver {
            files,
            crates: RefCell::default(),
        }
    }

    /// Library crates in the project: each tracked Cargo.toml with a
    /// `[package]` and a library root. A name claimed twice is left out.
    fn crates(&self) -> Rc<HashMap<String, String>> {
        if let Some(c) = self.crates.borrow().as_ref() {
            return c.clone();
        }
        let mut found: HashMap<String, Option<String>> = HashMap::new();
        for manifest in self.files.named("Cargo.toml") {
            let Some(text) = self.files.read(&manifest) else {
                continue;
            };
            let toml = parse_manifest(&text);
            let Some(package) = toml.package_name else {
                continue;
            };
            let dir = parent(&manifest);
            let root = join(dir, toml.lib_path.as_deref().unwrap_or("src/lib.rs"));
            let Some(root) = normalize(&root).filter(|r| self.files.exists(r)) else {
                continue;
            };
            let name = toml.lib_name.unwrap_or(package).replace('-', "_");
            found
                .entry(name)
                .and_modify(|e| *e = None)
                .or_insert(Some(root));
        }
        let map: HashMap<_, _> = found
            .into_iter()
            .filter_map(|(n, r)| Some((n, r?)))
            .collect();
        let map = Rc::new(map);
        *self.crates.borrow_mut() = Some(map.clone());
        map
    }

    /// The nearest directory at or above `file`'s that has a Cargo.toml.
    fn package_dir(&self, file: &str) -> Option<String> {
        let mut dir = parent(file);
        loop {
            if self.files.exists(&join(dir, "Cargo.toml")) {
                return Some(dir.to_string());
            }
            if dir.is_empty() {
                return None;
            }
            dir = parent(dir);
        }
    }

    /// The crate `file` belongs to.
    fn root_of(&self, file: &str) -> Root {
        let fallback = Root {
            dir: parent(file).to_string(),
            file: None,
        };
        let Some(pkg) = self.package_dir(file) else {
            return fallback;
        };
        let rel = if pkg.is_empty() {
            file
        } else {
            &file[pkg.len() + 1..]
        };
        let at = |p: &str| join(&pkg, p);
        let parts: Vec<&str> = rel.split('/').collect();
        let own = |dir: String| Root {
            dir,
            file: Some(file.to_string()),
        };
        match parts[..] {
            ["src", "main.rs" | "lib.rs"] => own(at("src")),
            ["src", "bin", _] => own(at("src/bin")),
            ["src", "bin", d, ..] => Root {
                dir: at(&format!("src/bin/{d}")),
                file: Some(at(&format!("src/bin/{d}/main.rs"))),
            },
            [top @ ("tests" | "examples" | "benches"), _] => own(at(top)),
            [top @ ("examples" | "benches"), d, ..] => Root {
                dir: at(&format!("{top}/{d}")),
                file: Some(at(&format!("{top}/{d}/main.rs"))),
            },
            ["tests", ..] => Root {
                dir: at("tests"),
                file: None,
            },
            ["src", ..] => {
                let file = ["src/lib.rs", "src/main.rs"]
                    .map(at)
                    .into_iter()
                    .find(|f| self.files.exists(f));
                Root {
                    dir: at("src"),
                    file,
                }
            }
            _ => fallback,
        }
    }

    /// The directory holding `file`'s child modules.
    fn module_dir(&self, file: &str, root: &Root) -> String {
        let name = file.rsplit('/').next().unwrap_or(file);
        if root.file.as_deref() == Some(file) || name == "mod.rs" {
            return parent(file).to_string();
        }
        join(parent(file), name.trim_end_matches(".rs"))
    }

    /// The file defining the module whose children live in `dir`.
    fn module_file(&self, dir: &str, root: &Root) -> Option<String> {
        if dir == root.dir {
            return root.file.clone();
        }
        [format!("{dir}.rs"), join(dir, "mod.rs")]
            .into_iter()
            .find(|f| self.files.exists(f))
    }

    fn is_module(&self, dir: &str) -> bool {
        self.files.exists(&format!("{dir}.rs")) || self.files.exists(&join(dir, "mod.rs"))
    }

    /// Follow `segs` from `from` through modules as far as they go.
    fn walk(&self, from: &str, segs: &[&str]) -> Option<Walk> {
        let mut root = self.root_of(from);
        let here = self.module_dir(from, &root);
        let first = *segs.first()?;
        let (mut dir, mut i) = match first {
            "crate" => (root.dir.clone(), 1),
            "self" => (here, 1),
            "super" => {
                let mut dir = here;
                let mut i = 0;
                while segs.get(i) == Some(&"super") {
                    if dir == root.dir || dir.is_empty() {
                        return None; // above the crate root
                    }
                    dir = parent(&dir).to_string();
                    i += 1;
                }
                (dir, i)
            }
            name => {
                // `::name` names a crate; `name` may also be a child module.
                let (name, skip) = if name.is_empty() {
                    (*segs.get(1)?, 2)
                } else {
                    (name, 1)
                };
                let child = join(&here, name);
                if skip == 1 && self.is_module(&child) {
                    (child, 1)
                } else if let Some(lib) = self.crates().get(name) {
                    root = Root {
                        dir: parent(lib).to_string(),
                        file: Some(lib.clone()),
                    };
                    (root.dir.clone(), skip)
                } else {
                    return Some(Walk::External(name.to_string()));
                }
            }
        };
        while let Some(seg) = segs.get(i) {
            let child = join(&dir, seg);
            if !self.is_module(&child) {
                break;
            }
            dir = child;
            i += 1;
        }
        Some(Walk::Module {
            dir,
            root,
            consumed: i,
        })
    }
}

impl ImportResolver for RustResolver<'_> {
    /// `crate::a::b` → the file of module `a::b`. A path may end in up to two
    /// type-like segments (`crate::lang::Kind`, for `use crate::lang::Kind::*`),
    /// which resolve to the module defining them. A capitalized first segment
    /// with no module of that name is an item of this file (`use Kind::*`).
    fn resolve(&self, from: &str, specifier: &str) -> Resolved {
        let segs: Vec<&str> = specifier.split("::").collect();
        match self.walk(from, &segs) {
            None => Resolved::Unresolved,
            Some(Walk::External(name)) => {
                if name.starts_with(|c: char| c.is_ascii_uppercase()) {
                    Resolved::File(from.to_string())
                } else {
                    Resolved::Package(name)
                }
            }
            Some(Walk::Module {
                dir,
                root,
                consumed,
            }) => {
                let rest = &segs[consumed..];
                let type_like = rest.len() <= 2
                    && rest
                        .iter()
                        .all(|s| s.starts_with(|c: char| c.is_ascii_uppercase()));
                match self.module_file(&dir, &root) {
                    Some(file) if type_like => Resolved::File(file),
                    _ => Resolved::Unresolved,
                }
            }
        }
    }

    fn module(&self, from: &str, path: &[&str]) -> Option<String> {
        match self.walk(from, path)? {
            Walk::Module {
                dir,
                root,
                consumed,
            } if consumed == path.len() => self.module_file(&dir, &root),
            _ => None,
        }
    }
}

/// The parts of a Cargo.toml that matter here.
#[derive(Default)]
struct Manifest {
    package_name: Option<String>,
    lib_name: Option<String>,
    lib_path: Option<String>,
}

/// `[package] name` and `[lib] name` / `path`, read line by line (enough for
/// these keys; a full TOML parser isn't needed).
fn parse_manifest(text: &str) -> Manifest {
    let mut m = Manifest::default();
    let mut section = "";
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            section = line.trim_matches(|c| c == '[' || c == ']').trim();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let Some(value) = value
            .strip_prefix('"')
            .and_then(|v| v.split_once('"'))
            .map(|(v, _)| v.to_string())
        else {
            continue;
        };
        match (section, key.trim()) {
            ("package", "name") => m.package_name = Some(value),
            ("lib", "name") => m.lib_name = Some(value),
            ("lib", "path") => m.lib_path = Some(value),
            _ => {}
        }
    }
    m
}

/// Directory part of a project-relative path (`""` at the root).
fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// Resolve `.` and `..` in a project-relative path; `None` if it climbs out.
fn normalize(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}
