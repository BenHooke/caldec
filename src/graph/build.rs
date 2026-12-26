//! Resolving files into edges, recording what each file's resolution
//! depended on so later runs can re-resolve only what a change affects.

use super::{Confidence, Edge, EdgeKind, symbol_id};
use crate::lang::{Call, ImportResolver, Kind, Parsed, ProjectFiles, Resolved, adapter_for};
use crate::project::Project;
use crate::state::FileState;
use crate::symbols;
use anyhow::Result;
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::rc::Rc;

/// Re-export chains longer than this are not followed.
const MAX_REEXPORT_DEPTH: usize = 8;

/// What resolving one file depended on.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FileDeps {
    /// Import statements in this file that didn't resolve.
    pub unresolved: usize,
    /// Paths whose facts were read or whose existence was checked, as
    /// [`dep_key`]s. If a file with one of these keys is added, modified,
    /// deleted or renamed, this file is re-resolved.
    pub deps: BTreeSet<String>,
}

/// The key a dependency is recorded under: the path without the extensions
/// of its file name (`src/a/index.d.ts` → `src/a/index`). Resolvers probe one
/// name with many extensions (`.ts`, `.tsx`, `.d.ts`, `/index.ts`, …), which
/// made the record of a large monorepo hundreds of MB; one key per name keeps
/// it small. A change to any file with that name re-resolves the dependent:
/// sometimes more often than needed, never less.
pub fn dep_key(path: &str) -> &str {
    let name = path.rfind('/').map_or(0, |i| i + 1);
    // From the first dot after the name's first character (so `.env` stays).
    match path.get(name + 1..).and_then(|rest| rest.find('.')) {
        Some(i) => &path[..name + 1 + i],
        None => path,
    }
}

/// Result of resolving a set of files.
pub struct Computed {
    pub edges: Vec<Edge>,
    /// Config files the resolvers read (e.g. tsconfig.json and what it extends).
    pub configs: BTreeSet<String>,
    pub warnings: Vec<String>,
}

/// Resolve `targets` (project-relative paths of files with an adapter) into
/// edges. Facts of other files are loaded on demand. Each target's
/// dependencies go to `sink` as soon as it is done: kept as strings until the
/// end, a large monorepo's were most of the build's memory.
pub fn compute(
    project: &Project,
    files: &FileState,
    targets: &[&str],
    sink: &mut dyn FnMut(String, FileDeps),
) -> Result<Computed> {
    let tracked = TrackedFiles {
        project,
        files,
        seen: RefCell::default(),
        interned: RefCell::default(),
        recorders: RefCell::default(),
        configs: RefCell::default(),
        by_name: OnceCell::new(),
        dirs_by_name: OnceCell::new(),
    };
    let mut resolvers: HashMap<&'static str, Box<dyn ImportResolver + '_>> = HashMap::new();
    for path in files.keys() {
        if let Some(adapter) = adapter_for(path) {
            resolvers
                .entry(adapter.name())
                .or_insert_with(|| adapter.resolver(&tracked));
        }
    }
    let mut b = Builder {
        tracked: &tracked,
        resolvers,
        cache: RefCell::default(),
        resolved: RefCell::default(),
        exports: RefCell::default(),
        exportable: RefCell::default(),
        replayed: RefCell::default(),
        exporters: RefCell::default(),
        exporter_files: RefCell::default(),
        load_error: RefCell::default(),
        imports: BTreeMap::new(),
        refs: BTreeMap::new(),
        calls: BTreeMap::new(),
        unresolved: 0,
    };

    for &path in targets {
        tracked.take_seen();
        b.replayed.borrow_mut().clear();
        let before = b.unresolved;
        if let Some((parsed, calls)) = b.target_facts(path) {
            b.file(path, &parsed, &calls);
        }
        let mut seen = tracked.take_seen();
        seen.remove(path);
        let deps = seen.iter().map(|p| dep_key(p).to_string()).collect();
        let unresolved = b.unresolved - before;
        sink(path.to_string(), FileDeps { unresolved, deps });
    }
    if let Some(e) = b.load_error.take() {
        return Err(e);
    }
    let mut warnings: Vec<String> = b.resolvers.values().flat_map(|r| r.warnings()).collect();
    warnings.sort();
    Ok(Computed {
        edges: b.into_edges(),
        configs: tracked.configs.take(),
        warnings,
    })
}

/// Specifiers of `path`'s imports that don't resolve, in source order.
pub fn unresolved_imports(project: &Project, files: &FileState, path: &str) -> Result<Vec<String>> {
    let tracked = TrackedFiles {
        project,
        files,
        seen: RefCell::default(),
        interned: RefCell::default(),
        recorders: RefCell::default(),
        configs: RefCell::default(),
        by_name: OnceCell::new(),
        dirs_by_name: OnceCell::new(),
    };
    let Some(adapter) = adapter_for(path) else {
        return Ok(Vec::new());
    };
    let Some(parsed) = symbols::load(project, path)? else {
        return Ok(Vec::new());
    };
    let resolver = adapter.resolver(&tracked);
    Ok(parsed
        .imports
        .iter()
        .filter(|i| resolver.resolve(path, &i.source) == Resolved::Unresolved)
        .map(|i| i.source.clone())
        .collect())
}

