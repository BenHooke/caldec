//! Java imports: `a.b.C` is the file `a/b/C.java` under a source root, and
//! `a.b.*` the files of directory `a/b/`. The source root isn't configured:
//! it's the part of the importing file's directory that its package doesn't
//! account for, so each directory above the file is tried as the root (the
//! file's own first, as in `src/main/java/com/x/A.java`). In a multi-module
//! build the class may sit under another module's root: then any tracked
//! file ending in `a/b/C.java` is taken.

use crate::lang::{ImportResolver, ProjectFiles, Resolved};

pub struct JavaResolver<'a> {
    files: &'a dyn ProjectFiles,
}

impl<'a> JavaResolver<'a> {
    pub fn new(files: &'a dyn ProjectFiles) -> Self {
        JavaResolver { files }
    }

    /// Candidate source roots for files in `dir`: `dir` and each directory
    /// above it, the project root last.
    fn roots(dir: &str) -> Vec<&str> {
        let mut out = vec![dir];
        let mut d = dir;
        while let Some(i) = d.rfind('/') {
            d = &d[..i];
            out.push(d);
        }
        if !dir.is_empty() {
            out.push("");
        }
        out
    }

    fn class_file(&self, from_dir: &str, segs: &[&str]) -> Option<String> {
        // `a.b.Outer.Inner`: the file of `Outer` when there's no `Inner.java`.
        for k in (1..=segs.len()).rev() {
            if k < segs.len() && !segs[k - 1].starts_with(|c: char| c.is_ascii_uppercase()) {
                break;
            }
            let rel = format!("{}.java", segs[..k].join("/"));
            for root in Self::roots(from_dir) {
                let path = join(root, &rel);
                if self.files.exists(&path) {
                    return Some(path);
                }
            }
            let file = format!("{}.java", segs[k - 1]);
            let tail = format!("/{rel}");
            if let Some(hit) = self.files.named(&file).into_iter().find(|p| p.ends_with(&tail) || *p == rel) {
                self.files.exists(&hit); // record it
                return Some(hit);
            }
        }
        None
    }

    fn package_files(&self, from_dir: &str, segs: &[&str]) -> Option<Vec<String>> {
        let rel = segs.join("/");
        for root in Self::roots(from_dir) {
            let dir = join(root, &rel);
            if self.files.is_dir(&dir) {
                let java: Vec<String> = self.files.files_in(&dir).into_iter().filter(|f| f.ends_with(".java")).collect();
                if !java.is_empty() {
                    return Some(java);
                }
            }
        }
        None
    }
}

impl ImportResolver for JavaResolver<'_> {
    fn resolve(&self, from: &str, specifier: &str) -> Resolved {
        let dir = from.rfind('/').map_or("", |i| &from[..i]);
        if specifier == "*" {
            // The default package: the file's own directory.
            return Resolved::Files(self.files.files_in(dir).into_iter().filter(|f| f.ends_with(".java")).collect());
        }
        if let Some(pkg) = specifier.strip_suffix(".*") {
            let segs: Vec<&str> = pkg.split('.').collect();
            // A package, or the nested classes of a class (`import a.b.C.*`).
            if let Some(files) = self.package_files(dir, &segs) {
                return Resolved::Files(files);
            }
            if let Some(file) = self.class_file(dir, &segs) {
                return Resolved::File(file);
            }
            return Resolved::Package(pkg.to_string());
        }
        let segs: Vec<&str> = specifier.split('.').collect();
        match self.class_file(dir, &segs) {
            Some(file) => Resolved::File(file),
            None => Resolved::Package(specifier.rsplit_once('.').map_or(specifier, |(p, _)| p).to_string()),
        }
    }
}

fn join(dir: &str, rel: &str) -> String {
    if dir.is_empty() { rel.to_string() } else { format!("{dir}/{rel}") }
}
