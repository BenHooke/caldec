//! Import resolution for TypeScript: relative paths, tsconfig `baseUrl` and
//! `paths` (following `extends`), workspace packages (a tracked
//! `package.json` with a `name`, resolved to its source), and packages.
//!
//! Only tracked project files are ever read or returned (via
//! [`ProjectFiles`]), so resolution can't leave the project, enter a nested
//! project, or read a tsconfig outside the root.

use crate::lang::{ImportResolver, ProjectFiles, Resolved};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

const CONFIG_NAME: &str = "tsconfig.json";
/// `extends` chains longer than this are cut off (and warned about).
const MAX_EXTENDS_DEPTH: usize = 8;

pub(super) struct TsResolver<'a> {
    files: &'a dyn ProjectFiles,
    /// Directory → effective config of the nearest tsconfig.json at or above it.
    by_dir: RefCell<HashMap<String, Option<Rc<Config>>>>,
    /// tsconfig path → its effective config (own options over inherited ones).
    by_file: RefCell<HashMap<String, Option<Rc<Config>>>>,
    warnings: RefCell<Vec<String>>,
    /// Workspace package name → its directory and package.json, loaded on first use.
    workspace: RefCell<Option<Rc<HashMap<String, WorkspacePackage>>>>,
}

#[derive(Debug)]
struct WorkspacePackage {
    dir: String,
    manifest: Value,
}

/// Directories compiled output usually goes to; their files map back to `src/`.
const BUILD_DIRS: &[&str] = &["dist", "build", "lib", "out", "esm", "cjs"];

/// The parts of a tsconfig that affect module resolution.
#[derive(Debug, Default, Clone)]
struct Config {
    /// Project-relative directory that `baseUrl` points to.
    base_url: Option<String>,
    /// `paths`: pattern → target patterns, as written.
    paths: Vec<(String, Vec<String>)>,
    /// Directory of the config that defined `paths` (targets are relative to
    /// it when there is no `baseUrl`).
    paths_dir: String,
}

impl<'a> TsResolver<'a> {
    pub(super) fn new(files: &'a dyn ProjectFiles) -> Self {
        TsResolver {
            files,
            by_dir: RefCell::default(),
            by_file: RefCell::default(),
            warnings: RefCell::default(),
            workspace: RefCell::default(),
        }
    }

    /// Every tracked package.json with a `name`. A name claimed by two
    /// packages is left out (which one an import means depends on installs).
    fn workspace(&self) -> Rc<HashMap<String, WorkspacePackage>> {
        if let Some(w) = self.workspace.borrow().as_ref() {
            return w.clone();
        }
        let mut found: HashMap<String, Option<WorkspacePackage>> = HashMap::new();
        for path in self.files.named("package.json") {
            let Some(manifest) = self
                .files
                .read(&path)
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            else {
                continue;
            };
            let Some(name) = manifest
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
            else {
                continue;
            };
            let pkg = WorkspacePackage {
                dir: parent(&path).to_string(),
                manifest,
            };
            found
                .entry(name)
                .and_modify(|e| *e = None)
                .or_insert(Some(pkg));
        }
        let map: HashMap<_, _> = found
            .into_iter()
            .filter_map(|(n, p)| Some((n, p?)))
            .collect();
        let map = Rc::new(map);
        *self.workspace.borrow_mut() = Some(map.clone());
        map
    }