/// Tracked files only: what import resolvers may see and read. Records every
/// path asked about, so each file's dependencies are known.
struct TrackedFiles<'a> {
    project: &'a Project,
    files: &'a FileState,
    /// Paths looked at since the last `take_seen`.
    seen: RefCell<BTreeSet<String>>,
    /// Every path noted while recording, stored once and shared by the
    /// recordings and memo notes that hold it.
    interned: RefCell<HashSet<Rc<str>>>,
    /// Open recordings (see `Builder::noting`): each also gets every path.
    recorders: RefCell<Vec<HashSet<Rc<str>>>>,
    configs: RefCell<BTreeSet<String>>,
    /// File name → paths, and directory name → directory paths (sorted),
    /// built on first use: resolvers ask for them once per import.
    by_name: OnceCell<HashMap<String, Vec<String>>>,
    dirs_by_name: OnceCell<HashMap<String, Vec<String>>>,
}

impl TrackedFiles<'_> {
    fn note(&self, path: &str) {
        let mut seen = self.seen.borrow_mut();
        if !seen.contains(path) {
            seen.insert(path.to_string());
        }
        let mut recorders = self.recorders.borrow_mut();
        if recorders.iter().all(|r| r.contains(path)) {
            return;
        }
        let mut interned = self.interned.borrow_mut();
        let shared = match interned.get(path) {
            Some(p) => p.clone(),
            None => {
                let p: Rc<str> = Rc::from(path);
                interned.insert(p.clone());
                p
            }
        };
        for r in recorders.iter_mut() {
            if !r.contains(path) {
                r.insert(shared.clone());
            }
        }
    }

    fn take_seen(&self) -> BTreeSet<String> {
        self.seen.take()
    }
}

impl ProjectFiles for TrackedFiles<'_> {
    fn exists(&self, path: &str) -> bool {
        self.note(path);
        self.files.contains_key(path)
    }

    /// Resolvers only read configuration files, so every read is a config.
    fn read(&self, path: &str) -> Option<String> {
        if !self.exists(path) {
            return None;
        }
        self.configs.borrow_mut().insert(path.to_string());
        let full = self.project.root().join(path);
        // Tracked files are regular files; refuse one swapped for a symlink since.
        let meta = fs::symlink_metadata(&full).ok()?;
        if !meta.is_file() {
            return None;
        }
        fs::read_to_string(full).ok()
    }

    fn is_dir(&self, dir: &str) -> bool {
        let prefix = format!("{dir}/");
        self.files
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(p, _)| p.starts_with(&prefix))
    }

    fn named(&self, file_name: &str) -> Vec<String> {
        let by_name = self.by_name.get_or_init(|| {
            let mut map: HashMap<String, Vec<String>> = HashMap::new();
            for path in self.files.keys() {
                let name = path.rsplit('/').next().unwrap_or(path);
                map.entry(name.to_string()).or_default().push(path.clone());
            }
            map
        });
        by_name.get(file_name).cloned().unwrap_or_default()
    }

    fn dirs_named(&self, name: &str) -> Vec<String> {
        let dirs_by_name = self.dirs_by_name.get_or_init(|| {
            let mut sets: HashMap<String, BTreeSet<String>> = HashMap::new();
            for path in self.files.keys() {
                let mut end = 0;
                let comps: Vec<&str> = path.split('/').collect();
                for comp in &comps[..comps.len() - 1] {
                    end += comp.len();
                    sets.entry(comp.to_string()).or_default().insert(path[..end].to_string());
                    end += 1;
                }
            }
            sets.into_iter().map(|(k, v)| (k, v.into_iter().collect())).collect()
        });
        dirs_by_name.get(name).cloned().unwrap_or_default()
    }

    fn files_in(&self, dir: &str) -> Vec<String> {
        let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
        self.note(&dir_key(dir));
        self.files
            .range(prefix.clone()..)
            .take_while(|(p, _)| p.starts_with(&prefix))
            .filter(|(p, _)| !p[prefix.len()..].contains('/'))
            .map(|(p, _)| p.clone())
            .collect()
    }
}

/// The dependency key of a directory's listing (`src/a/`; `/` for the root).
pub fn dir_key(dir: &str) -> String {
    format!("{dir}/")
}

/// What a local name refers to after resolving imports.
enum Binding {
    Symbol(String, String),
    Namespace(String),
}

type Memo<T> = (T, Rc<[Rc<str>]>);
type Found = Option<(String, String)>;
type Names = Option<Rc<HashSet<String>>>;
type GlobIndex = HashMap<String, (String, String)>;

/// Glob lists longer than this are searched through `Builder::exporters`.
const GLOB_INDEX_MIN: usize = 8;

struct GlobSearch<'g> {
    position: HashMap<&'g str, usize>,
    reexporting: Vec<usize>,
}

