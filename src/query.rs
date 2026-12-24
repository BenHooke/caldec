//! `caldec query`: compact, agent-oriented views of the index.
//!
//! Four levels, each small enough to read in one go and pointing at the next:
//! overview → directory → file → symbol. All output is plain text, one record
//! per line, deterministic. Format reference: `docs/output_formats.md` §2.
//!
//! Conventions in every view:
//! - Line ranges come first (`13-21`, or `12` for one line) so the agent can
//!   read exactly that region of the source.
//! - A symbol is shown by its signature, which already names its kind.
//! - Members are indented under their class or interface.
//! - `→ a, b` lists what a symbol calls; `←N` means used in N other files.
//! - Targets in the same file are bare names; others are `path#name`.
//! - Long lists end with `+N more`.

use crate::graph::{self, Edge, EdgeKind};
use crate::lang::{Kind, Parsed, Symbol, adapter_for};
use crate::project::Project;
use crate::state::{self, FileState};
use crate::symbols;
use anyhow::{Result, bail};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;

/// Class hierarchies are followed at most this many levels up.
const MAX_DEPTH: usize = 8;

/// Lists longer than this are cut off with `+N more`.
const LIST_MAX: usize = 25;
/// File lists up to this long are shown in full; longer ones are summarized
/// by directory (unless `--all`).
const EXACT_MAX: usize = 10;
/// Directory groups in a summarized list.
const GROUPS_MAX: usize = 8;

#[derive(Debug, Default, Clone, Copy)]
pub struct Opts {
    /// Show every entry of long lists instead of a per-directory summary.
    pub all: bool,
    /// For a symbol: the edit map (every definition, import and call line,
    /// with its text) instead of the summary.
    pub sites: bool,
    /// For a symbol: also its source lines, numbered (`--code`).
    pub code: bool,
}
/// Entries in the overview's "most used" and "packages" lists.
const TOP_MAX: usize = 10;
/// Exported names shown per file in a directory view.
const NAMES_MAX: usize = 8;

/// Everything a query reads: tracked files, every code file's facts, and the graph.
pub struct Index {
    files: FileState,
    pub(crate) facts: BTreeMap<String, Parsed>,
    edges: Vec<Edge>,
    /// node id → indexes into `edges`
    incoming: HashMap<String, Vec<usize>>,
    outgoing: HashMap<String, Vec<usize>>,
    /// symbol name (`Class.member`) → how many files define it
    name_count: HashMap<String, usize>,
    /// class id → ids of the classes that directly extend it; built on first use.
    subclasses: OnceCell<HashMap<String, Vec<String>>>,
    /// The project-relative directory to look in first for a word that names
    /// no symbol; empty for the whole project.
    pub scope: String,
}

impl Index {
    /// True if `query` is a symbol's name, so it isn't looked up as a word.
    pub fn names(&self, query: &str) -> bool {
        let found = find_symbols(self, query);
        !found.is_empty() && !only_fields(&found)
    }

    pub fn load(project: &Project) -> Result<Index> {
        let files = state::load(project)?;
        // The graph and its lookup maps load on their own thread while the
        // facts load on the others: on a large project each takes a few
        // hundred milliseconds of every query.
        let (graph, facts) = std::thread::scope(|scope| {
            let graph = scope.spawn(|| -> Result<_> {
                let Some(edges) = graph::load(project)? else {
                    bail!("no index yet (run `caldec index`)");
                };
                let incoming = positions(edges.iter().map(|e| &e.to));
                let outgoing = positions(edges.iter().map(|e| &e.from));
                Ok((edges, incoming, outgoing))
            });
            let facts = load_facts(project, &files);
            (graph.join().expect("graph loader panicked"), facts)
        });
        let (edges, incoming, outgoing) = graph?;
        let facts = facts?;
        let mut name_count: HashMap<String, usize> = HashMap::new();
        for parsed in facts.values() {
            let names: BTreeSet<&str> = parsed.symbols.iter().map(|s| s.name.as_str()).collect();
            for name in names {
                match name_count.get_mut(name) {
                    Some(n) => *n += 1,
                    None => {
                        name_count.insert(name.to_string(), 1);
                    }
                }
            }
        }
        Ok(Index {
            files,
            facts,
            edges,
            incoming,
            outgoing,
            name_count,
            subclasses: OnceCell::new(),
            scope: String::new(),
        })
    }

    /// Every tracked file, code or not.
    pub(crate) fn tracked(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    /// Leak the index instead of freeing it: a query exits right after, and
    /// freeing a large project's index takes longer than the OS reclaiming it.
    pub fn leak(self) {
        std::mem::forget(self);
    }

    pub(crate) fn edges_into(&self, node: &str) -> impl Iterator<Item = &Edge> {
        self.incoming
            .get(node)
            .into_iter()
            .flatten()
            .map(|&i| &self.edges[i])
    }

    pub(crate) fn edges_from(&self, node: &str) -> impl Iterator<Item = &Edge> {
        self.outgoing
            .get(node)
            .into_iter()
            .flatten()
            .map(|&i| &self.edges[i])
    }

    pub(crate) fn owner<'a>(&'a self, node: &str) -> Option<&'a str> {
        graph::owner(node, &self.files)
    }

    /// Other files that reference or call `id` (a symbol).
    /// The class that `class` (in `file`) extends, as a symbol id: one in
    /// the same file, or an imported one (`ref` edges point at definitions,
    /// through re-exports). `None` without a plain named base.
    fn base_of(&self, file: &str, class: &str) -> Option<String> {
        let parsed = self.facts.get(file)?;
        let sig = &parsed
            .symbols
            .iter()
            .find(|s| s.name == class && s.kind == Kind::Class)?
            .signature;
        let base = graph::base_class(sig)?;
        if parsed.symbols.iter().any(|s| s.name == base) {
            return Some(graph::symbol_id(file, base));
        }
        self.edges_from(file)
            .filter(|e| e.kind == EdgeKind::Ref)
            .find(|e| e.to.rsplit_once('#').is_some_and(|(_, n)| n == base))
            .map(|e| e.to.clone())
    }

    /// `class` and the classes above it, nearest first, as symbol ids.
    fn ancestry(&self, file: &str, class: &str) -> Vec<String> {
        let mut chain = vec![graph::symbol_id(file, class)];
        while chain.len() <= MAX_DEPTH {
            let last = chain.last().expect("non-empty");
            let Some((f, c)) = last.split_once('#') else {
                break;
            };
            match self.base_of(f, c) {
                Some(base) if !chain.contains(&base) => chain.push(base),
                _ => break,
            }
        }
        chain
    }

    /// `member` as seen from `class`: its own, or the nearest base class's.
    fn member_of(&self, file: &str, class: &str, member: &str) -> Option<(&str, &Symbol)> {
        self.ancestry(file, class).iter().find_map(|id| {
            let (f, c) = id.split_once('#')?;
            let (f, parsed) = self.facts.get_key_value(f)?;
            let name = format!("{c}.{member}");
            let s = parsed.symbols.iter().find(|s| s.name == name)?;
            Some((f.as_str(), s))
        })
    }

    /// Classes below `class_id`, at any depth, as ids.
    fn descendants(&self, class_id: &str) -> Vec<&str> {
        let map = self.subclasses.get_or_init(|| {
            let mut map: HashMap<String, Vec<String>> = HashMap::new();
            for (file, parsed) in &self.facts {
                for s in parsed.symbols.iter().filter(|s| s.kind == Kind::Class) {
                    if let Some(base) = self.base_of(file, &s.name) {
                        map.entry(base)
                            .or_default()
                            .push(graph::symbol_id(file, &s.name));
                    }
                }
            }
            map
        });
        let mut out: Vec<&str> = Vec::new();
        let mut todo = vec![class_id];
        while let Some(id) = todo.pop() {
            for sub in map.get(id).into_iter().flatten() {
                if !out.contains(&sub.as_str()) && out.len() < 10_000 {
                    out.push(sub);
                    todo.push(sub);
                }
            }
        }
        out
    }

    /// Definitions of `method_id`'s member in classes below its class.
    pub(crate) fn overrides(&self, method_id: &str) -> Vec<(&str, &Symbol)> {
        let Some((file, name)) = method_id.split_once('#') else {
            return Vec::new();
        };
        let Some((class, member)) = name.split_once('.') else {
            return Vec::new();
        };
        let class_id = graph::symbol_id(file, class);
        self.descendants(&class_id)
            .into_iter()
            .filter_map(|sub| {
                let (f, c) = sub.split_once('#')?;
                let (f, parsed) = self.facts.get_key_value(f)?;
                let name = format!("{c}.{member}");
                let s = parsed.symbols.iter().find(|s| s.name == name)?;
                Some((f.as_str(), s))
            })
            .collect()
    }

    fn used_in(&self, id: &str, own_file: &str) -> BTreeSet<&str> {
        self.edges_into(id)
            .filter(|e| e.kind != EdgeKind::Import)
            .filter_map(|e| self.owner(&e.from))
            .filter(|f| *f != own_file)
            .collect()
    }

    /// The symbol a graph id (`file#name`) names.
    pub fn symbol(&self, id: &str) -> Option<(&str, &Symbol)> {
        let file = self.owner(id)?;
        let name = id.get(file.len() + 1..)?;
        let mut named = self.facts.get(file)?.symbols.iter().filter(|s| s.name == name);
        // A field and a method can share a name (`root` and `root()`): a call
        // means the method.
        let first = named.next()?;
        let s = if first.kind == Kind::Field {
            named.find(|s| s.kind != Kind::Field).unwrap_or(first)
        } else {
            first
        };
        Some((file, s))
    }

    /// How to print symbol `id` in a view of `file`: the bare name when it's
    /// in `file` or no other file defines that name (so `caldec query <name>`
    /// finds exactly it), else the full `path#name`. File ids stay paths.
    pub(crate) fn label<'a>(&self, id: &'a str, file: &str) -> &'a str {
        if let Some(name) = id.strip_prefix(file).and_then(|r| r.strip_prefix('#')) {
            return name;
        }
        match self.owner(id).and_then(|f| id.get(f.len() + 1..)) {
            Some(name) if self.name_count.get(name) == Some(&1) => name,
            _ => id,
        }
    }
}

/// Every code file's stored facts, read in parallel (one file each, so on a
/// large project this is many small reads).
/// key → the positions it appears at. Allocates each distinct key once.
fn positions<'a>(keys: impl Iterator<Item = &'a String>) -> HashMap<String, Vec<usize>> {
    let mut map: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, key) in keys.enumerate() {
        match map.get_mut(key.as_str()) {
            Some(v) => v.push(i),
            None => {
                map.insert(key.clone(), vec![i]);
            }
        }
    }
    map
}

fn load_facts(project: &Project, files: &FileState) -> Result<BTreeMap<String, Parsed>> {
    let paths: Vec<&String> = files.keys().filter(|p| adapter_for(p).is_some()).collect();
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(16);
    let chunk = paths.len().div_ceil(threads).max(1);
    let parts: Vec<Result<Vec<(String, Parsed)>>> = std::thread::scope(|scope| {
        let handles: Vec<_> = paths
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    let mut out = Vec::with_capacity(part.len());
                    let mut reader = project.reader();
                    for path in part {
                        if let Some(parsed) = symbols::load_with(&mut reader, path)? {
                            out.push(((*path).clone(), parsed));
                        }
                    }
                    Ok(out)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("fact loader panicked"))
            .collect()
    });
    let mut facts = BTreeMap::new();
    for part in parts {
        facts.extend(part?);
    }
    Ok(facts)
}

