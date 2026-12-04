//! Incremental indexing: hash files, diff against the last run, and re-parse
//! only what changed.

use crate::graph;
use crate::lang::adapter_for;
use crate::project::Project;
use crate::state::{self, Change, FileState};
use crate::symbols;
use crate::walk::walk;
use anyhow::{Context, Result};
use std::fs;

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
    let current = state::scan(project, &found.files, &previous)?;
    let changes = state::diff(&previous, &current);
    Ok(Scan {
        current,
        previous,
        changes,
        warnings: found.warnings,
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
    for path in to_parse {
        let Some(adapter) = adapter_for(path) else {
            continue;
        };
        let source =
            fs::read(project.root().join(path)).with_context(|| format!("cannot read {path}"))?;
        let parsed = adapter
            .parse(path, &source)
            .with_context(|| format!("{} failed on {path}", adapter.name()))?;
        if !parsed.error_lines.is_empty() {
            report
                .warnings
                .push(syntax_warning(path, &parsed.error_lines));
        }
        symbols::save(project, path, &parsed)?;
        report.parsed += 1;
        report.symbols += parsed.symbols.len();
    }

    // Only files affected by the changes are re-resolved (see `graph::update`).
    if full || !scan.changes.is_empty() || !graph::is_built(project)? {
        let stats = graph::update(project, &scan.current, &scan.changes, full)?;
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