/// The files whose every name is in scope for the file being built.
struct Globs<'g> {
    files: &'g [String],
    index: Option<&'g GlobIndex>,
    /// Long glob lists: each file's position, and the positions of those
    /// that re-export (searched in order, through `resolve_export`).
    search: Option<&'g GlobSearch<'g>>,
    /// C and C++ (`files` is the flattened include closure), whose methods
    /// may be defined out of line: each name to the position of the first
    /// file defining it, exported or not.
    defined: Option<&'g HashMap<String, usize>>,
    /// The file being built.
    path: &'g str,
}

struct Builder<'a> {
    tracked: &'a TrackedFiles<'a>,
    /// One resolver per adapter, by adapter name.
    resolvers: HashMap<&'static str, Box<dyn ImportResolver + 'a>>,
    /// Facts loaded so far (`None`: not a tracked file with an adapter, or not indexed).
    cache: RefCell<HashMap<String, Option<Rc<Parsed>>>>,
    /// Memoized resolver answers and export lookups, each with the paths it
    /// looked at: a hit records them again for the file being built.
    resolved: RefCell<HashMap<(String, String), Memo<Resolved>>>,
    exports: RefCell<HashMap<(String, String, usize), Memo<Found>>>,
    /// Per file with re-exports: every name it could export, through all of
    /// them (`None`: too many files to bother). Rules out misses quickly.
    exportable: RefCell<HashMap<String, Memo<Names>>>,
    /// Memos whose paths are already recorded for the file being built (by
    /// address of their note set): each is replayed once per file.
    replayed: RefCell<HashSet<usize>>,
    /// Exported name → the glob-imported files (without re-exports) that
    /// define it, filled as files first appear among a file's globs: one
    /// shared map instead of an index per glob list, as Java and C# files
    /// each import their own (their package, its imports' packages).
    exporters: RefCell<HashMap<String, Vec<String>>>,
    /// Files already entered in `exporters`, and whether each re-exports.
    exporter_files: RefCell<HashMap<String, bool>>,
    /// The first error from loading facts, reported after the run.
    load_error: RefCell<Option<anyhow::Error>>,
    /// (from, to) → imported names, in order of appearance
    imports: BTreeMap<(String, String), Vec<String>>,
    /// (from, to) → first line
    refs: BTreeMap<(String, String), usize>,
    /// (from, to) → every line with such a call, ascending
    calls: BTreeMap<(String, String), BTreeSet<usize>>,
    unresolved: usize,
}

impl<'a> Builder<'a> {
    /// The facts of a file to resolve, with its calls, which the cache
    /// doesn't keep (only the file being resolved needs them, and they were
    /// a third of the facts held): read again if already cached.
    fn target_facts(&self, file: &str) -> Option<(Rc<Parsed>, Vec<Call>)> {
        let cached = self.cache.borrow().get(file).cloned();
        match cached {
            Some(hit) => {
                let parsed = hit?;
                self.tracked.note(file);
                let calls = self.load(file)?.calls;
                Some((parsed, calls))
            }
            None => {
                self.tracked.note(file);
                let mut full = self.load(file);
                let calls = full.as_mut().map(|p| std::mem::take(&mut p.calls));
                let slim = full.map(Rc::new);
                self.cache.borrow_mut().insert(file.to_string(), slim.clone());
                Some((slim?, calls?))
            }
        }
    }

    /// The stored facts of `file`, without its calls, loaded on first use.
    /// Records the dependency.
    fn facts(&self, file: &str) -> Option<Rc<Parsed>> {
        self.tracked.note(file);
        if let Some(hit) = self.cache.borrow().get(file) {
            return hit.clone();
        }
        let loaded = self.load(file).map(|mut p| {
            p.calls = Vec::new();
            Rc::new(p)
        });
        self.cache.borrow_mut().insert(file.to_string(), loaded.clone());
        loaded
    }

    /// A tracked file's stored facts (`None`: no adapter, or not indexed).
    fn load(&self, file: &str) -> Option<Parsed> {
        if !(self.tracked.files.contains_key(file) && adapter_for(file).is_some()) {
            return None;
        }
        match symbols::load(self.tracked.project, file) {
            Ok(parsed) => parsed,
            Err(e) => {
                self.load_error.borrow_mut().get_or_insert(e);
                None
            }
        }
    }