// ---- overview ----

pub fn overview(ix: &Index) -> String {
    let code: Vec<&String> = ix.facts.keys().collect();
    let symbols: usize = ix.facts.values().map(|p| p.symbols.len()).sum();
    let count = |k| ix.edges.iter().filter(|e| e.kind == k).count();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "project: {} code files ({} tracked), {symbols} symbols",
        code.len(),
        ix.files.len()
    );
    let _ = writeln!(
        out,
        "graph: {} imports, {} refs, {} calls (calls are inferred by name)",
        count(EdgeKind::Import),
        count(EdgeKind::Ref),
        count(EdgeKind::Call)
    );

    // One line per top-level directory; its subdirectories inline, largest first.
    out.push_str("dirs (code files):\n");
    let mut top: BTreeMap<&str, (usize, BTreeMap<&str, usize>)> = BTreeMap::new();
    let mut at_root = 0;
    for path in &code {
        let parts: Vec<&str> = path.split('/').collect();
        match parts[..] {
            [_] => at_root += 1,
            [dir, _] => top.entry(dir).or_default().0 += 1,
            [dir, sub, ..] => {
                let entry = top.entry(dir).or_default();
                entry.0 += 1;
                *entry.1.entry(sub).or_default() += 1;
            }
            [] => {}
        }
    }
    if at_root > 0 {
        let _ = writeln!(out, " ./ {at_root}");
    }
    for (dir, (n, subs)) in &top {
        let mut subs: Vec<(&usize, &&str)> = subs.iter().map(|(d, c)| (c, d)).collect();
        subs.sort_by(|a, b| b.0.cmp(a.0).then(a.1.cmp(b.1)));
        let shown: Vec<String> = subs
            .iter()
            .take(NAMES_MAX)
            .map(|(c, d)| format!("{d}/ {c}"))
            .collect();
        let inner = if shown.is_empty() {
            String::new()
        } else {
            format!(" ({}{})", shown.join(", "), more(subs.len(), NAMES_MAX))
        };
        let _ = writeln!(out, " {dir}/ {n}{inner}");
    }
    // Top-level directories without indexed code (another language, assets,
    // docs): easy to overlook when the overview only lists code.
    let mut other: BTreeMap<&str, BTreeMap<String, usize>> = BTreeMap::new();
    for path in ix.files.keys() {
        let Some((dir, rest)) = path.split_once('/') else {
            continue;
        };
        if top.contains_key(dir) || dir.starts_with('.') {
            continue;
        }
        let name = rest.rsplit('/').next().unwrap_or(rest);
        let ext = name
            .rsplit_once('.')
            .filter(|(stem, _)| !stem.is_empty())
            .map_or_else(|| "(none)".to_string(), |(_, e)| format!(".{e}"));
        *other.entry(dir).or_default().entry(ext).or_default() += 1;
    }
    if !other.is_empty() {
        type Counts = Vec<(usize, String)>;
        let mut dirs: Vec<(usize, &str, Counts)> = other
            .into_iter()
            .map(|(d, exts)| {
                let n = exts.values().sum();
                let mut exts: Vec<(usize, String)> =
                    exts.into_iter().map(|(e, c)| (c, e)).collect();
                exts.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                (n, d, exts)
            })
            .collect();
        dirs.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
        let shown: Vec<String> = dirs
            .iter()
            .take(NAMES_MAX)
            .map(|(n, d, exts)| {
                let kinds: Vec<String> = exts
                    .iter()
                    .take(3)
                    .map(|(c, e)| format!("{e} {c}"))
                    .collect();
                format!("{d}/ {n} ({})", kinds.join(", "))
            })
            .collect();
        let _ = writeln!(
            out,
            "other dirs (files, not indexed): {}{}",
            shown.join(", "),
            more(dirs.len(), NAMES_MAX)
        );
    }

    let mut usage: Vec<(usize, String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (path, parsed) in &ix.facts {
        for s in &parsed.symbols {
            let id = graph::symbol_id(path, &s.name);
            // A field and a method can share a name (`root` and `root()`).
            if !seen.insert(id.clone()) {
                continue;
            }
            let n = ix.used_in(&id, path).len();
            if n > 0 {
                usage.push((n, id));
            }
        }
    }
    usage.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    if !usage.is_empty() {
        out.push_str("most used (←N: used in N other files):\n");
        for (n, id) in usage.iter().take(TOP_MAX) {
            let _ = writeln!(out, " {id} ←{n}");
        }
    }

    let mut packages: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for e in ix.edges.iter().filter(|e| e.kind == EdgeKind::Import) {
        if let Some(pkg) = e.to.strip_prefix("pkg:") {
            packages.entry(pkg).or_default().insert(&e.from);
        }
    }
    let mut packages: Vec<(usize, &str)> =
        packages.into_iter().map(|(p, f)| (f.len(), p)).collect();
    packages.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    if !packages.is_empty() {
        let shown: Vec<String> = packages
            .iter()
            .take(TOP_MAX)
            .map(|(n, p)| format!("{p} {n}"))
            .collect();
        let more = more(packages.len(), TOP_MAX);
        let _ = writeln!(
            out,
            "packages (files importing): {}{more}",
            shown.join(", ")
        );
    }
    out.push_str("next: caldec query <dir>/ | <file> | <symbol>\n");
    out
}

// ---- directory ----

pub fn directory(ix: &Index, dir: &str) -> Result<String> {
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    let under: Vec<&String> = ix.facts.keys().filter(|p| p.starts_with(&prefix)).collect();
    if under.is_empty() {
        bail!(
            "no indexed code files under {}",
            if dir.is_empty() { "./" } else { &prefix }
        );
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} {}",
        if dir.is_empty() { "./" } else { &prefix },
        plural(under.len(), "code file")
    );

    let mut subdirs: BTreeMap<&str, usize> = BTreeMap::new();
    for path in &under {
        let rest = &path[prefix.len()..];
        match rest.split_once('/') {
            Some((sub, _)) => *subdirs.entry(sub).or_default() += 1,
            None => {
                let parsed = &ix.facts[path.as_str()];
                let exported: Vec<&str> = parsed
                    .symbols
                    .iter()
                    .filter(|s| s.exported && !s.name.contains('.'))
                    .map(|s| s.name.as_str())
                    .collect();
                let others = parsed
                    .symbols
                    .iter()
                    .filter(|s| !s.name.contains('.'))
                    .count()
                    - exported.len();
                let mut line = format!(" {rest}:");
                if exported.is_empty() {
                    line.push_str(" (no exports)");
                } else {
                    let shown: Vec<&str> = exported.iter().take(NAMES_MAX).copied().collect();
                    let _ = write!(
                        line,
                        " {}{}",
                        shown.join(", "),
                        more(exported.len(), NAMES_MAX)
                    );
                }
                if others > 0 {
                    let _ = write!(line, " +{others} internal");
                }
                let _ = writeln!(out, "{line}");
            }
        }
    }
    let only_dir = subdirs
        .iter()
        .next()
        .filter(|(_, n)| subdirs.len() == 1 && **n * 10 >= under.len() * 9)
        .map(|(d, _)| d.to_string());
    for (sub, n) in subdirs {
        let _ = writeln!(out, " {sub}/ {}", plural(n, "file"));
    }
    // `frontend/` with nothing but `src/`: what's in there is the answer.
    if let Some(sub) = only_dir {
        out.push_str(&directory(ix, &format!("{prefix}{sub}"))?);
        return Ok(out);
    }
    let _ = writeln!(out, "next: caldec query {prefix}<file> | {prefix}<dir>/");
    Ok(out)
}

// ---- file ----

pub fn file(project: &Project, ix: &Index, path: &str, opts: Opts) -> Result<String> {
    let Some(parsed) = ix.facts.get(path) else {
        bail!("not indexed: {path} (unsupported language, or not a tracked file)");
    };
    let mut out = String::new();

    let users: BTreeSet<&str> = ix
        .edges_into(path)
        .chain(
            parsed
                .symbols
                .iter()
                .flat_map(|s| ix.edges_into_owned(path, &s.name)),
        )
        .filter_map(|e| ix.owner(&e.from))
        .filter(|f| *f != path)
        .collect();
    // A template, stylesheet or SQL file is used by being named:
    // `render(request, "front/channels.html")`, `include_str!("init.sql")`.
    let mut users = users;
    let mut mentioned: Vec<(&str, usize)> = Vec::new();
    if crate::lang::is_format(path) && !crate::lang::is_prose(path) {
        let name = reference_name(path);
        let files: Vec<&str> = ix
            .tracked()
            .filter(|f| *f != path && !users.contains(f) && crate::lang::may_use_names(f))
            .collect();
        for (f, lines) in crate::gather::files_where(project, &files, &|t: &str| names_file(t, name)) {
            mentioned.push((f, lines.iter().filter(|l| names_file(l, name)).count()));
        }
        mentioned.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        users.extend(mentioned.iter().map(|(f, _)| *f));
    }
    let _ = writeln!(
        out,
        "{path}: {}, used in {} other {}",
        plural(parsed.symbols.len(), "symbol"),
        users.len(),
        if users.len() == 1 { "file" } else { "files" }
    );

    let (mut files, mut packages) = (Vec::new(), Vec::new());
    for e in ix.edges_from(path).filter(|e| e.kind == EdgeKind::Import) {
        let entry = if e.detail.is_empty() {
            None
        } else {
            Some(format!("{{{}}}", e.detail))
        };
        match e.to.strip_prefix("pkg:") {
            Some(pkg) => packages.push(format!("{pkg}{}", entry.unwrap_or_default())),
            None => files.push(format!("{}{}", e.to, entry.unwrap_or_default())),
        }
    }
    match files.len() {
        0 => {}
        1 => {
            let _ = writeln!(out, "imports: {}", files[0]);
        }
        _ => out.push_str(&imports_by_dir(&files)),
    }
    if !packages.is_empty() {
        let _ = writeln!(out, "packages: {}", capped(&packages));
    }
    let unresolved = graph::unresolved_imports(project, &ix.files, path)?;
    if !unresolved.is_empty() {
        let _ = writeln!(out, "unresolved: {}", capped(&unresolved));
    }
    if !mentioned.is_empty() {
        let shown: Vec<String> = mentioned.iter().take(LIST_MAX).map(|(f, n)| format!("{f} ({n})")).collect();
        let more = mentioned.len().saturating_sub(LIST_MAX);
        let more = if more > 0 { format!(", +{more} more") } else { String::new() };
        let _ = writeln!(out, "named in: {}{more}", shown.join(", "));
        for (f, _) in &mentioned {
            users.remove(f);
        }
    }
    if !users.is_empty() {
        let users: Vec<&str> = users.into_iter().collect();
        let _ = writeln!(
            out,
            "used by:{}",
            files_list(&users, |f| f, |f| f.to_string(), opts)
        );
    }

    out.push_str(&repeated_calls(ix, path, parsed));

    let mut symbols = outline(ix, path, parsed, Detail::Full);
    if symbols.len() > OUTLINE_MAX && !opts.all {
        for (detail, short) in [
            (Detail::Fields, "fields"),
            (Detail::Signatures, "fields and signatures"),
            (Detail::NoCalls, "fields and signatures, no calls"),
            (Detail::Names, "field and parameter names only, no calls"),
        ] {
            let shorter = outline(ix, path, parsed, detail);
            if shorter.len() < symbols.len() {
                symbols = format!("shortened: {short} (--all for everything)\n{shorter}");
            }
            if symbols.len() <= OUTLINE_MAX {
                break;
            }
        }
    }
    out.push_str(&symbols);
    let module_calls = callees(ix, path, path);
    if !module_calls.is_empty() {
        let _ = writeln!(out, "module code → {}", capped(&module_calls));
    }
    Ok(out)
}