    /// `spec` (`twenty-shared/utils`) as a source file of a workspace package.
    fn resolve_workspace(&self, spec: &str, pkg_name: &str) -> Option<String> {
        let workspace = self.workspace();
        let pkg = workspace.get(pkg_name)?;
        let sub = spec[pkg_name.len()..].trim_start_matches('/');
        let key = if sub.is_empty() {
            ".".to_string()
        } else {
            format!("./{sub}")
        };
        let mut targets = Vec::new();
        match pkg.manifest.get("exports") {
            Some(Value::String(t)) if sub.is_empty() => targets.push(t.clone()),
            Some(Value::Object(map)) if map.keys().all(|k| k.starts_with('.')) => {
                if let Some(entry) = map.get(&key) {
                    leaves(entry, &mut targets);
                } else {
                    // `"./*": "./dist/*.js"`
                    for (pattern, entry) in map {
                        let Some((pre, post)) = pattern.split_once('*') else {
                            continue;
                        };
                        let Some(capture) =
                            key.strip_prefix(pre).and_then(|r| r.strip_suffix(post))
                        else {
                            continue;
                        };
                        let mut found = Vec::new();
                        leaves(entry, &mut found);
                        targets.extend(found.into_iter().map(|t| t.replace('*', capture)));
                    }
                }
            }
            Some(Value::Object(_)) if sub.is_empty() => {
                leaves(&pkg.manifest["exports"], &mut targets)
            }
            _ => {}
        }
        if sub.is_empty() {
            for field in ["source", "types", "typings", "module", "main"] {
                if let Some(t) = pkg.manifest.get(field).and_then(Value::as_str) {
                    targets.push(t.to_string());
                }
            }
        }
        let in_pkg = |rel: &str| normalize(&pkg.dir, rel);
        // As written (a source file), then mapped from build output to src/.
        let direct = targets
            .iter()
            .filter_map(|t| in_pkg(t))
            .find_map(|p| self.first_existing(&p));
        direct
            .or_else(|| {
                targets
                    .iter()
                    .filter_map(|t| source_of(t))
                    .filter_map(|t| in_pkg(&t))
                    .find_map(|p| self.first_existing(&p))
            })
            .or_else(|| {
                let sub = if sub.is_empty() { "index" } else { sub };
                ["src", "."]
                    .iter()
                    .filter_map(|d| in_pkg(&format!("{d}/{sub}")))
                    .find_map(|p| self.first_existing(&p))
            })
    }

    /// The first tracked file `base` may refer to.
    fn first_existing(&self, base: &str) -> Option<String> {
        candidates(base).into_iter().find(|c| self.files.exists(c))
    }

    /// The effective config for files in `dir`: the nearest tsconfig.json at
    /// or above it, within the project.
    fn config_for(&self, dir: &str) -> Option<Rc<Config>> {
        if let Some(hit) = self.by_dir.borrow().get(dir) {
            return hit.clone();
        }
        let here = join(dir, CONFIG_NAME);
        // A JavaScript project's jsconfig.json takes the same options.
        let js = join(dir, "jsconfig.json");
        let found = if self.files.exists(&here) {
            self.load(&here, 0)
        } else if self.files.exists(&js) {
            self.load(&js, 0)
        } else if dir.is_empty() {
            None
        } else {
            self.config_for(parent(dir))
        };
        self.by_dir
            .borrow_mut()
            .insert(dir.to_string(), found.clone());
        found
    }

    fn load(&self, path: &str, depth: usize) -> Option<Rc<Config>> {
        if let Some(hit) = self.by_file.borrow().get(path) {
            return hit.clone();
        }
        let loaded = self.load_uncached(path, depth).map(Rc::new);
        self.by_file
            .borrow_mut()
            .insert(path.to_string(), loaded.clone());
        loaded
    }

    fn load_uncached(&self, path: &str, depth: usize) -> Option<Config> {
        if depth > MAX_EXTENDS_DEPTH {
            self.warn(format!(
                "{path}: `extends` chain too long or circular, stopped here"
            ));
            return None;
        }
        let text = self.files.read(path)?;
        let json: Value = match serde_json::from_str(&strip_jsonc(&text)) {
            Ok(v) => v,
            Err(e) => {
                self.warn(format!(
                    "{path}: not valid JSON ({e}), its path aliases are ignored"
                ));
                return None;
            }
        };
        let dir = parent(path);

        // Inherited options first; later `extends` entries override earlier ones.
        let mut config = Config::default();
        let extends: Vec<&str> = match json.get("extends") {
            Some(Value::String(s)) => vec![s],
            Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        for ext in extends {
            // Package configs (`@tsconfig/node20`) live in node_modules: not tracked.
            let Some(ext_path) = self.extends_path(dir, ext) else {
                continue;
            };
            if let Some(inherited) = self.load(&ext_path, depth + 1) {
                config.overlay(&inherited);
            }
        }

        let opts = json.get("compilerOptions");
        let mut own = Config::default();
        if let Some(base) = opts.and_then(|o| o.get("baseUrl")).and_then(Value::as_str) {
            own.base_url = normalize(dir, base);
            if own.base_url.is_none() {
                self.warn(format!(
                    "{path}: baseUrl points outside the project, ignored"
                ));
            }
        }
        if let Some(paths) = opts.and_then(|o| o.get("paths")).and_then(Value::as_object) {
            own.paths = paths
                .iter()
                .map(|(pattern, targets)| {
                    let targets = match targets {
                        Value::Array(a) => a
                            .iter()
                            .filter_map(|t| t.as_str().map(str::to_string))
                            .collect(),
                        _ => vec![],
                    };
                    (pattern.clone(), targets)
                })
                .collect();
            own.paths_dir = dir.to_string();
        }
        config.overlay(&own);
        Some(config)
    }

    /// Path of a relative `extends` target, if it is a tracked file.
    fn extends_path(&self, dir: &str, ext: &str) -> Option<String> {
        if !is_relative(ext) {
            return None;
        }
        let path = normalize(dir, ext)?;
        if self.files.exists(&path) {
            return Some(path);
        }
        let with_json = format!("{path}.json");
        self.files.exists(&with_json).then_some(with_json)
    }

    fn warn(&self, message: String) {
        let mut warnings = self.warnings.borrow_mut();
        if !warnings.contains(&message) {
            warnings.push(message);
        }
    }
}

impl ImportResolver for TsResolver<'_> {
    fn resolve(&self, from: &str, specifier: &str) -> Resolved {
        if is_relative(specifier) {
            let Some(base) = normalize(parent(from), specifier) else {
                return Resolved::Unresolved; // climbs above the project root
            };
            return self
                .first_existing(&base)
                .map_or(Resolved::Unresolved, Resolved::File);
        }
        if let Some(config) = self.config_for(parent(from))
            && let Some(file) = config.resolve(specifier, |base| self.first_existing(base))
        {
            return Resolved::File(file);
        }
        match package_name(specifier) {
            Some(pkg) => match self.resolve_workspace(specifier, &pkg) {
                Some(file) => Resolved::File(file),
                None => Resolved::Package(pkg),
            },
            None => Resolved::Unresolved, // unmatched aliases (`@/x`, `~/x`, `#x`), absolute paths
        }
    }