    fn file(&mut self, path: &str, parsed: &Parsed, calls: &[Call]) {
        let mut bindings: HashMap<&str, Binding> = HashMap::new();
        // Modules whose every name is in scope (`use a::*`).
        let mut globs: Vec<String> = Vec::new();
        let mut in_globs: HashSet<String> = HashSet::new();
        // Files of multi-file modules in scope (a Java package): they get an
        // import edge only once a name of theirs is used.
        let mut lazy: BTreeSet<String> = BTreeSet::new();

        for (i, imp) in parsed.imports.iter().enumerate() {
            // Re-exporting names it also imports (Python's `__init__.py`)
            // adds nothing to this file's bindings or edges.
            if imp.reexport
                && parsed.imports[..i]
                    .iter()
                    .any(|o| !o.reexport && o.source == imp.source && o.names == imp.names)
            {
                continue;
            }
            let names: Vec<String> = imp.names.iter().map(|n| n.imported.clone()).collect();
            let target = match self.resolve(path, &imp.source) {
                Resolved::File(t) => t,
                Resolved::Files(files) => {
                    for n in &imp.names {
                        if n.imported == "*" && n.local == "*" {
                            for f in &files {
                                if f != path && in_globs.insert(f.clone()) {
                                    globs.push(f.clone());
                                    lazy.insert(f.clone());
                                }
                            }
                            continue;
                        }
                        let hit = files.iter().find_map(|f| self.resolve_export(f, &n.imported, 0));
                        if let Some((file, sym)) = hit {
                            self.refs
                                .entry((path.to_string(), symbol_id(&file, &sym)))
                                .or_insert(imp.line);
                            self.add_import(path, file.clone(), vec![n.imported.clone()]);
                            if !imp.reexport {
                                bindings.insert(&n.local, Binding::Symbol(file, sym));
                            }
                        }
                    }
                    continue;
                }
                Resolved::Package(p) => {
                    self.add_import(path, format!("pkg:{p}"), names);
                    continue;
                }
                Resolved::Unresolved => {
                    self.unresolved += 1;
                    continue;
                }
            };
            // Names that turn out to be modules (`use crate::graph::build`)
            // are imports of that module's file, not of `target`.
            let mut kept = Vec::new();
            for n in &imp.names {
                if n.imported == "*" {
                    kept.push(n.imported.clone());
                    if imp.reexport {
                    } else if n.local == "*" {
                        if in_globs.insert(target.clone()) {
                            globs.push(target.clone());
                        }
                    } else {
                        bindings.insert(&n.local, Binding::Namespace(target.clone()));
                    }
                    continue;
                }
                if let Some((file, sym)) = self.resolve_export(&target, &n.imported, 0) {
                    kept.push(n.imported.clone());
                    self.refs
                        .entry((path.to_string(), symbol_id(&file, &sym)))
                        .or_insert(imp.line);
                    if !imp.reexport {
                        bindings.insert(&n.local, Binding::Symbol(file, sym));
                    }
                    continue;
                }
                let mut segs: Vec<&str> = imp.source.split("::").collect();
                segs.push(&n.imported);
                match self.module(path, &segs) {
                    Some(module) => {
                        self.add_import(path, module.clone(), Vec::new());
                        if !imp.reexport {
                            bindings.insert(&n.local, Binding::Namespace(module));
                        }
                    }
                    None => kept.push(n.imported.clone()),
                }
            }
            if !kept.is_empty() || names.is_empty() {
                self.add_import(path, target, kept);
            }
        }

        let c_family = adapter_for(path).is_some_and(|a| a.name() == "c");
        // C and C++ headers re-export their includes, so the names in scope
        // are those of the whole include closure: flattened once per file,
        // rather than searched header by header for every name.
        let (globs, index, defined) = if c_family {
            let files = self.include_closure(&globs);
            let (index, defined) = self.flat_index(&files);
            (files, Some(index), Some(defined))
        } else {
            (globs, None, None)
        };
        let search = (index.is_none() && globs.len() > GLOB_INDEX_MIN).then(|| self.glob_search(&globs));
        let scope = Globs {
            files: &globs,
            index: index.as_ref(),
            search: search.as_ref(),
            defined: defined.as_ref(),
            path,
        };
        for call in calls {
            if let Some((file, sym)) = self.resolve_call(path, parsed, call, &bindings, &scope) {
                if lazy.contains(&file) {
                    let top = sym.split('.').next().unwrap_or(&sym).to_string();
                    self.add_import(path, file.clone(), vec![top]);
                }
                let from = call
                    .caller
                    .as_ref()
                    .map_or_else(|| path.to_string(), |c| symbol_id(path, c));
                self.calls
                    .entry((from, symbol_id(&file, &sym)))
                    .or_default()
                    .insert(call.line);
            }
        }
    }

    fn add_import(&mut self, from: &str, to: String, names: Vec<String>) {
        if to == from {
            return; // `use Kind::*` for an enum of this file
        }
        let entry = self.imports.entry((from.to_string(), to)).or_default();
        for n in names {
            if !entry.contains(&n) {
                entry.push(n);
            }
        }
    }

    fn resolve(&self, from: &str, specifier: &str) -> Resolved {
        let key = (from.to_string(), specifier.to_string());
        if let Some(hit) = self.replay(self.resolved.borrow().get(&key)) {
            return hit;
        }
        let memo = self.noting(|| {
            adapter_for(from)
                .and_then(|a| self.resolvers.get(a.name()))
                .map_or(Resolved::Unresolved, |r| r.resolve(from, specifier))
        });
        self.resolved.borrow_mut().insert(key, memo.clone());
        memo.0
    }

    /// Runs `f`, returning its result with the paths it looked at (which
    /// stay recorded for the file being built).
    fn noting<T>(&self, f: impl FnOnce() -> T) -> Memo<T> {
        self.tracked.recorders.borrow_mut().push(HashSet::new());
        // Inside, every memo replays in full: these notes must be complete.
        let replayed = self.replayed.take();
        let out = f();
        self.replayed.borrow_mut().extend(replayed);
        let notes = self.tracked.recorders.borrow_mut().pop().unwrap_or_default();
        (out, notes.into_iter().collect())
    }