/// A file's outline is shortened, step by step, until it fits in this many
/// bytes: past that, reading part of the file costs the same.
const OUTLINE_MAX: usize = 3500;
/// Characters of a signature in a shortened outline.
const OUTLINE_SIG_MAX: usize = 90;

/// How much of a file's symbols to show. Each also shortens what the ones
/// before it do.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Detail {
    Full,
    /// A type's fields on one line, without line numbers.
    Fields,
    /// Parameters by name only.
    Signatures,
    /// What each symbol calls is left out.
    NoCalls,
    /// Fields by name only.
    Names,
}

/// A signature with just its parameters' names: `get(State(state): State<App>,
/// id: Uuid) -> User` becomes `get(State(state), id) -> User`.
fn param_names(sig: &str) -> String {
    let Some(open) = sig.find('(') else { return sig.to_string() };
    // Not `matching_paren`: a Rust lifetime isn't an open quote.
    let mut level = 0i32;
    let close = sig[open..].find(|c| {
        level += i32::from(c == '(') - i32::from(c == ')');
        level == 0
    });
    let Some(close) = close.map(|i| open + i) else { return sig.to_string() };
    let (mut names, mut depth, mut skip) = (String::new(), 0i32, false);
    let mut prev = ' ';
    for c in sig[open + 1..close].chars() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            '>' if matches!(prev, '-' | '=') => {}
            ')' | ']' | '}' | '>' => depth -= 1,
            ',' if depth == 0 => skip = false,
            ':' | '=' if depth == 0 => skip = true,
            _ => {}
        }
        if !skip {
            names.push(c);
        }
        prev = c;
    }
    let names = names.trim_end_matches([',', ' ']).replace(" ,", ",");
    format!("{}{names}{}", &sig[..=open], &sig[close..])
}

fn outline(ix: &Index, path: &str, parsed: &Parsed, detail: Detail) -> String {
    let containers: BTreeSet<&str> = parsed.symbols.iter().map(|s| s.name.as_str()).collect();
    let mut out = String::new();
    let mut fields: Vec<String> = Vec::new();
    let flush = |out: &mut String, fields: &mut Vec<String>| {
        if !fields.is_empty() {
            let _ = writeln!(out, " {}", fields.join(", "));
            fields.clear();
        }
    };
    let mut last_bytes = None;
    for s in parsed.symbols.iter().filter(|s| !shown_elsewhere(parsed, s)) {
        // A stylesheet rule with several selectors is one symbol per name:
        // listed once.
        if last_bytes.replace(s.bytes) == Some(s.bytes) {
            continue;
        }
        let depth = match s.name.split_once('.') {
            Some((container, _)) if containers.contains(container) => 1,
            _ => 0,
        };
        if detail >= Detail::Fields && depth == 1 && s.kind == Kind::Field {
            let sig = tidy(&s.signature);
            let sig = field_sig(&sig, &s.name);
            let sig = sig.strip_prefix("pub ").unwrap_or(sig).trim_end_matches([',', ';']);
            fields.push(match detail {
                Detail::Names => s.name.rsplit('.').next().unwrap_or(&s.name).to_string(),
                // Without its default, unless that's all there is.
                _ => cut(sig.split_once(" = ").filter(|(f, _)| f.contains(':')).map_or(sig, |(f, _)| f), OUTLINE_SIG_MAX),
            });
            continue;
        }
        flush(&mut out, &mut fields);
        let id = graph::symbol_id(path, &s.name);
        let used = ix.used_in(&id, path).len();
        let line = symbol_line(s, path, depth, used);
        if detail >= Detail::Signatures {
            let used = if used > 0 { format!(" ←{used}") } else { String::new() };
            let sig = line.trim_end().strip_suffix(&used).unwrap_or(&line);
            let _ = writeln!(out, "{}{used}", cut(&param_names(sig), OUTLINE_SIG_MAX + 20));
        } else {
            out.push_str(&line);
        }
        let calls = if detail < Detail::NoCalls { callees(ix, &id, path) } else { Vec::new() };
        if !calls.is_empty() {
            let _ = writeln!(out, "{} → {}", " ".repeat(depth + 1), capped(&calls));
        }
    }
    flush(&mut out, &mut fields);
    out
}

/// `imports:` with one line per directory, so a long shared prefix is printed
/// once: ` src/models/: user.ts{User}, repo.ts{Repo}`. Entries are
/// `path{names}`, in their original order within each directory.
fn imports_by_dir(entries: &[String]) -> String {
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for entry in entries.iter().take(LIST_MAX) {
        let path_end = entry.find('{').unwrap_or(entry.len());
        let split = entry[..path_end].rfind('/').map_or(0, |i| i + 1);
        let (dir, rest) = entry.split_at(split);
        match groups.iter_mut().find(|(d, _)| *d == dir) {
            Some((_, items)) => items.push(rest),
            None => groups.push((dir, vec![rest])),
        }
    }
    let mut out = String::from("imports:\n");
    for (dir, items) in groups {
        let dir = if dir.is_empty() { "./" } else { dir };
        let _ = writeln!(out, " {dir}: {}", items.join(", "));
    }
    out.push_str(&more_line(entries.len(), LIST_MAX));
    out
}

impl Index {
    /// Whether `file` is in the directory the query names, if it names one.
    fn in_scope(&self, file: &str) -> bool {
        let rest = file.strip_prefix(self.scope.trim_end_matches('/'));
        self.scope.is_empty() || rest.is_some_and(|r| r.is_empty() || r.starts_with('/'))
    }

    /// Edges into `file#name`.
    fn edges_into_owned<'a>(&'a self, file: &str, name: &str) -> impl Iterator<Item = &'a Edge> {
        let id = graph::symbol_id(file, name);
        self.incoming
            .get(&id)
            .into_iter()
            .flatten()
            .map(|&i| &self.edges[i])
    }
}

/// What `node` calls, relative to `file`: bare names for targets in `file` or
/// unique in the project, the rest grouped by file as `path#name` or `path#{a,b}`.
fn callees(ix: &Index, node: &str, file: &str) -> Vec<String> {
    let mut local = Vec::new();
    let mut by_file: Vec<(&str, Vec<&str>)> = Vec::new();
    for e in ix.edges_from(node).filter(|e| e.kind == EdgeKind::Call) {
        let target = ix.label(&e.to, file);
        if target != e.to {
            local.push(target.to_string());
            continue;
        }
        let Some((f, name)) = ix.owner(&e.to).map(|f| (f, &e.to[f.len() + 1..])) else {
            continue;
        };
        match by_file.iter_mut().find(|(g, _)| *g == f) {
            Some((_, names)) => names.push(name),
            None => by_file.push((f, vec![name])),
        }
    }
    local.extend(by_file.into_iter().map(|(f, names)| match names[..] {
        [one] => format!("{f}#{one}"),
        _ => format!("{f}#{{{}}}", names.join(",")),
    }));
    local
}

/// What `node` calls, each with the line of its first call, in source
/// order: `Project.discover:137, src/index.rs#run:140`. A symbol view
/// shows these so a flow can be followed step by step.
/// What `node` calls, in source order. With a `receiver` class (an inherited
/// method shown for a subclass), calls to methods of the receiver's own
/// ancestry go to the receiver's version: `this.run()` in a base class runs
/// the subclass's `run`. Without one, a call to a method that subclasses
/// override says how many do.
/// Callees called on this many lines of one file are named in its view.
const REPEATED_CALLS_MIN: usize = 5;
/// At most this many are named (most called first).
const REPEATED_CALLS_SHOWN: usize = 3;

/// `repeated calls: log_event ×10, ...`: symbols this file calls on many
/// lines. Changing how they're called means editing every one of those
/// lines, and `--sites` lists them with their text, so the view says so.
fn repeated_calls(ix: &Index, path: &str, parsed: &crate::lang::Parsed) -> String {
    let ids = std::iter::once(path.to_string())
        .chain(parsed.symbols.iter().map(|s| graph::symbol_id(path, &s.name)));
    let mut lines: BTreeMap<&str, BTreeSet<usize>> = BTreeMap::new();
    for id in ids {
        for e in ix.edges_from(&id).filter(|e| e.kind == EdgeKind::Call) {
            let set = lines.entry(e.to.as_str()).or_default();
            set.extend(e.detail.split(',').filter_map(|l| l.parse::<usize>().ok()));
        }
    }
    let mut many: Vec<(usize, &str)> = lines
        .into_iter()
        .filter(|(_, l)| l.len() >= REPEATED_CALLS_MIN)
        .map(|(to, l)| (l.len(), to))
        .collect();
    if many.is_empty() {
        return String::new();
    }
    many.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    let list: Vec<String> = many
        .iter()
        .take(REPEATED_CALLS_SHOWN)
        .map(|(n, to)| format!("{} ×{n}", ix.label(to, path)))
        .collect();
    format!(
        "repeated calls: {} (`caldec query --sites <name>` lists each line with its text)\n",
        list.join(", ")
    )
}

fn callees_in_order(
    ix: &Index,
    node: &str,
    file: &str,
    receiver: Option<(&str, &str)>,
) -> Vec<String> {
    let ancestry = receiver.map(|(f, c)| ix.ancestry(f, c)).unwrap_or_default();
    let mut calls: Vec<(usize, String)> = ix
        .edges_from(node)
        .filter(|e| e.kind == EdgeKind::Call)
        .map(|e| {
            let line = first_line(&e.detail).parse().unwrap_or(0);
            let dispatched = receiver.and_then(|(rf, rc)| {
                let (f, name) = e.to.split_once('#')?;
                let (class, member) = name.split_once('.')?;
                ancestry
                    .contains(&graph::symbol_id(f, class))
                    .then_some(())?;
                let (df, ds) = ix.member_of(rf, rc, member)?;
                Some(graph::symbol_id(df, &ds.name))
            });
            let (label, note) = match dispatched {
                Some(id) => (ix.label(&id, file).to_string(), String::new()),
                None => {
                    let n = if receiver.is_none() && e.to.contains('.') {
                        ix.overrides(&e.to).len()
                    } else {
                        0
                    };
                    let note = if n > 0 {
                        format!(" ({})", plural(n, "override"))
                    } else {
                        String::new()
                    };
                    (ix.label(&e.to, file).to_string(), note)
                }
            };
            (line, format!("{label}:{line}{note}"))
        })
        .collect();
    calls.sort();
    calls.into_iter().map(|(_, c)| c).collect()
}

