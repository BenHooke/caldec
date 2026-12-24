//! The project graph: resolved relationships between files and symbols.
//!
//! Built from the per-file facts in `.caldec/index/files/` (never from
//! source) and stored at `.caldec/index/graph`. Language-specific import
//! resolution goes through each adapter's [`ImportResolver`]; everything else here
//! is language-independent.
//!
//! Node ids:
//! - file: its project-relative path, `src/users/user.ts`
//! - symbol: `<file>#<name>`, `src/users/user.ts#UserRepo.find`
//! - external package: `pkg:<name>`, `pkg:@nestjs/common`
//!
//! Symbols defined by a file are not stored as edges: they are in the file's
//! `.sym` record.
//!
//! Updates are incremental: every edge belongs to the file it comes from, and
//! `.caldec/index/deps` records which paths each file's resolution looked at.
//! After a change, only files that looked at a changed path are re-resolved.

mod build;
pub use build::base_class;
mod deps;

pub use build::FileDeps;
pub use deps::{Deps, parse as parse_deps, serialize as serialize_deps};

use crate::lang::{adapter_for, is_config_file};
use crate::project::Project;
use crate::state::{Change, FileState};
use anyhow::{Context, Result, bail};
use std::collections::HashSet;

const GRAPH_FILE: &str = "index/graph";
const HEADER: &str = "caldec-graph 1";
/// Version of the resolver that produced the graph. When it changes, the graph
/// is rebuilt from the stored facts (no re-parsing). Edge format: `HEADER`.
const RESOLVER_VERSION: &str = "10";
const RESOLVER_VERSION_FILE: &str = "index/graph-version";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EdgeKind {
    /// file → file or package. Detail: imported names.
    Import,
    /// file → symbol: an imported (or re-exported) name resolved to its
    /// definition, following re-exports. Detail: line of the import.
    Ref,
    /// symbol or file → symbol. Detail: line of the first call.
    Call,
}

impl EdgeKind {
    pub fn code(self) -> &'static str {
        match self {
            EdgeKind::Import => "import",
            EdgeKind::Ref => "ref",
            EdgeKind::Call => "call",
        }
    }

    fn from_code(code: &str) -> Option<EdgeKind> {
        [EdgeKind::Import, EdgeKind::Ref, EdgeKind::Call]
            .into_iter()
            .find(|k| k.code() == code)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    /// Follows directly from the source and the project's files.
    Confirmed,
    /// Resolved by name; scoping (e.g. a shadowing local) could make it wrong.
    Inferred,
}