    /// A memoized result, its paths recorded again.
    fn replay<T: Clone>(&self, memo: Option<&Memo<T>>) -> Option<T> {
        let (value, notes) = memo?;
        if self.replayed.borrow_mut().insert(Rc::as_ptr(notes).cast::<()>() as usize) {
            for n in notes.iter() {
                self.tracked.note(n);
            }
        }
        Some(value.clone())
    }

    /// The file of the module at `path`, for languages with module paths.
    fn module(&self, from: &str, path: &[&str]) -> Option<String> {
        adapter_for(from)
            .and_then(|a| self.resolvers.get(a.name()))
            .and_then(|r| r.module(from, path))
    }

    /// The symbol `name` exported by `file`, following local export aliases,
    /// imported bindings that are exported again, and re-exports.
    fn resolve_export(&self, file: &str, name: &str, depth: usize) -> Option<(String, String)> {
        let key = (file.to_string(), name.to_string(), depth);
        if let Some(hit) = self.replay(self.exports.borrow().get(&key)) {
            return hit;
        }
        if name != "default" && !self.may_export(file, name) {
            return None;
        }
        let memo = self.noting(|| self.resolve_export_in(file, name, depth, &mut HashSet::new()));
        self.exports.borrow_mut().insert(key, memo.clone());
        memo.0
    }