/// A field declared by a constructor parameter (`constructor(private svc: Svc)`)
/// is already visible in the constructor's signature, so views skip it.
fn shown_elsewhere(parsed: &Parsed, s: &Symbol) -> bool {
    s.kind == Kind::Field
        && parsed
            .symbols
            .iter()
            .any(|o| o.kind == Kind::Method && o.bytes.0 <= s.bytes.0 && s.bytes.1 <= o.bytes.1)
}

/// `export ` for a TypeScript export; nothing where the signature already
/// carries visibility (Rust's `pub`).
fn export_word(s: &Symbol, file: &str) -> &'static str {
    if !s.exported {
        return "";
    }
    adapter_for(file).map_or("export ", |a| a.export_keyword())
}

fn symbol_line(s: &Symbol, file: &str, depth: usize, used_in: usize) -> String {
    let lines = if s.lines.0 == s.lines.1 {
        s.lines.0.to_string()
    } else {
        format!("{}-{}", s.lines.0, s.lines.1)
    };
    let export = export_word(s, file);
    let used = if used_in > 0 {
        format!(" ←{used_in}")
    } else {
        String::new()
    };
    let sig = tidy(&s.signature);
    // A field's decorators are mostly validation metadata: noise in a map.
    // `caldec query Class.field` still shows them.
    let sig = if s.kind == Kind::Field {
        field_sig(&sig, &s.name)
    } else {
        &sig
    };
    format!("{}{lines} {export}{sig}{used}\n", " ".repeat(depth))
}

/// A field's signature without decorators. Signatures are cut at index time,
/// so a heavily decorated one may have lost its name; then just the name.
fn field_sig<'a>(sig: &'a str, name: &'a str) -> &'a str {
    let member = name.rsplit_once('.').map_or(name, |(_, m)| m);
    let stripped = strip_decorators(sig);
    let has_name = stripped
        .find(member)
        .is_some_and(|i| !stripped[i + member.len()..].starts_with("..."));
    if has_name && !stripped.starts_with('@') {
        stripped
    } else {
        member
    }
}

/// `sig` without its leading decorators (`@Name`, `@a.b(...)`, nested
/// parentheses and quoted strings respected). Unchanged if it's malformed.
fn strip_decorators(sig: &str) -> &str {
    let mut rest = sig;
    while let Some(after_at) = rest.strip_prefix('@') {
        let name_len = after_at
            .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.' || c == '$'))
            .unwrap_or(after_at.len());
        if name_len == 0 {
            return sig;
        }
        let mut tail = &after_at[name_len..];
        if tail.starts_with('(') {
            let Some(close) = matching_paren(tail) else {
                return sig;
            };
            tail = &tail[close + 1..];
        }
        rest = tail.trim_start();
    }
    if rest.is_empty() { sig } else { rest }
}

/// Byte index of the `)` closing the `(` that `s` starts with.
fn matching_paren(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut prev = '\0';
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) => {
                if c == q && prev != '\\' {
                    quote = None;
                }
            }
            None => match c {
                '\'' | '"' | '`' => quote = Some(c),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return (c == ')').then_some(i);
                    }
                }
                _ => {}
            },
        }
        prev = c;
    }
    None
}

/// `sig` cut to at most `max` characters, marked with `...` when cut.
pub(crate) fn cut(sig: &str, max: usize) -> String {
    match sig.char_indices().nth(max) {
        Some((i, _)) => format!("{}...", &sig[..i]),
        None => sig.to_string(),
    }
}

// ---- symbol ----

pub fn symbol(project: &Project, ix: &Index, query: &str, opts: Opts) -> Result<String> {
    let matches = find_symbols(ix, query);
    if opts.sites && (same_field(&matches) || same_mention(&matches)) {
        return Ok(edit_map_of(project, ix, &matches, opts));
    }
    // Uses of a field aren't in the index, and a match elsewhere isn't what
    // someone working in `backend/` is after: the source says more.
    let elsewhere = !matches.iter().any(|(f, _)| ix.in_scope(f));
    let source = || topic(project, ix, query, opts, !elsewhere);
    // Too much source: then the names there.
    let names = || {
        let any = elsewhere && !opts.sites && !query.contains(['/', '#']) && {
            let needle = squash(query);
            ix.facts.iter().any(|(f, p)| {
                ix.in_scope(f) && (named_after(f, &needle) || p.symbols.iter().any(|s| squash(&s.name).contains(&needle)))
            })
        };
        any.then(|| search_symbols(ix, query, opts).ok()).flatten()
    };
    if !matches.is_empty()
        && (elsewhere || only_fields(&matches))
        && let Some(out) = source().or_else(names)
    {
        let ids: Vec<String> = matches.iter().map(|(f, s)| graph::symbol_id(f, &s.name)).collect();
        let more = match ids.len().saturating_sub(3) {
            0 => String::new(),
            n => format!(" +{n} more"),
        };
        return Ok(format!("{query:?} is {}{more}; {out}", ids[..ids.len().min(3)].join(", ")));
    }
    match matches[..] {
        [] => {
            if let Some(out) = inherited(project, ix, query, opts) {
                return Ok(out);
            }
            let by_path = match (by_path_suffix(project, ix, query, opts), route_word(query)) {
                (Err(_), Some(word)) => return symbol(project, ix, word, opts),
                (found, _) => found?,
            };
            match by_path {
                Some(out) => Ok(out),
                None => match topic(project, ix, query, opts, true) {
            Some(out) => Ok(out),
            None => search_symbols(ix, query, opts),
        },
            }
        }
        [(file, s)] => Ok(symbol_detail(project, ix, file, s, opts, None)),
        _ => {
            let mut out = format!(
                "{} symbols match {query:?} (most used first):\n",
                matches.len()
            );
            let mut ranked: Vec<(usize, &str, &Symbol)> = matches
                .iter()
                .map(|(f, s)| (ix.used_in(&graph::symbol_id(f, &s.name), f).len(), *f, *s))
                .collect();
            ranked.sort_by_key(|(used, f, s)| (std::cmp::Reverse(*used), *f, s.lines.0));
            let found: Vec<(&str, &Symbol)> = ranked.iter().map(|(_, f, s)| (*f, *s)).collect();
            if let Some(all) = details(project, ix, &found, opts) {
                return Ok(out + &all);
            }
            for (used, file, s) in ranked.iter().take(LIST_MAX) {
                let sig = cut(&tidy(&s.signature), LIST_SIG_MAX);
                let _ = writeln!(out, " {}#{}  {sig}{}", file, s.name, used_suffix(*used));
            }
            out.push_str(&more_line(matches.len(), LIST_MAX));
            out.push_str("next: caldec query '<file>#<name>'\n");
            Ok(out)
        }
    }
}

/// Candidate and search lists show at most this many characters of a signature.
const LIST_SIG_MAX: usize = 60;
/// Entries in a name search (`--all` lists every one).
const SEARCH_MAX: usize = 15;

fn used_suffix(used: usize) -> String {
    if used > 0 {
        format!(" ←{used}")
    } else {
        String::new()
    }
}

/// `Class.member` where `member` comes from a base class: the base's
/// definition, with `this.` calls resolved for `Class` (its overrides).
fn inherited(project: &Project, ix: &Index, query: &str, opts: Opts) -> Option<String> {
    let (scope, name) = match query.rsplit_once('#') {
        Some((f, n)) => (Some(f), n),
        None => (None, query),
    };
    let (class, member) = name.rsplit_once('.')?;
    let classes: Vec<(&str, &Symbol)> = ix
        .facts
        .iter()
        .filter(|(f, _)| scope.is_none_or(|s| s == f.as_str()))
        .flat_map(|(f, p)| p.symbols.iter().map(move |s| (f.as_str(), s)))
        .filter(|(_, s)| s.name == class && s.kind == Kind::Class)
        .collect();
    // An ambiguous class name: let the normal search list the candidates.
    let [(file, _)] = classes[..] else {
        return None;
    };
    let (def_file, def) = ix.member_of(file, class, member)?;
    let mut out = format!("{name} is inherited; calls below are resolved for {class}:\n");
    let receiver = (file, class);
    out.push_str(&symbol_detail(project, ix, def_file, def, opts, Some(receiver)));
    Some(out)
}

/// A topic's source is the answer to a word that names no symbol, if all of
/// it fits in this many bytes.
const TOPIC_MAX: usize = 6000;
/// For a field used in more source than that, this much is shown.
const FIELD_MAX: usize = 2500;
/// Symbols matching a name are described in full, not listed, if all of them
/// fit in this many bytes.
const DETAILS_MAX: usize = 2500;

/// For a word that isn't a symbol's name (`report`, a route, an enum variant,
/// `next:`): the answer an agent would otherwise get in two or three more
/// steps, when it's small. `None` means the names that contain it are the
/// better answer: the topic is large.
///
/// `widen`: look in the whole project when nothing in the scope mentions it.
fn topic(project: &Project, ix: &Index, query: &str, opts: Opts, widen: bool) -> Option<String> {
    if opts.sites || query.contains(['/', '#']) || query.trim().len() < 3 {
        return None;
    }
    let needle = squash(query);
    let in_code = |f: &str| !crate::gather::is_test(f);
    let named: Vec<(&str, &Symbol)> = ix
        .facts
        .iter()
        .filter(|(f, _)| in_code(f))
        .flat_map(|(f, p)| p.symbols.iter().map(move |s| (f.as_str(), s)))
        .filter(|(_, s)| !needle.is_empty() && squash(&s.name).contains(&needle))
        .collect();
    let gather = |dir: &str, budget| crate::gather::run(project, ix, query, dir, budget);
    // First, as the end is often cut off: is this all, and can it be edited from?
    let answer = |dir: &str, g: crate::gather::Gathered| {
        let place = if dir.is_empty() { String::new() } else { format!(" in {dir}/") };
        let lines = g.text.lines().count();
        let what = if g.complete {
            format!("the source{place} that mentions {query:?}, complete, {lines} lines, exact: edit from it, no need to read these files (imports left out)")
        } else {
            format!("the main source{place} that mentions {query:?}, {lines} lines, exact: edit from it; the rest is listed at the end")
        };
        format!("{what}\n{}", g.text)
    };
    if opts.code {
        // Asked for source: whatever fits, the closest first.
        let dir = ix.scope.as_str();
        return gather(dir, crate::gather::BUDGET).map(|g| answer(dir, g));
    }
    // Reading every file is only worth it if the answer can be small: on a
    // large project the definitions alone often say it can't.
    let lines: usize = named
        .iter()
        .filter(|(f, _)| ix.in_scope(f))
        .filter(|(_, s)| matches!(s.kind, Kind::Function | Kind::Method | Kind::Class))
        .map(|(_, s)| s.lines.1 + 1 - s.lines.0)
        .sum();
    if lines * 30 <= TOPIC_MAX {
        let mut dirs = vec![ix.scope.as_str()];
        if widen && !ix.scope.is_empty() {
            dirs.push("");
        }
        for dir in dirs {
            if let Some(g) = gather(dir, TOPIC_MAX) {
                if g.complete && g.text.contains("== ") {
                    return Some(answer(dir, g));
                }
                break;
            }
        }
    }
    let exact = find_symbols(ix, query);
    if !exact.is_empty() {
        // A field: some of the source, and where the rest is, beats "no known
        // users". Any other name has an answer of its own.
        return (widen && only_fields(&exact))
            .then(|| gather(&ix.scope, FIELD_MAX))?
            .map(|g| answer(&ix.scope, g));
    }
    // Files named like it are part of the list, and often the answer.
    if ix.facts.keys().any(|f| in_code(f) && squash(f.rsplit('/').next().unwrap_or(f)).contains(&needle)) {
        return None;
    }
    // A class's answer lists its members.
    let top: Vec<(&str, &Symbol)> = named
        .iter()
        .filter(|(f, s)| {
            !named.iter().any(|(g, o)| {
                f == g && s.name.strip_prefix(o.name.as_str()).is_some_and(|r| r.starts_with('.'))
            })
        })
        .copied()
        .collect();
    let header = format!("no symbol is named {query:?}; {} contain it:\n", top.len());
    details(project, ix, &top, opts).map(|d| header + &d)
}