    fn warnings(&self) -> Vec<String> {
        self.warnings.borrow().clone()
    }
}

impl Config {
    /// Options set in `other` replace ours (`paths` as a whole, like tsc).
    fn overlay(&mut self, other: &Config) {
        if other.base_url.is_some() {
            self.base_url = other.base_url.clone();
        }
        if !other.paths.is_empty() {
            self.paths = other.paths.clone();
            self.paths_dir = other.paths_dir.clone();
        }
    }

    /// Resolve a non-relative specifier through `paths`, then `baseUrl`.
    /// `None` means "not a project file": the caller falls back to packages.
    fn resolve(&self, spec: &str, find: impl Fn(&str) -> Option<String>) -> Option<String> {
        if let Some((capture, targets)) = self.match_paths(spec) {
            let base = self.base_url.as_deref().unwrap_or(&self.paths_dir);
            for target in targets {
                if target.starts_with('/') {
                    continue; // absolute targets point outside the project
                }
                let substituted = target.replacen('*', capture, 1);
                if let Some(file) = normalize(base, &substituted).and_then(|p| find(&p)) {
                    return Some(file);
                }
            }
        }
        let base = self.base_url.as_deref()?;
        normalize(base, spec).and_then(|p| find(&p))
    }

    /// The `paths` entry for `spec`: an exact pattern if there is one, else
    /// the wildcard pattern with the longest prefix (tsc's rule). Returns the
    /// text matched by `*` and the targets.
    fn match_paths<'s>(&'s self, spec: &'s str) -> Option<(&'s str, &'s [String])> {
        if let Some((_, targets)) = self
            .paths
            .iter()
            .find(|(p, _)| !p.contains('*') && p == spec)
        {
            return Some(("", targets));
        }
        let mut best: Option<(usize, &str, &[String])> = None;
        for (pattern, targets) in &self.paths {
            let Some((prefix, suffix)) = pattern.split_once('*') else {
                continue;
            };
            if spec.len() >= prefix.len() + suffix.len()
                && spec.starts_with(prefix)
                && spec.ends_with(suffix)
                && best.is_none_or(|(len, _, _)| prefix.len() > len)
            {
                let capture = &spec[prefix.len()..spec.len() - suffix.len()];
                best = Some((prefix.len(), capture, targets));
            }
        }
        best.map(|(_, capture, targets)| (capture, targets))
    }
}

/// The string targets in an `exports` entry, preferring `source` and `types`
/// conditions (closest to the source), then the rest in order.
fn leaves(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| leaves(x, out)),
        Value::Object(map) => {
            for k in ["source", "types", "typings"] {
                if let Some(x) = map.get(k) {
                    leaves(x, out);
                }
            }
            for (k, x) in map {
                if !matches!(k.as_str(), "source" | "types" | "typings") {
                    leaves(x, out);
                }
            }
        }
        _ => {}
    }
}