    /// A long glob list ready to search: each file's exported names entered
    /// in `exporters` (once per run), and every file noted, as a search
    /// through all of them would.
    fn glob_search<'g>(&self, files: &'g [String]) -> GlobSearch<'g> {
        let mut position = HashMap::with_capacity(files.len());
        let mut reexporting = Vec::new();
        for (i, g) in files.iter().enumerate() {
            position.entry(g.as_str()).or_insert(i);
            let Some(parsed) = self.facts(g) else {
                continue;
            };
            let known = self.exporter_files.borrow().get(g).copied();
            let reexports = match known {
                Some(r) => r,
                None => {
                    let r = parsed.imports.iter().any(|i| i.reexport);
                    if !r {
                        let mut exporters = self.exporters.borrow_mut();
                        for s in parsed.symbols.iter().filter(|s| s.exported) {
                            let files = exporters.entry(s.name.clone()).or_default();
                            if files.last() != Some(g) {
                                files.push(g.clone());
                            }
                        }
                    }
                    self.exporter_files.borrow_mut().insert(g.clone(), r);
                    r
                }
            };
            if reexports {
                reexporting.push(i);
            }
        }
        GlobSearch { position, reexporting }
    }

    /// `name` from a long glob list: the first file that has it, as a search
    /// in order would find.
    fn glob_lookup(&self, files: &[String], search: &GlobSearch, name: &str) -> Option<(String, String)> {
        let direct = self.exporters.borrow().get(name).and_then(|defs| {
            defs.iter().filter_map(|f| search.position.get(f.as_str()).copied()).min()
        });
        let before = direct.unwrap_or(usize::MAX);
        for &i in search.reexporting.iter().take_while(|&&i| i < before) {
            if let Some(hit) = self.resolve_export(&files[i], name, 0) {
                return Some(hit);
            }
        }
        direct.map(|i| (files[i].clone(), name.to_string()))
    }

    /// `globs` followed through every `* from` re-export, in the order a
    /// search for a name would visit them: each file, then (depth first)
    /// what it re-exports, at most `MAX_REEXPORT_DEPTH` deep, each file once.
    fn include_closure(&self, globs: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        let mut depth_of: HashMap<String, usize> = HashMap::new();
        let mut stack: Vec<(String, usize)> = globs.iter().rev().map(|g| (g.clone(), 0)).collect();
        while let Some((file, depth)) = stack.pop() {
            match depth_of.get(&file) {
                // Reached again no shallower: nothing new below it.
                Some(&d) if d <= depth => continue,
                Some(_) => {}
                None => out.push(file.clone()),
            }
            depth_of.insert(file.clone(), depth);
            if depth >= MAX_REEXPORT_DEPTH {
                continue;
            }
            let Some(parsed) = self.facts(&file) else {
                continue;
            };
            let mut nexts = Vec::new();
            for imp in parsed.imports.iter().filter(|i| i.reexport) {
                if !imp.names.iter().any(|n| n.imported == "*" && n.local == "*") {
                    continue;
                }
                match self.resolve(&file, &imp.source) {
                    Resolved::File(next) => nexts.push(next),
                    Resolved::Files(files) => nexts.extend(files),
                    _ => {}
                }
            }
            for next in nexts.into_iter().rev().filter(|n| *n != file) {
                stack.push((next, depth + 1));
            }
        }
        out
    }

    /// For a flattened include closure: each exported name to its first
    /// definition, and each name to the position of the first file that
    /// has a symbol by that name.
    fn flat_index(&self, files: &[String]) -> (GlobIndex, HashMap<String, usize>) {
        let mut index = GlobIndex::new();
        let mut defined: HashMap<String, usize> = HashMap::new();
        for (i, f) in files.iter().enumerate() {
            let Some(parsed) = self.facts(f) else {
                continue;
            };
            for s in parsed.symbols.iter() {
                if !defined.contains_key(&s.name) {
                    defined.insert(s.name.clone(), i);
                }
                if s.exported && !index.contains_key(&s.name) {
                    index.insert(s.name.clone(), (f.clone(), s.name.clone()));
                }
            }
        }
        (index, defined)
    }

    /// False if `file` can't export `name` however its re-exports resolve.
    fn may_export(&self, file: &str, name: &str) -> bool {
        let Some(parsed) = self.facts(file) else {
            return false;
        };
        if !parsed.imports.iter().any(|i| i.reexport) {
            return true; // the direct check is as cheap
        }
        let cached = self.replay(self.exportable.borrow().get(file));
        let names = match cached {
            Some(names) => names,
            None => {
                let memo = self.noting(|| self.exportable_names(file));
                self.exportable.borrow_mut().insert(file.to_string(), memo.clone());
                memo.0
            }
        };
        names.is_none_or(|n| n.contains(name))
    }

    /// Names `file` and the files it re-exports from (transitively) could
    /// export: their exported symbols, export aliases and re-exported names.
    fn exportable_names(&self, file: &str) -> Option<Rc<HashSet<String>>> {
        const MAX_FILES: usize = 2_000;
        let mut names = HashSet::new();
        let mut visited: HashSet<String> = HashSet::from([file.to_string()]);
        let mut queue = std::collections::VecDeque::from([(file.to_string(), 0)]);
        while let Some((f, depth)) = queue.pop_front() {
            let Some(parsed) = self.facts(&f) else {
                continue;
            };
            names.extend(parsed.symbols.iter().filter(|s| s.exported).map(|s| s.name.clone()));
            names.extend(parsed.export_aliases.iter().map(|a| a.exported.clone()));
            for imp in parsed.imports.iter().filter(|i| i.reexport) {
                names.extend(imp.names.iter().filter(|n| n.local != "*").map(|n| n.local.clone()));
                if depth >= MAX_REEXPORT_DEPTH {
                    continue;
                }
                let nexts = match self.resolve(&f, &imp.source) {
                    Resolved::File(next) => vec![next],
                    Resolved::Files(files) => files,
                    _ => continue,
                };
                for next in nexts {
                    if visited.insert(next.clone()) {
                        if visited.len() > MAX_FILES {
                            return None;
                        }
                        queue.push_back((next, depth + 1));
                    }
                }
            }
        }
        Some(Rc::new(names))
    }

    /// `resolve_export`, searching each `(file, name)` once: C headers that
    /// include each other re-export everything, and without this the search
    /// would walk every include path up to the depth limit.
    fn resolve_export_in(
        &self,
        file: &str,
        name: &str,
        depth: usize,
        seen: &mut HashSet<(String, String)>,
    ) -> Option<(String, String)> {
        if depth > MAX_REEXPORT_DEPTH || !seen.insert((file.to_string(), name.to_string())) {
            return None;
        }
        let parsed = self.facts(file)?;
        if name == "default" {
            let local = parsed.default_export.as_deref()?;
            return self.resolve_local(file, local, depth);
        }
        if parsed.symbols.iter().any(|s| s.name == name && s.exported) {
            return Some((file.to_string(), name.to_string()));
        }
        // `export { local as name }`
        for alias in parsed.export_aliases.iter().filter(|a| a.exported == name) {
            if let Some(hit) = self.resolve_local(file, &alias.local, depth) {
                return Some(hit);
            }
        }
        for imp in parsed.imports.iter().filter(|i| i.reexport) {
            let nexts = match self.resolve(file, &imp.source) {
                Resolved::File(next) => vec![next],
                // A header's matching source file (C).
                Resolved::Files(files) => files,
                _ => continue,
            };
            for next in nexts.iter().filter(|n| *n != file) {
                for n in &imp.names {
                    let hit = if n.imported == "*" && n.local == "*" {
                        self.resolve_export_in(next, name, depth + 1, seen) // export * from
                    } else if n.local == name && n.imported != "*" {
                        self.resolve_export_in(next, &n.imported, depth + 1, seen)
                    } else {
                        None
                    };
                    if hit.is_some() {
                        return hit;
                    }
                }
            }
        }
        None
    }

    /// What the module-level name `local` refers to in `file`: one of its own
    /// top-level symbols, or a name it imported (followed to the definition).
    fn resolve_local(&self, file: &str, local: &str, depth: usize) -> Option<(String, String)> {
        let parsed = self.facts(file)?;
        if parsed.symbols.iter().any(|s| s.name == local) {
            return Some((file.to_string(), local.to_string()));
        }
        for imp in parsed.imports.iter().filter(|i| !i.reexport) {
            let Some(n) = imp
                .names
                .iter()
                .find(|n| n.local == local && n.imported != "*")
            else {
                continue;
            };
            if let Resolved::File(next) = self.resolve(file, &imp.source) {
                return self.resolve_export(&next, &n.imported, depth + 1);
            }
        }
        None
    }

    fn resolve_call(
        &self,
        path: &str,
        parsed: &Parsed,
        call: &Call,
        bindings: &HashMap<&str, Binding>,
        globs: &Globs,
    ) -> Option<(String, String)> {
        // A name visible at module level: an imported binding, a local
        // top-level symbol, or a name from a glob import.
        let named = |name: &str| -> Option<(String, String)> {
            match bindings.get(name) {
                Some(Binding::Symbol(f, s)) => Some((f.clone(), s.clone())),
                Some(Binding::Namespace(_)) => None,
                None => parsed
                    .symbols
                    .iter()
                    .any(|s| s.name == name)
                    .then(|| (path.to_string(), name.to_string()))
                    .or_else(|| match (globs.index, globs.search) {
                        (Some(index), _) => index.get(name).cloned(),
                        (None, Some(search)) => self.glob_lookup(globs.files, search, name),
                        (None, None) => globs.files.iter().find_map(|g| self.resolve_export(g, name, 0)),
                    }),
            }
        };

        let expr = call.callee.strip_prefix("new ").unwrap_or(&call.callee);
        if expr.contains("::") {
            return self
                .resolve_path_call(path, expr, bindings, &named)
                .map(|hit| self.out_of_line(globs, hit));
        }
        let parts: Vec<&str> = expr.split('.').collect();
        match parts[..] {
            [name] => named(name).or_else(|| {
                // Inside a namespace (`tests.check` calling `helper()`), its own items.
                let (container, _) = call.caller.as_deref()?.rsplit_once('.')?;
                let target = format!("{container}.{name}");
                let is_ns = |n: &str, k| parsed.symbols.iter().any(|s| s.name == n && s.kind == k);
                (is_ns(container, Kind::Namespace)
                    && parsed.symbols.iter().any(|s| s.name == target))
                .then(|| (path.to_string(), target))
            }),
            ["this", member] => {
                // Same class as the caller (or a base class): `C.method`
                // calling `this.other()`.
                let (class, _) = call.caller.as_deref()?.split_once('.')?;
                self.find_member(path, class, member, 0).map(|hit| self.out_of_line(globs, hit))
            }
            [base, member] => match bindings.get(base) {
                // `const res = require('./response')` where that module does
                // `module.exports = res`: a member of the exported object.
                Some(Binding::Namespace(file)) => self.resolve_export(file, member, 0).or_else(|| {
                    let (f, obj) = self.resolve_export(file, "default", 0)?;
                    self.find_member(&f, &obj, member, 0)
                }),
                _ => {
                    // `Class.staticMethod()` on a local or imported class.
                    let (file, class) = named(base)?;
                    self.find_member(&file, &class, member, 0).map(|hit| self.out_of_line(globs, hit))
                }
            },
            ["this", field, method] => {
                // `this.users.find()`: through the declared type of `users`.
                let (class, _) = call.caller.as_deref()?.split_once('.')?;
                let member = format!("{class}.{field}");
                let ty = parsed.member_types.iter().find(|m| m.member == member)?;
                let (file, type_sym) = named(&ty.type_name)?;
                self.find_member(&file, &type_sym, method, 0).map(|hit| self.out_of_line(globs, hit))
            }
            _ => None,
        }
    }

    /// A member found in its class's file, or its definition elsewhere: C++
    /// defines methods out of line (`void Repo::save() {}` in `repo.cpp`),
    /// and the C adapter puts that source file among the globs ahead of its
    /// header. The first glob file defining the same `Class.member` wins.
    fn out_of_line(&self, globs: &Globs, hit: (String, String)) -> (String, String) {
        let (file, target) = &hit;
        let Some(defined) = globs.defined else {
            return hit;
        };
        // Defined in this very file: nothing nearer.
        if file == globs.path {
            return hit;
        }
        let at = globs.files.iter().position(|g| g == file);
        match defined.get(target) {
            Some(&i) if at.is_none_or(|at| i < at) => (globs.files[i].clone(), target.clone()),
            _ => hit,
        }
    }

    /// A `::` path call: `Type::new`, `module::f`, `crate::a::b::f`,
    /// `a::Type::method`. Tries the first segment as a name in scope, then
    /// the longest module prefix whose remainder is an item (and member).
    fn resolve_path_call(
        &self,
        path: &str,
        expr: &str,
        bindings: &HashMap<&str, Binding>,
        named: &dyn Fn(&str) -> Option<(String, String)>,
    ) -> Option<(String, String)> {
        let segs: Vec<&str> = expr.split("::").collect();
        let in_module = |file: &str, rest: &[&str]| match rest {
            [item] => self.resolve_export(file, item, 0),
            [ty, member] => self
                .resolve_export(file, ty, 0)
                .and_then(|(f, t)| self.find_member(&f, &t, member, 0)),
            _ => None,
        };
        // `Type.field::method`: through the field's declared type, which is
        // resolved in the scope of the file defining `Type`.
        if let [base, member] = segs[..]
            && let Some((ty, field)) = base.split_once('.')
        {
            let (file, ty) = named(ty)?;
            let parsed = self.facts(&file)?;
            let field_member = format!("{ty}.{field}");
            let field_ty = parsed
                .member_types
                .iter()
                .find(|m| m.member == field_member)?;
            let (tfile, tsym) = self.resolve_local(&file, &field_ty.type_name, 0)?;
            return self.find_member(&tfile, &tsym, member, 0);
        }
        if let [base, member] = segs[..] {
            let hit = match bindings.get(base) {
                Some(Binding::Namespace(file)) => in_module(file, &[member]),
                _ => named(base).and_then(|(file, ty)| self.find_member(&file, &ty, member, 0)),
            };
            if hit.is_some() {
                return hit;
            }
        }
        for k in (1..segs.len()).rev() {
            let rest = &segs[k..];
            if rest.len() > 2 {
                break;
            }
            let module = match bindings.get(segs[0]) {
                Some(Binding::Namespace(file)) if k == 1 => Some(file.clone()),
                // `db::chats::f` with `db` a module in scope: its submodules.
                Some(Binding::Namespace(file)) => {
                    let mut sub = vec!["self"];
                    sub.extend(&segs[1..k]);
                    self.module(file, &sub)
                }
                _ => self.module(path, &segs[..k]),
            };
            if let Some(hit) = module.and_then(|file| in_module(&file, rest)) {
                return Some(hit);
            }
        }
        None
    }

    /// `class.member` defined in `file`, or inherited: the class's `extends`
    /// base is resolved from `file`'s scope (local or imported) and searched
    /// the same way, up to `MAX_REEXPORT_DEPTH` levels.
    fn find_member(
        &self,
        file: &str,
        class: &str,
        member: &str,
        depth: usize,
    ) -> Option<(String, String)> {
        let parsed = self.facts(file)?;
        let target = format!("{class}.{member}");
        if parsed.symbols.iter().any(|s| s.name == target) {
            return Some((file.to_string(), target));
        }
        if depth >= MAX_REEXPORT_DEPTH {
            return None;
        }
        let sig = &parsed.symbols.iter().find(|s| s.name == class)?.signature;
        // A C# `partial class` split across files (`JsonReader.cs`,
        // `JsonReader.Async.cs`): its other parts, looked for beside it.
        if sig.split_whitespace().any(|w| w == "partial") {
            let dir = file.rfind('/').map_or("", |i| &file[..i]);
            for other in self.tracked.files_in(dir).iter().filter(|f| *f != file) {
                if self.facts(other).is_some_and(|p| {
                    p.symbols.iter().any(|s| s.name == target) && p.symbols.iter().any(|s| s.name == class)
                }) {
                    return Some((other.clone(), target));
                }
            }
        }
        let base = base_class(sig)?;
        let (base_file, base_class) = self.resolve_local(file, base, 0)?;
        self.find_member(&base_file, &base_class, member, depth + 1)
    }

    fn into_edges(self) -> Vec<Edge> {
        let mut edges = Vec::with_capacity(self.imports.len() + self.refs.len() + self.calls.len());
        let edge = |kind, (from, to): (String, String), confidence, detail| Edge {
            kind,
            from,
            to,
            confidence,
            detail,
        };
        for (k, names) in self.imports {
            edges.push(edge(
                EdgeKind::Import,
                k,
                Confidence::Confirmed,
                names.join(","),
            ));
        }
        for (k, line) in self.refs {
            edges.push(edge(
                EdgeKind::Ref,
                k,
                Confidence::Confirmed,
                line.to_string(),
            ));
        }
        for (k, lines) in self.calls {
            // Every call line, comma-separated: the first is the one shown in
            // caller lists, all of them make up the edit map (`--sites`).
            let lines: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
            edges.push(edge(
                EdgeKind::Call,
                k,
                Confidence::Inferred,
                lines.join(","),
            ));
        }
        edges
    }
}