fn only_fields(found: &[(&str, &Symbol)]) -> bool {
    found.iter().all(|(_, s)| s.kind == Kind::Field)
}

/// The full answer for each of a few symbols, if that's short.
fn details(project: &Project, ix: &Index, found: &[(&str, &Symbol)], opts: Opts) -> Option<String> {
    if found.is_empty() || found.len() > 4 {
        return None;
    }
    let all: Vec<String> = found
        .iter()
        .map(|(f, s)| symbol_detail(project, ix, f, s, opts, None))
        .collect();
    let out = all.join("\n");
    (out.len() <= DETAILS_MAX).then_some(out)
}

/// first: most used, then exported, then top-level, then shorter names, then
/// path. Files named like `query` follow (`rate_limit` is a module, not a
/// symbol). When nothing contains it, two fallbacks before an error:
/// `Owner.member` with a real `Owner` lists its members, closest first; a
/// name of several words (`ws_handler`) lists names sharing the most words.
/// What a route is about: `agents` for `/agents`, `GET /agents/{id}` or
/// `/api/agents/:id`. `None` if the query isn't written as a route.
pub fn route_word(query: &str) -> Option<&str> {
    let path = match query.trim().split_once(' ') {
        Some((method, path)) if method.chars().all(|c| c.is_ascii_uppercase()) => path.trim(),
        Some(_) => return None,
        None => query.trim(),
    };
    let fixed = |p: &&str| p.len() > 2 && p.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'));
    path.strip_prefix('/')?.split(['/', '?']).rfind(fixed)
}

/// Outlines of the files named after a word come with the names that contain
/// it, if they fit in this many bytes: agents ask for them next, and another
/// request costs about as much as 6 KB of output.
const NAMED_OUTLINES_MAX: usize = 4000;

/// A part of the file's name is the (squashed) word, or either's plural:
/// `thread_service.py` and `threads.py` for `thread`.
fn named_after(file: &str, needle: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    let stem = name.split('.').next().unwrap_or(name);
    let one = |w: &str| w.strip_suffix('s').unwrap_or(w).to_string();
    !needle.is_empty() && (squash(stem) == needle || words(stem).iter().any(|w| one(w) == one(needle)))
}

fn search_symbols(ix: &Index, query: &str, opts: Opts) -> Result<String> {
    let raw = query.rsplit_once('#').map_or(query, |(_, n)| n);
    let needle = squash(raw);
    let all = || {
        ix.facts
            .iter()
            .flat_map(|(f, p)| p.symbols.iter().map(move |s| (f.as_str(), s)))
    };
    let stem = |f: &str| {
        let name = f.rsplit('/').next().unwrap_or(f);
        squash(name.split('.').next().unwrap_or(name))
    };
    // (score, file, symbol): a higher score ranks first, before use counts.
    let mut hits: Vec<(usize, &str, &Symbol)> = all()
        .filter(|(_, s)| !needle.is_empty() && squash(&s.name).contains(&needle))
        .map(|(f, s)| (0, f, s))
        .collect();
    // A file named after it is always worth showing; one whose name merely
    // contains it only when no symbol does.
    let mut files: Vec<&str> = ix
        .facts
        .keys()
        .map(String::as_str)
        .filter(|f| {
            let stem = stem(f);
            !needle.is_empty() && (named_after(f, &needle) || (hits.is_empty() && stem.contains(&needle)))
        })
        .collect();
    // What's in the directory the query names, unless nothing is.
    let scoped = !ix.scope.is_empty()
        && (hits.iter().any(|(_, f, _)| ix.in_scope(f)) || files.iter().any(|f| ix.in_scope(f)));
    if scoped {
        hits.retain(|(_, f, _)| ix.in_scope(f));
        files.retain(|f| ix.in_scope(f));
    }
    let code = |f: &str| !crate::gather::is_test(f);
    if files.iter().any(|f| code(f)) {
        files.retain(|f| code(f));
    }
    if scoped && hits.iter().any(|(_, f, _)| code(f)) {
        hits.retain(|(_, f, _)| code(f));
    }
    let mut header = if scoped {
        format!("{} in {}/ contain {query:?} (most used first):\n", plural(hits.len(), "symbol"), ix.scope.trim_end_matches('/'))
    } else {
        format!("no symbol named {query:?}; {} contain it (most used first):\n", hits.len())
    };
    let mut cap = SEARCH_MAX;
    let closest = hits.is_empty() && files.is_empty();
    let query_words = words(raw);
    if closest {
        cap = CLOSEST_MAX;
        let owner = raw
            .rsplit_once('.')
            .filter(|(owner, _)| all().any(|(_, s)| s.name == *owner));
        if let Some((owner, member)) = owner {
            let member_words = words(member);
            hits = all()
                .filter_map(|(f, s)| {
                    let own = s.name.strip_prefix(owner)?.strip_prefix('.')?;
                    Some((shared_words(&member_words, own), f, s))
                })
                .collect();
            header = format!(
                "{owner} has no member {member:?}; its {} members, closest first:\n",
                hits.len()
            );
        } else if query_words.len() > 1 {
            hits = all()
                .map(|(f, s)| (shared_words(&query_words, &s.name), f, s))
                .filter(|(n, _, _)| *n > 0)
                .collect();
            files = ix
                .facts
                .keys()
                .map(String::as_str)
                .filter(|f| query_words.contains(&stem(f)))
                .collect();
            header = format!(
                "no symbol contains {query:?}; {} share its words ({}), most shared first:\n",
                hits.len(),
                query_words.join(", ")
            );
        }
    }
    if hits.is_empty() && files.is_empty() {
        bail!(
            "no symbol or file matches {query:?} (try a directory, or `caldec query` for an overview)"
        );
    }
    let mut hits: Vec<(usize, usize, &str, &Symbol)> = hits
        .into_iter()
        .map(|(score, f, s)| {
            (
                score,
                ix.used_in(&graph::symbol_id(f, &s.name), f).len(),
                f,
                s,
            )
        })
        .collect();
    hits.sort_by_key(|(score, used, f, s)| {
        (
            std::cmp::Reverse(*score),
            std::cmp::Reverse(*used),
            !s.exported,
            s.name.contains('.'),
            s.name.len(),
            *f,
            s.lines.0,
        )
    });
    files.sort_by_key(|f| (stem(f) != needle, f.len(), *f));
    let mut outlines = String::new();
    if files.len() <= FILES_MAX && !closest && !opts.all {
        for f in &files {
            let _ = write!(outlines, "{f}:\n{}", outline(ix, f, &ix.facts[*f], Detail::NoCalls));
        }
    }
    if outlines.len() > NAMED_OUTLINES_MAX {
        outlines.clear();
    }
    let mut out = if hits.is_empty() {
        format!("no symbol contains {query:?}\n")
    } else {
        header
    };
    if !outlines.is_empty() {
        hits.retain(|(_, _, f, _)| !files.contains(f));
        cap = NAMES_MAX;
    }
    let shown = if opts.all { hits.len() } else { cap };
    for (_, used, file, s) in hits.iter().take(shown) {
        // Unique names stand alone (`caldec query <name>` finds them).
        let id = graph::symbol_id(file, &s.name);
        let label = ix.label(&id, "");
        let sig = cut(&tidy(&s.signature), LIST_SIG_MAX);
        let _ = writeln!(out, " {label}  {sig}{}", used_suffix(*used));
    }
    out.push_str(&more_line(hits.len(), shown));
    if !outlines.is_empty() {
        let _ = write!(out, "files named after it, outlined:\n{outlines}");
    } else if !files.is_empty() {
        let shown = if opts.all { files.len() } else { FILES_MAX };
        let _ = writeln!(
            out,
            "files named like it: {}{}",
            files[..files.len().min(shown)].join(", "),
            more(files.len(), shown)
        );
    }
    out.push_str(
        "next: caldec query <name> <name> --code (their source, in one call) | <file> (write a name with a path as '<file>#<name>')\n",
    );
    if !scoped && !query.contains(['/', '#', '.']) {
        let _ = writeln!(out, "or: caldec query {query} <dir>/ (the source there that mentions it, if short)");
    }
    Ok(out)
}

/// Entries in a "closest" list, after nothing contained the query.
const CLOSEST_MAX: usize = 10;

/// How many of `query_words` are words of `name`. Words of 4+ letters also
/// match a word that extends them by up to two letters, so `handle` finds
/// `handler` and `task` finds `tasks`, but `call` doesn't find `callers`.
fn shared_words(query_words: &[String], name: &str) -> usize {
    let name_words = words(name);
    let close = |a: &str, b: &str| {
        let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
        short.len() >= 4 && long.len() - short.len() <= 2 && long.starts_with(short)
    };
    query_words
        .iter()
        .filter(|q| name_words.iter().any(|n| q == &n || close(q, n)))
        .count()
}

/// Files listed after a name search (`--all` lists every one).
const FILES_MAX: usize = 5;

/// Lowercase, without the separators that differ between naming styles.
fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '_' | '-' | ' '))
        .flat_map(char::to_lowercase)
        .collect()
}

/// The words of a name in any style (`createApiKey`, `api_key`, `api-key`,
/// `HTTPServer`), lowercase, without repeats. Single letters are dropped.
fn words(s: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            words.push(std::mem::take(&mut cur));
            continue;
        }
        // A new word starts at a lower→upper step (`apiKey`), or at the last
        // capital of a run followed by lowercase (`HTTPServer` → `http`, `server`).
        let prev = i.checked_sub(1).map(|j| chars[j]);
        let next = chars.get(i + 1);
        if c.is_uppercase()
            && prev.is_some_and(|p| {
                p.is_lowercase()
                    || p.is_ascii_digit()
                    || (p.is_uppercase() && next.is_some_and(|n| n.is_lowercase()))
            })
        {
            words.push(std::mem::take(&mut cur));
        }
        cur.extend(c.to_lowercase());
    }
    words.push(cur);
    let mut out: Vec<String> = Vec::new();
    for w in words {
        if w.chars().count() > 1 && !out.contains(&w) {
            out.push(w);
        }
    }
    out
}

