//! C# namespaces to files. A namespace isn't tied to a path, but projects
//! almost always lay them out as directories: `Acme.Data` lives in
//! `Acme/Data/`, in a project folder `Acme.Data/`, or (the root namespace
//! left out) in `Data/`. The `.cs` files directly in every matching
//! directory make up the namespace. A file's own namespace (`own:`) also
//! includes the files beside it.

use crate::lang::{ImportResolver, ProjectFiles, Resolved};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

/// Prefix of the import of a file's own namespace.
pub const OWN: &str = "own:";

pub struct CSharpResolver<'a> {
    files: &'a dyn ProjectFiles,
    /// Namespace → its directories (the directory scan is the costly part).
    dirs: RefCell<HashMap<String, Vec<String>>>,
}

impl<'a> CSharpResolver<'a> {
    pub fn new(files: &'a dyn ProjectFiles) -> Self {
        CSharpResolver { files, dirs: RefCell::default() }
    }

    fn namespace_dirs(&self, ns: &str) -> Vec<String> {
        if let Some(d) = self.dirs.borrow().get(ns) {
            return d.clone();
        }
        let segs: Vec<&str> = ns.split('.').collect();
        let mut found = BTreeSet::new();
        // `A/B/C`, `A.B/C`, …, `A.B.C`: a directory ending with one of them.
        // Failing that, the same with leading segments left out (the root
        // namespace `eShop` of `eShop.Ordering.API.Commands` in
        // `src/Ordering.API/Commands/`), but not for the framework's
        // namespaces, which no project folder stands for.
        let framework = matches!(segs[0], "System" | "Microsoft");
        for j in 0..segs.len() {
            if j > 0 && framework {
                break;
            }
            for k in j + 1..=segs.len() {
                let head = segs[j..k].join(".");
                let rest = segs[k..].join("/");
                let suffix = if rest.is_empty() { head.clone() } else { format!("{head}/{rest}") };
                let last = suffix.rsplit('/').next().unwrap_or(&suffix);
                for d in self.files.dirs_named(last) {
                    if d == suffix || d.ends_with(&format!("/{suffix}")) {
                        found.insert(d);
                    }
                }
            }
            if !found.is_empty() {
                break;
            }
        }
        let dirs: Vec<String> = found.into_iter().collect();
        self.dirs.borrow_mut().insert(ns.to_string(), dirs.clone());
        dirs
    }

    fn cs_files(&self, dirs: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut out = BTreeSet::new();
        for d in dirs {
            out.extend(self.files.files_in(&d).into_iter().filter(|f| f.ends_with(".cs")));
        }
        out.into_iter().collect()
    }
}

impl ImportResolver for CSharpResolver<'_> {
    fn resolve(&self, from: &str, specifier: &str) -> Resolved {
        if let Some(ns) = specifier.strip_prefix(OWN) {
            let here = from.rfind('/').map_or("", |i| &from[..i]).to_string();
            let mut dirs = vec![here.clone()];
            // The project root (beside its .csproj), where `global using`s live.
            let mut d = here.as_str();
            loop {
                if self.files.files_in(d).iter().any(|f| f.ends_with(".csproj")) {
                    if d != here {
                        dirs.push(d.to_string());
                    }
                    break;
                }
                match d.rfind('/') {
                    Some(i) => d = &d[..i],
                    None if !d.is_empty() => d = "",
                    None => break,
                }
            }
            if !ns.is_empty() {
                dirs.extend(self.namespace_dirs(ns));
            }
            return Resolved::Files(self.cs_files(dirs));
        }
        let files = self.cs_files(self.namespace_dirs(specifier));
        if files.is_empty() {
            Resolved::Package(specifier.split('.').next().unwrap_or(specifier).to_string())
        } else {
            Resolved::Files(files)
        }
    }
}