/// The class a class signature extends: `Base` in
/// `@Dec() class Foo<T extends X> extends Base<A, B> implements I`, or the
/// first base in Python's `class Foo(Base, metaclass=M)`.
/// Generic parameters (which may use `extends` too) are skipped. `None` for a
/// non-class or a class without a simple named base (`extends mixin(A)`).
pub fn base_class(sig: &str) -> Option<&str> {
    let after_class = &sig[sig.find("class ")? + "class ".len()..];
    let name_end = after_class
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(after_class.len());
    let mut rest = after_class[name_end..].trim_start();
    if let Some(args) = rest.strip_prefix('(') {
        let args = args.trim_start();
        let end = args
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(args.len());
        let next = args[end..].trim_start().chars().next();
        return (end > 0 && matches!(next, Some(',') | Some(')'))).then_some(&args[..end]);
    }
    if rest.starts_with('<') {
        let mut depth = 0usize;
        let close = rest.char_indices().find_map(|(i, c)| {
            match c {
                '<' => depth += 1,
                '>' => depth = depth.saturating_sub(1),
                _ => {}
            }
            (depth == 0).then_some(i)
        })?;
        rest = rest[close + 1..].trim_start();
    }
    let base = rest.strip_prefix("extends ")?.trim_start();
    let end = base
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(base.len());
    let name = &base[..end];
    // `extends Foo.Bar` / `extends mixin(A)`: not a plain local name.
    let next = base[end..].chars().next();
    (!name.is_empty() && !matches!(next, Some('.') | Some('('))).then_some(name)
}