/// Where a build output path's source probably is: `./dist/utils/index.d.ts`
/// → `src/utils/index`. `None` if it isn't under a build directory.
fn source_of(target: &str) -> Option<String> {
    let t = target.trim_start_matches("./");
    let (dir, rest) = t.split_once('/')?;
    if !BUILD_DIRS.contains(&dir) {
        return None;
    }
    let mut rest = rest;
    for ext in [".d.ts", ".d.mts", ".d.cts", ".mjs", ".cjs", ".js", ".jsx"] {
        if let Some(stem) = rest.strip_suffix(ext) {
            rest = stem;
            break;
        }
    }
    Some(format!("src/{rest}"))
}

pub(super) fn is_relative(spec: &str) -> bool {
    spec == "." || spec == ".." || spec.starts_with("./") || spec.starts_with("../")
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

/// Join `spec` onto `dir` and resolve `.`/`..`. `None` if it climbs above the root.
pub(super) fn normalize(dir: &str, spec: &str) -> Option<String> {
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

/// Files an import of `base` may refer to, in TypeScript's order of preference.
fn candidates(base: &str) -> Vec<String> {
    let mut out = Vec::new();
    if !base.is_empty() {
        out.push(base.to_string());
        // ESM-style imports name the compiled file: `./x.js` means `./x.ts`.
        for (js, ts) in [
            (".js", &[".ts", ".tsx"][..]),
            (".jsx", &[".tsx"]),
            (".mjs", &[".mts"]),
            (".cjs", &[".cts"]),
        ] {
            if let Some(stem) = base.strip_suffix(js) {
                out.extend(ts.iter().map(|ext| format!("{stem}{ext}")));
            }
        }
        out.extend(
            [".ts", ".tsx", ".d.ts", ".js", ".jsx", ".mjs", ".cjs"]
                .iter()
                .map(|ext| format!("{base}{ext}")),
        );
    }
    out.extend(
        ["index.ts", "index.tsx", "index.d.ts", "index.js", "index.jsx", "index.mjs"]
            .iter()
            .map(|f| join(base, f)),
    );
    out
}

/// `react` → `react`, `react-dom/client` → `react-dom`, `@nestjs/common/x` →
/// `@nestjs/common`, `node:fs` → `node:fs`. `None` for aliases and paths.
fn package_name(spec: &str) -> Option<String> {
    if spec.is_empty() || spec.starts_with(['/', '#', '~', '.']) {
        return None;
    }
    let mut parts = spec.split('/');
    let first = parts.next()?;
    if let Some(scope) = first.strip_prefix('@') {
        let name = parts.next().filter(|n| !n.is_empty())?;
        if scope.is_empty() {
            return None; // `@/components/x` is a path alias, not a scoped package
        }
        return Some(format!("{first}/{name}"));
    }
    Some(first.to_string())
}

/// tsconfig files are JSONC: strip comments and trailing commas so a plain
/// JSON parser accepts them. String contents are left untouched.
pub(super) fn strip_jsonc(text: &str) -> String {
    let chars: Vec<char> = text.trim_start_matches('\u{feff}').chars().collect();

    // Pass 1: comments.
    let mut no_comments = String::with_capacity(chars.len());
    let mut i = 0;
    let mut in_string = false;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if in_string {
            no_comments.push(c);
            if c == '\\' {
                if let Some(n) = next {
                    no_comments.push(n);
                }
                i += 2;
                continue;
            }
            in_string = c != '"';
            i += 1;
            continue;
        }
        match (c, next) {
            ('"', _) => {
                in_string = true;
                no_comments.push(c);
                i += 1;
            }
            ('/', Some('/')) => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            ('/', Some('*')) => {
                i += 2;
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i += 2;
                no_comments.push(' ');
            }
            _ => {
                no_comments.push(c);
                i += 1;
            }
        }
    }

    // Pass 2: trailing commas (a comma followed only by whitespace, then `}` or `]`).
    let chars: Vec<char> = no_comments.chars().collect();
    let mut out = String::with_capacity(chars.len());
    let mut in_string = false;
    let mut escaped = false;
    for (i, &c) in chars.iter().enumerate() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
        }
        if c == ',' {
            let next = chars[i + 1..].iter().find(|n| !n.is_whitespace());
            if matches!(next, Some('}') | Some(']')) {
                continue;
            }
        }
        out.push(c);
    }
    out
}
