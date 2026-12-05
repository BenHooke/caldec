//! `caldec query`: compact, agent-oriented views of the index.
//!
//! Four levels, each small enough to read in one go and pointing at the next:
//! overview → directory → file → symbol. All output is plain text, one record
//! per line, deterministic. Format reference: `output_formats.md` §2.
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
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;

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
}
/// Entries in the overview's "most used" and "packages" lists.
const TOP_MAX: usize = 10;
/// Exported names shown per file in a directory view.
const NAMES_MAX: usize = 8;

/// Everything a query reads: tracked files, every code file's facts, and the graph.
pub struct Index {
    files: FileState,
    facts: BTreeMap<String, Parsed>,
    edges: Vec<Edge>,
    /// node id → indexes into `edges`
    incoming: HashMap<String, Vec<usize>>,
    outgoing: HashMap<String, Vec<usize>>,
    /// symbol name (`Class.member`) → how many files define it
    name_count: HashMap<String, usize>,
}

impl Index {
    pub fn load(project: &Project) -> Result<Index> {
        let files = state::load(project)?;
        let Some(edges) = graph::load(project)? else {
            bail!("no index yet (run `caldec index`)");
        };
        let facts = load_facts(project, &files)?;
        let mut incoming: HashMap<String, Vec<usize>> = HashMap::new();
        let mut outgoing: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, e) in edges.iter().enumerate() {
            incoming.entry(e.to.clone()).or_default().push(i);
            outgoing.entry(e.from.clone()).or_default().push(i);
        }
        let mut name_count: HashMap<String, usize> = HashMap::new();
        for parsed in facts.values() {
            let names: BTreeSet<&str> = parsed.symbols.iter().map(|s| s.name.as_str()).collect();
            for name in names {
                *name_count.entry(name.to_string()).or_default() += 1;
            }
        }
        Ok(Index {
            files,
            facts,
            edges,
            incoming,
            outgoing,
            name_count,
        })
    }

    /// Leak the index instead of freeing it: a query exits right after, and
    /// freeing a large project's index takes longer than the OS reclaiming it.
    pub fn leak(self) {
        std::mem::forget(self);
    }

    fn edges_into(&self, node: &str) -> impl Iterator<Item = &Edge> {
        self.incoming
            .get(node)
            .into_iter()
            .flatten()
            .map(|&i| &self.edges[i])
    }

    fn edges_from(&self, node: &str) -> impl Iterator<Item = &Edge> {
        self.outgoing
            .get(node)
            .into_iter()
            .flatten()
            .map(|&i| &self.edges[i])
    }

    fn owner<'a>(&'a self, node: &str) -> Option<&'a str> {
        graph::owner(node, &self.files)
    }

    /// Other files that reference or call `id` (a symbol).
    fn used_in(&self, id: &str, own_file: &str) -> BTreeSet<&str> {
        self.edges_into(id)
            .filter(|e| e.kind != EdgeKind::Import)
            .filter_map(|e| self.owner(&e.from))
            .filter(|f| *f != own_file)
            .collect()
    }

    /// How to print symbol `id` in a view of `file`: the bare name when it's
    /// in `file` or no other file defines that name (so `caldec query <name>`
    /// finds exactly it), else the full `path#name`. File ids stay paths.
    fn label<'a>(&self, id: &'a str, file: &str) -> &'a str {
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
                    for path in part {
                        if let Some(parsed) = symbols::load(project, path)? {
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
    for (sub, n) in subdirs {
        let _ = writeln!(out, " {sub}/ {}", plural(n, "file"));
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
    if !users.is_empty() {
        let users: Vec<&str> = users.into_iter().collect();
        let _ = writeln!(
            out,
            "used by:{}",
            files_list(&users, |f| f, |f| f.to_string(), opts)
        );
    }

    let containers: BTreeSet<&str> = parsed.symbols.iter().map(|s| s.name.as_str()).collect();
    for s in parsed
        .symbols
        .iter()
        .filter(|s| !shown_elsewhere(parsed, s))
    {
        let depth = match s.name.split_once('.') {
            Some((container, _)) if containers.contains(container) => 1,
            _ => 0,
        };
        let id = graph::symbol_id(path, &s.name);
        out.push_str(&symbol_line(s, path, depth, ix.used_in(&id, path).len()));
        let calls = callees(ix, &id, path);
        if !calls.is_empty() {
            let _ = writeln!(out, "{} → {}", " ".repeat(depth + 1), capped(&calls));
        }
    }
    let module_calls = callees(ix, path, path);
    if !module_calls.is_empty() {
        let _ = writeln!(out, "module code → {}", capped(&module_calls));
    }
    Ok(out)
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
fn callees_in_order(ix: &Index, node: &str, file: &str) -> Vec<String> {
    let mut calls: Vec<(usize, String)> = ix
        .edges_from(node)
        .filter(|e| e.kind == EdgeKind::Call)
        .map(|e| {
            let line = e.detail.parse().unwrap_or(0);
            (line, format!("{}:{line}", ix.label(&e.to, file)))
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
fn cut(sig: &str, max: usize) -> String {
    match sig.char_indices().nth(max) {
        Some((i, _)) => format!("{}...", &sig[..i]),
        None => sig.to_string(),
    }
}

// ---- symbol ----

pub fn symbol(ix: &Index, query: &str, opts: Opts) -> Result<String> {
    let matches = find_symbols(ix, query);
    match matches[..] {
        [] => search_symbols(ix, query, opts),
        [(file, s)] => Ok(symbol_detail(ix, file, s, opts)),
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

/// No exact match: symbols whose name contains `query`, ignoring case. Ranked
/// so the likeliest entry points come first: most used, then exported, then
/// top-level, then shorter names, then path. Errors only if nothing contains
/// it either.
fn search_symbols(ix: &Index, query: &str, opts: Opts) -> Result<String> {
    let needle = query
        .rsplit_once('#')
        .map_or(query, |(_, n)| n)
        .to_lowercase();
    let hits: Vec<(&str, &Symbol)> = ix
        .facts
        .iter()
        .flat_map(|(f, p)| p.symbols.iter().map(move |s| (f.as_str(), s)))
        .filter(|(_, s)| !needle.is_empty() && s.name.to_lowercase().contains(&needle))
        .collect();
    if hits.is_empty() {
        bail!(
            "no symbol matches {query:?} (try a file or directory, or `caldec query` for an overview)"
        );
    }
    let mut hits: Vec<(usize, &str, &Symbol)> = hits
        .into_iter()
        .map(|(f, s)| (ix.used_in(&format!("{f}#{}", s.name), f).len(), f, s))
        .collect();
    hits.sort_by_key(|(used, f, s)| {
        (
            std::cmp::Reverse(*used),
            !s.exported,
            s.name.contains('.'),
            s.name.len(),
            *f,
            s.lines.0,
        )
    });
    let shown = if opts.all { hits.len() } else { SEARCH_MAX };
    let mut out = format!(
        "no symbol named {query:?}; {} contain it (most used first):\n",
        hits.len()
    );
    for (used, file, s) in hits.iter().take(shown) {
        // Unique names stand alone (`caldec query <name>` finds them).
        let id = graph::symbol_id(file, &s.name);
        let label = ix.label(&id, "");
        let sig = cut(&tidy(&s.signature), LIST_SIG_MAX);
        let _ = writeln!(out, " {label}  {sig}{}", used_suffix(*used));
    }
    out.push_str(&more_line(hits.len(), shown));
    out.push_str("next: caldec query <name> (or '<file>#<name>' when it has a path)\n");
    Ok(out)
}

/// `file#name` exactly; else symbols whose full name is `query`; else members
/// whose own name is `query` (`find` matches `UserRepo.find`).
fn find_symbols<'a>(ix: &'a Index, query: &str) -> Vec<(&'a str, &'a Symbol)> {
    let all = || {
        ix.facts
            .iter()
            .flat_map(|(f, p)| p.symbols.iter().map(move |s| (f.as_str(), s)))
    };
    if let Some((file, name)) = query.rsplit_once('#') {
        return all()
            .filter(|(f, s)| *f == file && s.name == name)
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

fn symbol_detail(ix: &Index, file: &str, s: &Symbol, opts: Opts) -> String {
    let id = graph::symbol_id(file, &s.name);
    let mut out = String::new();
    let lines = if s.lines.0 == s.lines.1 {
        s.lines.0.to_string()
    } else {
        format!("{}-{}", s.lines.0, s.lines.1)
    };
    let _ = writeln!(out, "{id} :{lines}");
    let export = export_word(s, file);
    let _ = writeln!(out, "{export}{}", tidy(&s.signature));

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
                format!("{}:{}", ix.label(&e.from, file), e.detail),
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
    let calls = callees_in_order(ix, &id, file);
    if !calls.is_empty() {
        let _ = writeln!(out, "calls ({}): {}", calls.len(), capped(&calls));
    }
    if imported_by.is_empty() && callers.is_empty() {
        out.push_str("no known users (calls are matched by name; dynamic use isn't seen)\n");
    }
    out
}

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
        Target::Symbol(q) => symbol(ix, q, opts),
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
