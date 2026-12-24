//! `#include` resolution. Include paths (`-I`) aren't known, so `"x.h"` is
//! looked up next to the including file, then as any tracked file whose path
//! ends with `x.h` (the nearest wins). `<x.h>` is tried the same way and is
//! otherwise a system header. The `impl:` form, added by the adapter for each
//! include, finds the source file with the header's name (`x.c`, `x.cpp`),
//! in the header's directory or anywhere.

use crate::lang::{ImportResolver, ProjectFiles, Resolved};

/// Prefix of the companion import for an include's matching source file.
pub const IMPL: &str = "impl:";

const SOURCE_EXTENSIONS: &[&str] = &["c", "cc", "cpp", "cxx", "c++", "m", "mm"];

pub struct CResolver<'a> {
    files: &'a dyn ProjectFiles,
}

impl<'a> CResolver<'a> {
    pub fn new(files: &'a dyn ProjectFiles) -> Self {
        CResolver { files }
    }

    fn header(&self, from: &str, spec: &str, quoted: bool) -> Option<String> {
        let dir = parent(from);
        if quoted && let Some(p) = normalize(dir, spec) && self.files.exists(&p) {
            return Some(p);
        }
        if self.files.exists(spec) {
            return Some(spec.to_string());
        }
        let name = spec.rsplit('/').next()?;
        let tail = format!("/{spec}");
        let mut hits: Vec<String> = self.files.named(name).into_iter().filter(|p| p.ends_with(&tail) || p == spec).collect();
        // The nearest: most leading directories shared with the includer.
        hits.sort_by_key(|p| std::cmp::Reverse(shared_prefix(p, from)));
        let hit = hits.into_iter().next()?;
        self.files.exists(&hit);
        Some(hit)
    }

    fn source_of(&self, header: &str) -> Option<String> {
        let stem_path = header.rsplit_once('.').map_or(header, |(s, _)| s);
        for ext in SOURCE_EXTENSIONS {
            let p = format!("{stem_path}.{ext}");
            if self.files.exists(&p) {
                return Some(p);
            }
        }
        let stem = stem_path.rsplit('/').next()?;
        for ext in SOURCE_EXTENSIONS {
            let mut hits = self.files.named(&format!("{stem}.{ext}"));
            hits.sort_by_key(|p| std::cmp::Reverse(shared_prefix(p, header)));
            if let Some(hit) = hits.into_iter().next() {
                self.files.exists(&hit);
                return Some(hit);
            }
        }
        None
    }
}

impl ImportResolver for CResolver<'_> {
    fn resolve(&self, from: &str, specifier: &str) -> Resolved {
        let (companion, spec) = match specifier.strip_prefix(IMPL) {
            Some(rest) => (true, rest),
            None => (false, specifier),
        };
        let (quoted, name) = match spec.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
            Some(n) => (false, n),
            None => (true, spec),
        };
        let header = self.header(from, name, quoted);
        if companion {
            // Nothing to add (and nothing unresolved) without a source file.
            let source = header.and_then(|h| self.source_of(&h)).filter(|s| s != from);
            return Resolved::Files(source.into_iter().collect());
        }
        match header {
            Some(h) => Resolved::File(h),
            None if quoted => Resolved::Unresolved,
            None => Resolved::Package(name.split('/').next().unwrap_or(name).to_string()),
        }
    }
}

fn parent(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

fn shared_prefix(a: &str, b: &str) -> usize {
    a.split('/').zip(b.split('/')).take_while(|(x, y)| x == y).count()
}

fn normalize(dir: &str, spec: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for part in spec.split('/') {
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
