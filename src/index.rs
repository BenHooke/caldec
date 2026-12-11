//! Incremental indexing: hash files, diff against the last run, and re-parse
//! only what changed.

use crate::graph;
use crate::lang::adapter_for;
use crate::project::Project;
use crate::state::{self, Change, FileState};
use crate::symbols;
use crate::walk::walk;
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct Scan {
    pub current: FileState,
    pub previous: FileState,
    pub changes: Vec<Change>,
    pub warnings: Vec<String>,
}

/// Compare the project on disk with the last index. Writes nothing.
pub fn scan(project: &Project) -> Result<Scan> {
    let found = walk(project);
    let previous = state::load(project)?;
    let (current, unreadable) = state::scan(project, &found.files, &previous)?;
    let changes = state::diff(&previous, &current);
    Ok(Scan {
        current,
        previous,
        changes,
        warnings: [found.warnings, unreadable].concat(),
    })
}

#[derive(Debug, Default)]
pub struct Report {
    pub files: usize,
    pub changed: usize,
    /// Files whose symbols were (re)extracted this run.
    pub parsed: usize,
    /// Symbols found in the parsed files.
    pub symbols: usize,
    /// True if the index format changed and everything was re-parsed.
    pub full: bool,
    /// Set when the graph was rebuilt (only happens when something changed).
    pub graph: Option<graph::Stats>,
    pub warnings: Vec<String>,
}

/// Bring the index up to date.
///
/// Order matters for crash safety: symbol files are written first and the
/// file state last, so an interrupted run is simply redone next time.
pub fn run(project: &Project) -> Result<Report> {
    project.ensure_ignored()?;
    let scan = scan(project)?;
    let full = !symbols::is_current(project)?;

    let (to_remove, to_parse): (Vec<&str>, Vec<&str>) = if full {
        (
            scan.previous.keys().map(String::as_str).collect(),
            scan.current.keys().map(String::as_str).collect(),
        )
    } else {
        let mut remove = Vec::new();
        let mut parse = Vec::new();
        for change in &scan.changes {
            match change {
                Change::Added(p) | Change::Modified(p) => parse.push(p.as_str()),
                Change::Deleted(p) => remove.push(p.as_str()),
                Change::Renamed { from, to } => {
                    remove.push(from.as_str());
                    parse.push(to.as_str());
                }
            }
        }
        (remove, parse)
    };

    let mut report = Report {
        files: scan.current.len(),
        changed: scan.changes.len(),
        full,
        warnings: scan.warnings,
        ..Report::default()
    };

    for path in to_remove {
        if adapter_for(path).is_some() {
            symbols::remove(project, path)?;
        }
    }
    // Modified files whose interface didn't change: their dependents keep
    // their resolution (see `Parsed::interface`).
    let mut quiet: HashSet<&str> = HashSet::new();
    let modified: HashSet<&str> = scan
        .changes
        .iter()
        .filter_map(|c| match c {
            Change::Modified(p) => Some(p.as_str()),
            _ => None,
        })
        .collect();
    // Parsing is most of a cold index, and files parse independently.
    for (path, parsed) in to_parse
        .iter()
        .zip(parse_all(project, &to_parse, full, &modified)?)
    {
        let Some(parsed) = parsed else { continue };
        if let Some(lines) = parsed.error_lines {
            report.warnings.push(syntax_warning(path, &lines));
        }
        if parsed.quiet {
            quiet.insert(path);
        }
        report.parsed += 1;
        report.symbols += parsed.symbols;
    }

    // Only files affected by the changes are re-resolved (see `graph::update`).
    if full || !scan.changes.is_empty() || !graph::is_built(project)? {
        let stats = graph::update(project, &scan.current, &scan.changes, &quiet, full)?;
        report.warnings.extend(stats.warnings.iter().cloned());
        report.graph = Some(stats);
    }
    if full {
        symbols::mark_current(project)?;
    }
    // A run with nothing to record writes nothing, so concurrent read-only
    // queries (e.g. several agents) never race on the state file.
    let timestamps_changed = scan.current.iter().any(|(p, r)| {
        scan.previous
            .get(p)
            .is_some_and(|old| old.mtime_ns != r.mtime_ns)
    });
    if full
        || report.graph.is_some()
        || timestamps_changed
        || !project.exists_internal(state::STATE_FILE)?
    {
        state::save(project, &scan.current)?;
    }
    Ok(report)
}

/// What parsing one file left to report; its facts are already saved.
struct ParsedFile {
    symbols: usize,
    error_lines: Option<Vec<usize>>,
    /// Modified, with the same interface as before (see `Parsed::interface`).
    quiet: bool,
}

/// Parse and save `paths` on all cores; `None` for files no adapter handles.
/// Results are in `paths` order.
fn parse_all(
    project: &Project,
    paths: &[&str],
    full: bool,
    modified: &HashSet<&str>,
) -> Result<Vec<Option<ParsedFile>>> {
    let one = |path: &str| -> Result<Option<ParsedFile>> {
        let Some(adapter) = adapter_for(path) else {
            return Ok(None);
        };
        let source =
            fs::read(project.root().join(path)).with_context(|| format!("cannot read {path}"))?;
        let parsed = adapter
            .parse(path, &source)
            .with_context(|| format!("{} failed on {path}", adapter.name()))?;
        let quiet = !full
            && modified.contains(path)
            && symbols::load(project, path)?
                .is_some_and(|old| old.interface() == parsed.interface());
        symbols::save(project, path, &parsed)?;
        Ok(Some(ParsedFile {
            symbols: parsed.symbols.len(),
            error_lines: (!parsed.error_lines.is_empty()).then(|| parsed.error_lines.clone()),
            quiet,
        }))
    };
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(16)
        .min(paths.len().max(1));
    if threads <= 1 {
        return paths.iter().map(|p| one(p)).collect();
    }
    // Workers take the next file from a shared counter, so one slow file
    // doesn't hold up a whole chunk.
    let next = AtomicUsize::new(0);
    let mut results: Vec<(usize, Result<Option<ParsedFile>>)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut out = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(path) = paths.get(i) else { break };
                        out.push((i, one(path)));
                    }
                    out
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().expect("parser thread panicked"))
            .collect()
    });
    results.sort_by_key(|(i, _)| *i);
    results.into_iter().map(|(_, r)| r).collect()
}

/// Lists at most this many error lines in a syntax warning.
const MAX_ERROR_LINES: usize = 5;

/// `src/a.ts: syntax errors at lines 3, 9 (+2 more), symbols may be incomplete`
fn syntax_warning(path: &str, lines: &[usize]) -> String {
    let shown: Vec<String> = lines
        .iter()
        .take(MAX_ERROR_LINES)
        .map(usize::to_string)
        .collect();
    let more = lines.len().saturating_sub(MAX_ERROR_LINES);
    let more = if more > 0 {
        format!(" (+{more} more)")
    } else {
        String::new()
    };
    let noun = if lines.len() == 1 { "line" } else { "lines" };
    format!(
        "{path}: syntax errors at {noun} {}{more}, symbols may be incomplete",
        shown.join(", ")
    )
}