/// A file or directory named by its last components (`run_importer.py`,
/// `ws/mod.rs`, `templatetags/`), when it isn't a path from the current
/// directory or the root. Only for arguments that look like paths (a `/`, or
/// an extension of an indexed file), so a bare word stays a name search. One
/// match shows its view; several are listed.
fn by_path_suffix(
    project: &Project,
    ix: &Index,
    query: &str,
    opts: Opts,
) -> Result<Option<String>> {
    let q = query.trim_start_matches("./").trim_end_matches('/');
    let has_code_ext = q.rsplit_once('.').is_some_and(|(_, ext)| {
        ix.facts
            .keys()
            .any(|f| f.rsplit_once('.').is_some_and(|(_, e)| e == ext))
    });
    if q.is_empty() || query.contains('#') || !(query.contains('/') || has_code_ext) {
        return Ok(None);
    }
    let tail = format!("/{q}");
    let named = |p: &str| p == q || p.ends_with(&tail);
    let files: Vec<&str> = ix
        .facts
        .keys()
        .map(String::as_str)
        .filter(|f| named(f))
        .collect();
    let dirs: BTreeSet<&str> = ix
        .facts
        .keys()
        .flat_map(|f| f.match_indices('/').map(move |(i, _)| &f[..i]))
        .filter(|d| named(d))
        .collect();
    match (files.as_slice(), dirs.len()) {
        ([f], 0) => return file(project, ix, f, opts).map(Some),
        ([], 1) => return directory(ix, dirs.first().expect("one")).map(Some),
        ([], 0) => bail!(
            "no indexed code file or directory ends in {query:?} (`caldec query` lists the directories)"
        ),
        _ => {}
    }
    let mut all: Vec<String> = files.iter().map(|f| f.to_string()).collect();
    all.extend(dirs.iter().map(|d| format!("{d}/")));
    all.sort_by_key(|p| (p.len(), p.clone()));
    let shown = if opts.all { all.len() } else { LIST_MAX };
    let mut out = format!("{} paths end in {q:?}:\n", all.len());
    for p in all.iter().take(shown) {
        let _ = writeln!(out, " {p}");
    }
    out.push_str(&more_line(all.len(), shown));
    out.push_str("next: caldec query <path>\n");
    Ok(Some(out))
}

/// `file#name` exactly; else symbols whose full name is `query`; else members
/// whose own name is `query` (`find` matches `UserRepo.find`).
///
/// A name may also be written as in code: `find()`, and in Rust `Project::init`
/// or `query::run` (a function in the module `query`).
fn find_symbols<'a>(ix: &'a Index, query: &str) -> Vec<(&'a str, &'a Symbol)> {
    let query = query.trim_end_matches("()");
    let (file, name) = match query.rsplit_once('#') {
        Some((f, n)) => (Some(f), n),
        None => (None, query),
    };
    if !name.contains("::") {
        return find_named(ix, query);
    }
    let parts: Vec<&str> = name.split("::").filter(|p| !p.is_empty()).collect();
    let Some((&last, before)) = parts.split_last() else {
        return Vec::new();
    };
    let Some(&owner) = before.last() else {
        return find_named(ix, last);
    };
    let here = |f: &str| file.is_none_or(|file| f == file);
    let mut found = find_named(ix, &format!("{owner}.{last}"));
    if found.is_empty() {
        found = find_named(ix, last)
            .into_iter()
            .filter(|(f, s)| s.name == last && (owner == "crate" || is_module(f, owner)))
            .collect();
    }
    found.retain(|(f, _)| here(f));
    found
}

/// True if `file` is the module `name`: `src/query.rs`, `src/query/mod.rs`.
fn is_module(file: &str, name: &str) -> bool {
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    let stem = stem.strip_suffix("/mod").unwrap_or(stem);
    stem.rsplit('/').next() == Some(name)
}

fn find_named<'a>(ix: &'a Index, query: &str) -> Vec<(&'a str, &'a Symbol)> {
    let all = || {
        ix.facts
            .iter()
            .flat_map(|(f, p)| p.symbols.iter().map(move |s| (f.as_str(), s)))
    };
    if let Some((file, name)) = query.rsplit_once('#') {
        let exact: Vec<_> = all()
            .filter(|(f, s)| *f == file && s.name == name)
            .collect();
        if !exact.is_empty() {
            return exact;
        }
        // `file#init` for the method `Project.init` in that file.
        return all()
            .filter(|(f, s)| *f == file && s.name.rsplit_once('.').is_some_and(|(_, m)| m == name))
            .collect();
    }
    let exact: Vec<_> = all().filter(|(_, s)| s.name == query).collect();
    if !exact.is_empty() {
        return exact;
    }
    all()
        .filter(|(_, s)| s.name.rsplit_once('.').is_some_and(|(_, m)| m == query))
        .collect()
}

/// One symbol for `query` (as `caldec query` resolves names), or an error
/// that lists the candidates.
pub fn one_symbol<'a>(ix: &'a Index, query: &str) -> Result<(&'a str, &'a Symbol)> {
    match find_symbols(ix, query)[..] {
        [one] => Ok(one),
        [] => bail!("no symbol named {query:?} (`caldec query {query}` searches for it)"),
        ref many => {
            let list: Vec<String> = many.iter().map(|(f, s)| format!("{f}#{}", s.name)).collect();
            bail!("{query:?} names {} symbols: {}; give one as '<file>#<name>'", many.len(), list.join(", "))
        }
    }
}

/// The lines a change to `file#s` touches: definition, imports, calls, and
/// plain mentions when the name is unique. Used by `caldec rename`.
pub fn sites<'a>(project: &Project, ix: &'a Index, file: &'a str, s: &'a Symbol) -> Sites<'a> {
    collect_sites(project, ix, file, s)
}

/// `receiver`: the subclass an inherited method is shown for (see
/// [`callees_in_order`]).
fn symbol_detail(
    project: &Project,
    ix: &Index,
    file: &str,
    s: &Symbol,
    opts: Opts,
    receiver: Option<(&str, &str)>,
) -> String {
    if opts.sites {
        return edit_map(project, ix, file, s, opts);
    }
    let id = graph::symbol_id(file, &s.name);
    let mut out = String::new();
    let lines = if s.lines.0 == s.lines.1 {
        s.lines.0.to_string()
    } else {
        format!("{}-{}", s.lines.0, s.lines.1)
    };
    let _ = writeln!(out, "{id} :{lines}");
    if !opts.code {
        // With `--code`, the code below starts with it.
        let export = export_word(s, file);
        let _ = writeln!(out, "{export}{}", tidy(&s.signature));
    }

    // Members of a class or interface.
    let member_prefix = format!("{}.", s.name);
    let parsed = &ix.facts[file];
    for m in parsed
        .symbols
        .iter()
        .filter(|m| m.name.starts_with(&member_prefix) && !shown_elsewhere(parsed, m))
    {
        let mid = graph::symbol_id(file, &m.name);
        out.push_str(&symbol_line(m, file, 1, ix.used_in(&mid, file).len()));
    }

    let callers: Vec<(&str, String)> = ix
        .edges_into(&id)
        .filter(|e| e.kind == EdgeKind::Call)
        .map(|e| {
            (
                ix.owner(&e.from).unwrap_or(&e.from),
                format!("{}:{}", ix.label(&e.from, file), first_line(&e.detail)),
            )
        })
        .collect();
    let calling_files: BTreeSet<&str> = callers.iter().map(|(f, _)| *f).collect();
    // Files that import it without calling it (types, classes passed around).
    let imported_by: Vec<&str> = ix
        .edges_into(&id)
        .filter(|e| e.kind == EdgeKind::Ref && !calling_files.contains(e.from.as_str()))
        .map(|e| e.from.as_str())
        .collect();
    if !callers.is_empty() {
        let in_files = if calling_files.len() == callers.len() {
            String::new()
        } else {
            format!(" in {}", plural(calling_files.len(), "file"))
        };
        let list = files_list(&callers, |(f, _)| f, |(_, c)| c.clone(), opts);
        let _ = writeln!(out, "callers ({}{in_files}):{list}", callers.len());
    }
    if !imported_by.is_empty() {
        let label = if callers.is_empty() {
            "imported by"
        } else {
            "imported, not called, by"
        };
        let list = files_list(&imported_by, |f| f, |f| f.to_string(), opts);
        let _ = writeln!(out, "{label} ({}):{list}", imported_by.len());
    }
    if s.kind == Kind::Method && receiver.is_none() {
        let overrides: Vec<String> = ix
            .overrides(&id)
            .into_iter()
            .map(|(f, m)| {
                let mid = graph::symbol_id(f, &m.name);
                format!("{} :{}", ix.label(&mid, file), m.lines.0)
            })
            .collect();
        if !overrides.is_empty() {
            let _ = writeln!(
                out,
                "overridden in ({}): {}",
                overrides.len(),
                capped(&overrides)
            );
        }
    }
    let calls = callees_in_order(ix, &id, file, receiver);
    if !calls.is_empty() {
        let _ = writeln!(out, "calls ({}): {}", calls.len(), capped(&calls));
    }
    if crate::lang::is_format(file) {
        out.push_str(&mentioned_in(project, ix, file, s));
    } else if imported_by.is_empty() && callers.is_empty() {
        out.push_str("no known users (calls are matched by name; dynamic use isn't seen)\n");
    }
    if opts.code {
        out.push_str(&code_lines(project, &ix.facts[file].symbols, file, s, opts));
    }
    out
}

/// `--code` shows at most this many source lines (`--all` for every one).
const CODE_MAX_LINES: usize = 80;

/// `code:` and the symbol's source lines, each as `<n> <text>`. A class that
/// is too long stops at its first method: its members are listed above, and
/// which of them matter only the reader knows.
fn code_lines(project: &Project, symbols: &[Symbol], file: &str, s: &Symbol, opts: Opts) -> String {
    let Some(text) = read_lines(project, file) else {
        return String::new();
    };
    let (start, end) = (s.lines.0, s.lines.1.min(text.len()));
    let mut last = if opts.all { end } else { end.min(start + CODE_MAX_LINES - 1) };
    let method = symbols
        .iter()
        .filter(|m| m.kind == Kind::Method && m.name.strip_prefix(&s.name).is_some_and(|r| r.starts_with('.')))
        .filter(|m| m.lines.0 > start && m.lines.1 <= end)
        .min_by_key(|m| m.lines.0);
    let by_method = method.filter(|m| last < end && m.lines.0 <= last);
    if let Some(m) = by_method {
        last = m.lines.0 - 1;
        while last > start && text[last - 1].trim().is_empty() {
            last -= 1;
        }
    }
    if by_method.is_none() && last < end {
        let lines = crate::fold::fold(&text, start, end, CODE_MAX_LINES);
        return format!(
            "code, folded ({} lines; read the ranges you need, or --all):\n{}\n",
            end + 1 - start,
            lines.join("\n")
        );
    }
    let mut out = String::from("code:\n");
    for n in start..=last {
        let _ = writeln!(out, "{n} {}", text[n - 1]);
    }
    if let Some(m) = by_method {
        let _ = writeln!(out, "its methods' source, several at once: caldec query {} {}.<other> --code", m.name, s.name);
    }
    out
}

/// Site lines shown before cutting (`--all` shows every one).
const SITES_MAX: usize = 120;
/// Characters of a site line's text shown.
const SITE_TEXT_MAX: usize = 160;

/// The first line of a call edge's detail (every call line, comma-separated).
pub(crate) fn first_line(detail: &str) -> &str {
    detail.split(',').next().unwrap_or("")
}

fn read_lines(project: &Project, file: &str) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(project.root().join(file)).ok()?;
    Some(text.lines().map(str::to_string).collect())
}