impl Confidence {
    pub fn code(self) -> &'static str {
        match self {
            Confidence::Confirmed => "c",
            Confidence::Inferred => "i",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edge {
    pub kind: EdgeKind,
    pub from: String,
    pub to: String,
    pub confidence: Confidence,
    pub detail: String,
}

impl Edge {
    /// True if either end is `file` or one of its symbols.
    pub fn touches(&self, file: &str) -> bool {
        let is = |node: &str| {
            node == file || node.strip_prefix(file).is_some_and(|r| r.starts_with('#'))
        };
        is(&self.from) || is(&self.to)
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Stats {
    pub imports: usize,
    pub refs: usize,
    pub calls: usize,
    /// Import statements whose specifier couldn't be resolved (missing file,
    /// path alias, outside the project). External packages don't count.
    pub unresolved: usize,
    /// Problems found while resolving (e.g. a tsconfig.json that isn't valid JSON).
    pub warnings: Vec<String>,
    /// Files re-resolved this run.
    pub resolved: usize,
    /// Files with an adapter in the project.
    pub files: usize,
    /// True if every file was re-resolved.
    pub full: bool,
}

impl Stats {
    fn count(
        edges: &[Edge],
        unresolved: usize,
        warnings: Vec<String>,
        resolved: usize,
        files: usize,
        full: bool,
    ) -> Stats {
        let of = |k| edges.iter().filter(|e| e.kind == k).count();
        Stats {
            imports: of(EdgeKind::Import),
            refs: of(EdgeKind::Ref),
            calls: of(EdgeKind::Call),
            unresolved,
            warnings,
            resolved,
            files,
            full,
        }
    }
}

pub fn symbol_id(file: &str, name: &str) -> String {
    format!("{file}#{name}")
}

/// The whole graph computed from scratch from the stored facts. Writes
/// nothing; [`update`] is what `caldec index` uses.
pub fn build(project: &Project, files: &FileState) -> Result<(Vec<Edge>, Stats)> {
    let targets = code_files(files);
    let computed = build::compute(project, files, &targets)?;
    let mut edges = computed.edges;
    edges.sort();
    let unresolved = computed.files.values().map(|d| d.unresolved).sum();
    let stats = Stats::count(
        &edges,
        unresolved,
        computed.warnings,
        targets.len(),
        targets.len(),
        true,
    );
    Ok((edges, stats))
}

/// Bring the stored graph up to date after `changes`, re-resolving only the
/// files they can affect. `quiet` files changed without changing their
/// interface, so they don't affect their dependents. Falls back to a full rebuild when there is no
/// usable previous graph, when `full` is set, or when resolver configuration
/// (e.g. a tsconfig.json) changed.
pub fn update(
    project: &Project,
    files: &FileState,
    changes: &[Change],
    quiet: &HashSet<&str>,
    full: bool,
) -> Result<Stats> {
    let changed: HashSet<&str> = changes
        .iter()
        .flat_map(|c| match c {
            Change::Added(p) | Change::Modified(p) | Change::Deleted(p) => vec![p.as_str()],
            Change::Renamed { from, to } => vec![from.as_str(), to.as_str()],
        })
        .collect();
    let full = full || !resolver_is_current(project)?;
    // A full rebuild doesn't read the previous graph (it may be in an old format).
    let previous = if full {
        None
    } else {
        match (load(project)?, deps::load(project)?) {
            (Some(edges), Some(deps)) => Some((edges, deps)),
            _ => None,
        }
    };
    let config_changed = |deps: &Deps| {
        changed
            .iter()
            .any(|p| deps.configs.contains(*p) || is_config_file(p))
    };
    let previous = previous.filter(|(_, deps)| !config_changed(deps));
    let full = previous.is_none();
    let (mut edges, mut deps) = previous.unwrap_or_default();

    let all = code_files(files);
    // Re-resolve changed files, files never resolved, and files whose
    // resolution looked at a changed path.
    // A quiet file (modified, same interface) is re-resolved itself, but what
    // its dependents read from it is unchanged.
    // A file added to or removed from a directory changes its listing.
    let listings: Vec<String> = changes
        .iter()
        .flat_map(|c| match c {
            Change::Added(p) | Change::Deleted(p) => vec![p.as_str()],
            Change::Renamed { from, to } => vec![from.as_str(), to.as_str()],
            Change::Modified(_) => vec![],
        })
        .map(|p| build::dir_key(p.rfind('/').map_or("", |i| &p[..i])))
        .collect();
    let changed_keys: HashSet<&str> = changed
        .iter()
        .filter(|p| !quiet.contains(*p))
        .map(|p| build::dep_key(p))
        .chain(listings.iter().map(String::as_str))
        .collect();
    let dependents = deps.dependents(&changed_keys);
    let targets: Vec<&str> = all
        .iter()
        .copied()
        .filter(|f| {
            full || changed.contains(f) || dependents.contains(f) || !deps.files.contains_key(*f)
        })
        .collect();
    let target_set: HashSet<&str> = targets.iter().copied().collect();

    // Keep edges owned by files that still exist and aren't being re-resolved.
    edges.retain(|e| owner(&e.from, files).is_some_and(|o| !target_set.contains(o)));
    deps.files.retain(|f, _| {
        files.contains_key(f) && adapter_for(f).is_some() && !target_set.contains(f.as_str())
    });

    let computed = build::compute(project, files, &targets)?;
    edges.extend(computed.edges);
    edges.sort();
    for (file, file_deps) in computed.files {
        deps.insert(file, file_deps);
    }
    deps.configs.extend(computed.configs);
    for w in computed.warnings {
        if !deps.warnings.contains(&w) {
            deps.warnings.push(w);
        }
    }
    deps.warnings.sort();

    save(project, &edges)?;
    deps::save(project, &deps)?;
    // Written last: an interrupted rebuild is simply done again.
    project.write_internal(RESOLVER_VERSION_FILE, RESOLVER_VERSION.as_bytes())?;
    let unresolved = deps.files.values().map(|d| d.unresolved).sum();
    Ok(Stats::count(
        &edges,
        unresolved,
        deps.warnings.clone(),
        targets.len(),
        all.len(),
        full,
    ))
}

/// Tracked files that a language adapter handles, sorted.
fn code_files(files: &FileState) -> Vec<&str> {
    files
        .keys()
        .map(String::as_str)
        .filter(|f| adapter_for(f).is_some())
        .collect()
}

/// The tracked file an edge's `from` node belongs to: the node itself for a
/// file, the part before `#` for a symbol. Paths may contain `#`, so the
/// prefix is checked against the tracked files.
pub fn owner<'f>(from: &str, files: &'f FileState) -> Option<&'f str> {
    if let Some((path, _)) = files.get_key_value(from) {
        return Some(path);
    }
    from.match_indices('#')
        .find_map(|(i, _)| files.get_key_value(&from[..i]))
        .map(|(path, _)| path.as_str())
}

/// Import specifiers in `path` that don't resolve (missing files, unknown
/// aliases). Resolves just that file; writes nothing.
pub fn unresolved_imports(project: &Project, files: &FileState, path: &str) -> Result<Vec<String>> {
    build::unresolved_imports(project, files, path)
}

/// True if both the graph and its dependency record exist.
pub fn is_built(project: &Project) -> Result<bool> {
    Ok(project.exists_internal(GRAPH_FILE)?
        && project.exists_internal(deps::DEPS_FILE)?
        && resolver_is_current(project)?)
}

fn resolver_is_current(project: &Project) -> Result<bool> {
    Ok(project.read_internal(RESOLVER_VERSION_FILE)?.as_deref()
        == Some(RESOLVER_VERSION.as_bytes()))
}

pub fn save(project: &Project, edges: &[Edge]) -> Result<()> {
    project.write_internal(GRAPH_FILE, serialize(edges).as_bytes())
}

/// The stored graph, or `None` if it hasn't been built.
pub fn load(project: &Project) -> Result<Option<Vec<Edge>>> {
    let Some(bytes) = project.read_internal(GRAPH_FILE)? else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes).context("graph file is not UTF-8")?;
    parse(&text).context("bad graph file").map(Some)
}

/// Format: a header line, then `kind\tconfidence\tfrom\tto\tdetail` per edge.
pub fn serialize(edges: &[Edge]) -> String {
    let mut out = format!("{HEADER}\n");
    for e in edges {
        out.push_str(&edge_line(e));
        out.push('\n');
    }
    out
}

pub fn edge_line(e: &Edge) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}",
        e.kind.code(),
        e.confidence.code(),
        e.from,
        e.to,
        e.detail
    )
}

pub fn parse(text: &str) -> Result<Vec<Edge>> {
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        bail!("unknown format (expected header {HEADER:?})");
    }
    // Edges are written sorted, so duplicates are adjacent: comparing with the
    // previous line drops them without hashing every edge.
    let mut prev: Option<(&str, &str, &str)> = None;
    let mut edges = Vec::new();
    for (i, line) in lines.enumerate() {
        let f: Vec<&str> = line.splitn(5, '\t').collect();
        let [kind, conf, from, to, detail] = f[..] else {
            bail!("line {} is malformed", i + 2)
        };
        if prev == Some((kind, from, to)) {
            continue;
        }
        prev = Some((kind, from, to));
        let edge = Edge {
            kind: EdgeKind::from_code(kind)
                .with_context(|| format!("line {}: unknown edge kind", i + 2))?,
            confidence: match conf {
                "c" => Confidence::Confirmed,
                "i" => Confidence::Inferred,
                _ => bail!("line {}: unknown confidence", i + 2),
            },
            from: from.to_string(),
            to: to.to_string(),
            detail: detail.to_string(),
        };
        edges.push(edge);
    }
    Ok(edges)
}