/// True if `name` occurs in `line` as a whole word.
/// How code names a file of the formats around it: the path under its
/// `templates/` or `static/` directory (`front/channels.html`), else its
/// file name (`0001_init.sql`).
fn reference_name(path: &str) -> &str {
    for dir in ["templates/", "static/"] {
        if let Some(i) = path.rfind(dir)
            && (i == 0 || path.as_bytes()[i - 1] == b'/') {
                return &path[i + dir.len()..];
            }
    }
    path.rsplit('/').next().unwrap_or(path)
}

/// `text` names the file `name`, not a longer path ending in it
/// (`emails/base.html` doesn't name `base.html`).
fn names_file(text: &str, name: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/');
    text.match_indices(name).any(|(i, _)| {
        !text[..i].chars().next_back().is_some_and(part) && !text[i + name.len()..].chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

/// For a symbol of the formats around code: the other files that mention
/// its name as a whole word, with how many lines each.
fn mentioned_in(project: &Project, ix: &Index, file: &str, s: &Symbol) -> String {
    let short = s.name.rsplit('.').next().unwrap_or(&s.name);
    let files: Vec<&str> = ix.tracked().filter(|f| *f != file && crate::lang::may_use_names(f)).collect();
    let found = crate::gather::files_where(project, &files, &|t: &str| has_word(t, short));
    if found.is_empty() {
        return "not mentioned in other files\n".to_string();
    }
    let mut counted: Vec<(&str, usize)> =
        found.iter().map(|(f, lines)| (*f, lines.iter().filter(|l| has_word(l, short)).count())).collect();
    counted.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let shown: Vec<String> = counted.iter().take(LIST_MAX).map(|(f, n)| format!("{f} ({n})")).collect();
    let more = counted.len().saturating_sub(LIST_MAX);
    let more = if more > 0 { format!(", +{more} more") } else { String::new() };
    format!(
        "mentioned in {}: {}{more} (`--sites` lists the lines)\n",
        plural(counted.len(), "other file"),
        shown.join(", ")
    )
}

fn has_word(line: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    line.match_indices(name).any(|(i, _)| {
        !line[..i].chars().next_back().is_some_and(word)
            && !line[i + name.len()..].chars().next().is_some_and(word)
    })
}

/// Markup that templates fields (`{{ check.desc }}`), not indexed as code.
const TEMPLATE_EXTS: [&str; 8] = ["html", "htm", "jinja", "jinja2", "j2", "hbs", "vue", "svelte"];

/// True if `line` uses the field `name` as data: `.name`, `"name"` or
/// `'name'`, `name=` (not `==`) or `name:` (not `::`). A bare `name = ...` is
/// left out: that's a local variable far more often than the field.
/// In markup (`template`) only `x.name` and `name="name"` count, so CSS classes
/// and plain words don't.
fn uses_field(line: &str, name: &str, template: bool) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    line.match_indices(name).any(|(i, _)| {
        let before = line[..i].chars().next_back();
        let after_text = &line[i + name.len()..];
        let after = after_text.chars().next();
        if before.is_some_and(word) || after.is_some_and(word) {
            return false;
        }
        if template {
            let attr = line[..i].ends_with("name=\"") || line[..i].ends_with("name='");
            return before == Some('.') && line[..i - 1].chars().next_back().is_some_and(word)
                || attr && matches!(after, Some('"' | '\''));
        }
        match (before, after) {
            (Some('.'), _) => true,
            (Some(q @ ('"' | '\'')), Some(a)) => q == a,
            (_, Some('=')) => !after_text.starts_with("=="),
            (_, Some(':')) => !after_text.starts_with("::"),
            _ => false,
        }
    })
}

/// Methods shown for a class that declares a field of the same name.
const SIBLING_METHODS_MAX: usize = 8;

/// When line `n` of `file` declares a field `short` in another class (`Spec.desc`
/// for `Check.desc`), that class and its methods: a field added next to it may
/// need what they do (validation, conversion) even when the field listed doesn't.
fn sibling_class(ix: &Index, file: &str, n: usize, short: &str, field: &str) -> Option<String> {
    let parsed = ix.facts.get(file)?;
    let decl = parsed.symbols.iter().find(|m| {
        m.kind == Kind::Field && m.lines.0 <= n && n <= m.lines.1 && m.name.rsplit('.').next() == Some(short) && m.name != field
    })?;
    let (owner, _) = decl.name.rsplit_once('.')?;
    let class = parsed.symbols.iter().find(|c| c.name == owner)?;
    let prefix = format!("{owner}.");
    let methods: Vec<String> = parsed
        .symbols
        .iter()
        .filter(|m| matches!(m.kind, Kind::Method | Kind::Function) && m.name.strip_prefix(&prefix).is_some_and(|r| !r.contains('.')))
        .map(|m| format!("{} :{}", &m.name[prefix.len()..], m.lines.0))
        .collect();
    if methods.is_empty() {
        return Some(format!("   in {owner} :{}-{}\n", class.lines.0, class.lines.1));
    }
    let shown: Vec<&str> = methods.iter().take(SIBLING_METHODS_MAX).map(String::as_str).collect();
    Some(format!(
        "   in {owner} :{}-{}, which also has {}{}\n",
        class.lines.0,
        class.lines.1,
        shown.join(", "),
        more(methods.len(), SIBLING_METHODS_MAX)
    ))
}

/// For a field (`Check.desc`), the lines that read or write it, in the code and
/// templates that name its owner (`Check`, or a `check` variable).
/// Migrations are skipped, tests only counted. These are the lines a field
/// added next to it is likely to need, which calls and imports don't show.
/// Returns the uses outside tests, and the number in tests.
pub(crate) fn field_uses<'a>(project: &Project, ix: &'a Index, file: &'a str, s: &Symbol) -> (BTreeMap<&'a str, BTreeMap<usize, &'static str>>, usize) {
    let mut uses: BTreeMap<&str, BTreeMap<usize, &'static str>> = BTreeMap::new();
    let mut in_tests = 0;
    let Some((owner, short)) = s.name.rsplit_once('.') else {
        return (uses, 0);
    };
    if s.kind != Kind::Field {
        return (uses, 0);
    }
    let owner = owner.rsplit('.').next().unwrap_or(owner);
    let mut variable = owner.to_string();
    if let Some(first) = variable.get(..1) {
        variable.replace_range(..1, &first.to_lowercase());
    }
    for path in ix.files.keys() {
        let path = path.as_str();
        if path.split('/').any(|d| d == "migrations") || crate::lang::is_prose(path) {
            continue;
        }
        let ext = path.rsplit_once('.').map_or("", |(_, e)| e);
        let template = TEMPLATE_EXTS.contains(&ext) && !ix.facts.contains_key(path);
        if !template && !ix.facts.contains_key(path) {
            continue;
        }
        let Some(lines) = read_lines(project, path) else {
            continue;
        };
        if path != file && !lines.iter().any(|l| has_word(l, owner) || has_word(l, &variable)) {
            continue;
        }
        let test = crate::gather::is_test(path);
        for (i, l) in lines.iter().enumerate() {
            if uses_field(l, short, template) {
                if test {
                    in_tests += 1;
                } else {
                    uses.entry(path).or_default().insert(i + 1, "use");
                }
            }
        }
    }
    (uses, in_tests)
}

/// `--sites`: every place a change to the symbol has to touch, with the text
/// of each line, grouped by file: its definition, the imports of it, every
/// call. When its name is unique in the project, other lines that mention
/// it in those files too (type annotations, comments, strings).
/// The lines a change to a symbol touches (see [`edit_map`]).
pub struct Sites<'a> {
    /// file -> line -> what it is (`def`, `call`, `import`, `text`).
    pub lines: BTreeMap<&'a str, BTreeMap<usize, &'static str>>,
    /// Each listed file's lines.
    pub texts: BTreeMap<&'a str, Vec<String>>,
    /// The short name is unique in the project, so plain mentions are included.
    pub unique: bool,
    /// The name as written at each site (`find` for `UserRepo.find`).
    pub short: &'a str,
}

fn collect_sites<'a>(project: &Project, ix: &'a Index, file: &'a str, s: &'a Symbol) -> Sites<'a> {
    let id = graph::symbol_id(file, &s.name);
    // file -> line -> what it is
    let mut sites: BTreeMap<&str, BTreeMap<usize, &'static str>> = BTreeMap::new();
    let short = s.name.rsplit('.').next().unwrap_or(&s.name);
    // The line that names it, past any attributes or decorators.
    let def_line = read_lines(project, file)
        .and_then(|lines| (s.lines.0..=s.lines.1).find(|&n| lines.get(n - 1).is_some_and(|l| has_word(l, short))))
        .unwrap_or(s.lines.0);
    sites.entry(file).or_default().insert(def_line, "def");
    for e in ix.edges_into(&id) {
        let from = ix.owner(&e.from).unwrap_or(&e.from);
        match e.kind {
            EdgeKind::Call => {
                for l in e.detail.split(',').filter_map(|l| l.parse().ok()) {
                    sites.entry(from).or_default().insert(l, "call");
                }
            }
            EdgeKind::Ref => {
                if let Ok(l) = e.detail.parse() {
                    sites.entry(from).or_default().entry(l).or_insert("import");
                }
            }
            EdgeKind::Import => {}
        }
    }
    // The formats around code (a CSS class, a column, a template block) are
    // used by being mentioned: every whole-word mention in the project counts.
    let format = crate::lang::is_format(file);
    let unique = format
        || ix
            .facts
            .values()
            .flat_map(|p| &p.symbols)
            .filter(|o| o.name.rsplit('.').next() == Some(short))
            .count()
            == 1;
    let mut texts: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    if format {
        let files: Vec<&str> = ix.tracked().filter(|f| crate::lang::may_use_names(f)).collect();
        // A column or key: where its table or section is named too.
        let owner = s.name.rsplit_once('.').map(|(o, _)| o.rsplit('.').next().unwrap_or(o));
        let test = |t: &str| has_word(t, short) && owner.is_none_or(|o| has_word(t, o));
        for (f, lines) in crate::gather::files_where(project, &files, &test) {
            let entry = sites.entry(f).or_default();
            for (i, l) in lines.iter().enumerate() {
                if has_word(l, short) {
                    entry.entry(i + 1).or_insert("text");
                }
            }
            texts.insert(f, lines);
        }
    }
    let files: Vec<&str> = sites.keys().copied().collect();
    for f in files {
        let Some(lines) = read_lines(project, f) else {
            continue;
        };
        if unique {
            let entry = sites.entry(f).or_default();
            for (i, l) in lines.iter().enumerate() {
                if has_word(l, short) {
                    entry.entry(i + 1).or_insert("text");
                }
            }
        }
        texts.insert(f, lines);
    }
    Sites {
        lines: sites,
        texts,
        unique,
        short,
    }
}

fn edit_map(project: &Project, ix: &Index, file: &str, s: &Symbol, opts: Opts) -> String {
    edit_map_of(project, ix, &[(file, s)], opts)
}

/// Several fields with one full name (a Rust `User.city` and the TypeScript
/// `User.city` it's sent to) are one change: `--sites` lists them together.
fn same_field(found: &[(&str, &Symbol)]) -> bool {
    (2..=SAME_FIELD_MAX).contains(&found.len())
        && found.iter().all(|(_, s)| s.kind == Kind::Field && s.name.contains('.') && s.name == found[0].1.name)
}

/// At most this many same-named fields are listed together.
const SAME_FIELD_MAX: usize = 4;

/// Several symbols of the formats around code with one name (a CSS class
/// styled in three rules, and the template element with that id) are one
/// change: they're used by being mentioned, so `--sites` lists them together.
fn same_mention(found: &[(&str, &Symbol)]) -> bool {
    found.len() >= 2
        && found.iter().all(|(f, s)| crate::lang::is_format(f) && s.name == found[0].1.name)
}

/// The language a file is written in, for telling same-named symbols apart.
fn language(file: &str) -> Option<&'static str> {
    Some(match file.rsplit_once('.')?.1 {
        "rs" => "Rust",
        "ts" | "tsx" | "mts" | "cts" => "TypeScript",
        "js" | "jsx" | "mjs" | "cjs" => "JavaScript",
        "py" | "pyi" => "Python",
        "java" => "Java",
        "c" | "h" => "C",
        "cc" | "cpp" | "cxx" | "c++" | "hh" | "hpp" | "hxx" | "h++" | "ipp" | "tpp" | "inl" => "C++",
        "cs" => "C#",
        "sh" | "bash" => "Shell",
        _ => return None,
    })
}

fn span(s: &Symbol) -> String {
    if s.lines.0 == s.lines.1 {
        s.lines.0.to_string()
    } else {
        format!("{}-{}", s.lines.0, s.lines.1)
    }
}

/// `found`: one symbol, or several fields with one full name (see [`same_field`]).
fn edit_map_of(project: &Project, ix: &Index, found: &[(&str, &Symbol)], opts: Opts) -> String {
    let (file, s) = found[0];
    let Sites {
        lines: mut sites,
        mut texts,
        unique,
        short,
    } = collect_sites(project, ix, file, s);
    for &(f, o) in &found[1..] {
        let more = collect_sites(project, ix, f, o);
        for (g, lines) in more.lines {
            let entry = sites.entry(g).or_default();
            for (n, what) in lines {
                if what == "def" {
                    entry.insert(n, what);
                } else {
                    entry.entry(n).or_insert(what);
                }
            }
        }
        for (g, t) in more.texts {
            texts.entry(g).or_insert(t);
        }
    }
    // A column or config key is used by being mentioned: its mentions stay.
    let field = s.kind == Kind::Field && s.name.contains('.') && !crate::lang::is_format(file);
    if field {
        // Plain mentions are noise next to the uses below.
        for lines in sites.values_mut() {
            lines.retain(|_, what| *what != "text");
        }
        sites.retain(|_, lines| !lines.is_empty());
    }
    let mut uses_in_tests = 0;
    for &(f, o) in found {
        let (uses, in_tests) = field_uses(project, ix, f, o);
        uses_in_tests = uses_in_tests.max(in_tests);
        for (g, lines) in uses {
            let entry = sites.entry(g).or_default();
            for (n, what) in lines {
                entry.entry(n).or_insert(what);
            }
            if !texts.contains_key(g)
                && let Some(t) = read_lines(project, g)
            {
                texts.insert(g, t);
            }
        }
    }
    let total: usize = sites.values().map(|m| m.len()).sum();
    let mut out = String::new();
    if let [_] = found {
        let _ = writeln!(out, "{} :{}", graph::symbol_id(file, &s.name), span(s));
    } else {
        let what = if s.kind == Kind::Field { "a field" } else { "defined" };
        let _ = writeln!(out, "{} is {what} in {} places, listed together:", s.name, found.len());
        for (f, o) in found {
            let lang = language(f).map_or(String::new(), |l| format!(" ({l})"));
            let _ = writeln!(out, " {} :{}{lang}", graph::symbol_id(f, &o.name), span(o));
        }
    }
    let _ = writeln!(out, "sites ({total} in {}):", plural(sites.len(), "file"));
    let mut shown = 0;
    'files: for (f, lines) in &sites {
        let _ = writeln!(out, "{f}");
        for (n, what) in lines {
            if !opts.all && shown == SITES_MAX {
                break 'files;
            }
            let text = texts
                .get(f)
                .and_then(|t| t.get(n - 1))
                .map_or(String::new(), |l| cut(l.trim(), SITE_TEXT_MAX));
            let _ = writeln!(out, " {n} {what}  {text}");
            shown += 1;
            if field && *what == "use"
                && let Some(context) = sibling_class(ix, f, *n, short, &s.name)
            {
                out.push_str(&context);
            }
        }
    }
    out.push_str(&more_line(total, shown));
    if field {
        let tests = if uses_in_tests > 0 {
            format!("; {uses_in_tests} more in tests aren't listed")
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "use: lines that read or write `.{short}`, `\"{short}\"`, `{short}=` or `{short}:` in code and templates that name its class (migrations skipped{tests})"
        );
    } else if unique {
        out.push_str("text: other lines in these files that mention the name\n");
    } else {
        let _ = writeln!(
            out,
            "only calls and imports are listed: `{short}` names other symbols too, so plain mentions (types, comments) aren't"
        );
    }
    out.push_str("calls are matched by name: dynamic or inherited calls may be missing\n");
    if total >= APPLY_HINT_SITES {
        out.push_str(APPLY_HINT);
    }
    out
}

/// With this many sites, point to `caldec apply` right where the agent is
/// about to make many small edits. (Measured: put here, agents that batch
/// use it, and agents that don't ignore it at no cost; put in AGENTS.md
/// instead, it made smaller models do more work.)
pub const APPLY_HINT_SITES: usize = 6;
const APPLY_HINT: &str = "to change many of these lines, use one `caldec apply <<'CAL'` ... `CAL` call instead of one edit per line: \
`path:N text` replaces line N, `path:N+ text` inserts after it, `path:N-` deletes it, `path:N-M` replaces lines N-M; \
lines after a head that aren't heads are more lines of its text (a block). Numbered as above; text without leading spaces takes the line's indent. \
Run it on its own; it prints the edited lines with their new numbers, so there's no need to read the file again. Refused, writing nothing, if a file changed since this listing.\n";

// ---- dispatch ----

/// What a `caldec query` argument refers to.
pub enum Target {
    Overview,
    Directory(String),
    File(String),
    Symbol(String),
}

/// Classify `arg`. Paths go through [`Project::locate`] (relative to `cwd`,
/// then to the project root); existing ones are files or directories. Anything
/// else is a symbol query, where the file part of `file#name` is located the
/// same way.
pub fn target(project: &Project, cwd: &std::path::Path, arg: Option<&str>) -> Result<Target> {
    let Some(arg) = arg else {
        return Ok(Target::Overview);
    };
    if let Some(rel) = project.locate(cwd, arg)? {
        if project.root().join(&rel).is_dir() {
            let dir = if rel == "." { String::new() } else { rel };
            return Ok(Target::Directory(dir));
        }
        return Ok(Target::File(rel));
    }
    if let Some((file, name)) = arg.rsplit_once('#')
        && let Some(rel) = project.locate(cwd, file)?
    {
        return Ok(Target::Symbol(format!("{rel}#{name}")));
    }
    Ok(Target::Symbol(arg.to_string()))
}

pub fn run(project: &Project, ix: &Index, target: &Target, opts: Opts) -> Result<String> {
    match target {
        Target::Overview => Ok(overview(ix)),
        Target::Directory(d) => directory(ix, d),
        Target::File(f) => file(project, ix, f, opts),
        Target::Symbol(q) => symbol(project, ix, q, opts),
    }
}

// ---- formatting helpers ----

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

fn more(total: usize, shown: usize) -> String {
    if total > shown {
        format!(" +{} more", total - shown)
    } else {
        String::new()
    }
}

fn more_line(total: usize, shown: usize) -> String {
    if total > shown {
        format!(" +{} more\n", total - shown)
    } else {
        String::new()
    }
}

/// A list of entries that each belong to a file, with its leading separator
/// (it follows a `label:`). Short lists are inline; `--all` puts one entry per
/// line, so the output can be piped to `head` or `grep`. Otherwise it's a
/// summary of per-directory counts, most first: directories are split further
/// while one still holds more than half the entries, so the counts say where
/// the uses actually are (`modules/object-record/ 210`, not `modules/ 699`).
fn files_list<T>(
    items: &[T],
    file_of: impl Fn(&T) -> &str,
    show: impl Fn(&T) -> String,
    opts: Opts,
) -> String {
    if items.len() <= EXACT_MAX {
        return format!(" {}", items.iter().map(show).collect::<Vec<_>>().join(", "));
    }
    if opts.all {
        return items
            .iter()
            .map(|i| {
                let (file, entry) = (file_of(i), show(i));
                if entry == file {
                    format!("\n  {file}")
                } else {
                    format!("\n  {file}  {entry}")
                }
            })
            .collect();
    }
    let dir_at = |file: &str, depth: usize| -> String {
        let parts: Vec<&str> = file.split('/').collect();
        let dirs = &parts[..parts.len().saturating_sub(1)];
        if dirs.is_empty() {
            "./".to_string()
        } else {
            format!("{}/", dirs[..depth.min(dirs.len())].join("/"))
        }
    };
    let group = |depth: usize| {
        let mut groups: BTreeMap<String, usize> = BTreeMap::new();
        for item in items {
            *groups.entry(dir_at(file_of(item), depth)).or_default() += 1;
        }
        groups
    };
    let mut best = group(1);
    for depth in 2..=12 {
        let largest = best.values().copied().max().unwrap_or(0);
        let next = group(depth);
        if next == best {
            continue; // a single-child level: keep looking deeper
        }
        // Go deeper only while that's what makes the summary informative.
        if best.len() > GROUPS_MAX || (largest * 2 <= items.len() && next.len() > GROUPS_MAX) {
            break;
        }
        best = next;
    }
    let mut groups: Vec<(usize, String)> = best.into_iter().map(|(d, n)| (n, d)).collect();
    groups.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let shown: Vec<String> = groups
        .iter()
        .take(GROUPS_MAX)
        .map(|(n, d)| format!("{d} {n}"))
        .collect();
    format!(
        " {}{} (--all to list)",
        shown.join(", "),
        more(groups.len(), GROUPS_MAX)
    )
}

/// Comma-separated, cut off after `LIST_MAX` entries.
fn capped<S: AsRef<str>>(items: &[S]) -> String {
    let shown: Vec<&str> = items.iter().take(LIST_MAX).map(AsRef::as_ref).collect();
    format!("{}{}", shown.join(", "), more(items.len(), LIST_MAX))
}

/// Remove the spaces whitespace-collapsing leaves inside brackets:
/// `update( @Param('id') id: string, )` → `update(@Param('id') id: string,)`.
/// Text inside string literals is left alone.
pub fn tidy(sig: &str) -> String {
    let chars: Vec<char> = sig.chars().collect();
    let mut out = String::with_capacity(sig.len());
    let mut quote: Option<char> = None;
    for (i, &c) in chars.iter().enumerate() {
        if let Some(q) = quote {
            out.push(c);
            if c == q && chars.get(i.wrapping_sub(1)) != Some(&'\\') {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => {
                quote = Some(c);
                out.push(c);
            }
            ' ' if out.ends_with(['(', '[']) => {}
            ' ' if matches!(chars.get(i + 1), Some(')') | Some(']') | Some(',')) => {}
            _ => out.push(c),
        }
    }
    out
}
