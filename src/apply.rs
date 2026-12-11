//! `caldec apply`: many small line edits in one call (Cal lite).
//!
//! A batch is one edit per line, addressed by the line numbers the agent was
//! just shown (`caldec query --sites`, a file view, a Read):
//!
//! ```text
//! src/a.ts:12 const x = load(id, opts);    replace line 12
//! src/a.ts:12+ log(x);                      insert after line 12
//! src/a.ts:7-                               delete line 7
//! ```
//!
//! Every line number refers to the file as it was before the batch, so the
//! order of edits doesn't matter. Text without leading whitespace keeps the
//! indentation of the line it replaces (or follows). Nothing is written
//! unless every edit is valid: the file is tracked, unchanged since Caldec
//! last indexed it (so the line numbers the agent saw are still right), the
//! lines exist, no line is edited twice, and the result parses with no more
//! syntax errors than before.

use crate::index;
use crate::lang::adapter_for;
use crate::project::Project;
use crate::state;
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::fmt::Write;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Change {
    Replace(String),
    InsertAfter(String),
    Delete,
}

#[derive(Debug, Clone)]
struct Op {
    file: String,
    line: usize,
    change: Change,
    /// Line of the batch it came from, for error messages.
    at: usize,
}

fn parse_batch(text: &str) -> Result<Vec<Op>> {
    let mut ops = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let at = i + 1;
        if raw.trim().is_empty() {
            continue;
        }
        let (head, rest) = match raw.split_once(' ') {
            Some((h, r)) => (h, Some(r)),
            None => (raw.trim_end(), None),
        };
        let Some((file, pos)) = head.rsplit_once(':') else {
            bail!("batch line {at}: expected `path:N text`, `path:N+ text` or `path:N-`, got {raw:?}");
        };
        let (num, change) = if let Some(n) = pos.strip_suffix('+') {
            (n, Change::InsertAfter(rest.unwrap_or("").to_string()))
        } else if let Some(n) = pos.strip_suffix('-') {
            if rest.is_some_and(|r| !r.trim().is_empty()) {
                bail!("batch line {at}: a delete (`{head}`) takes no text");
            }
            (n, Change::Delete)
        } else {
            (pos, Change::Replace(rest.unwrap_or("").to_string()))
        };
        let line: usize = num
            .parse()
            .with_context(|| format!("batch line {at}: {num:?} is not a line number"))?;
        if line == 0 && !matches!(change, Change::InsertAfter(_)) {
            bail!("batch line {at}: lines start at 1 (`path:0+` inserts at the top)");
        }
        if file.is_empty() {
            bail!("batch line {at}: missing path");
        }
        ops.push(Op {
            file: file.to_string(),
            line,
            change,
            at,
        });
    }
    if ops.is_empty() {
        bail!("empty batch: nothing to apply");
    }
    Ok(ops)
}

fn indent_of(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

/// The text for a new line: as given, or with `like`'s indentation when the
/// text has none of its own.
fn with_indent(text: &str, like: &str) -> String {
    if text.is_empty() || text.starts_with([' ', '\t']) {
        text.to_string()
    } else {
        format!("{}{text}", indent_of(like))
    }
}

/// Apply `ops` (all for one file) to `source`. Line numbers refer to `source`.
fn apply_to(file: &str, source: &str, ops: &[&Op]) -> Result<String> {
    let lines: Vec<&str> = source.split_inclusive('\n').collect();
    let newline = if source.contains("\r\n") { "\r\n" } else { "\n" };
    let mut edits: BTreeMap<usize, Vec<&Op>> = BTreeMap::new();
    for op in ops {
        if op.line > lines.len() {
            bail!(
                "batch line {}: {file} has {} lines, no line {}",
                op.at,
                lines.len(),
                op.line
            );
        }
        edits.entry(op.line).or_default().push(op);
    }
    for (line, list) in &edits {
        let own = list
            .iter()
            .filter(|o| !matches!(o.change, Change::InsertAfter(_)))
            .count();
        if own > 1 {
            bail!("{file}:{line} is replaced or deleted more than once in the batch");
        }
    }
    let body = |l: &str| l.trim_end_matches(['\n', '\r']).to_string();
    let mut out = String::with_capacity(source.len());
    let mut push = |out: &mut String, text: &str| {
        out.push_str(text);
        out.push_str(newline);
    };
    let inserts = |out: &mut String, n: usize, like: &str, push: &mut dyn FnMut(&mut String, &str)| {
        for op in edits.get(&n).into_iter().flatten() {
            if let Change::InsertAfter(t) = &op.change {
                push(out, &with_indent(t, like));
            }
        }
    };
    let first = lines.first().map(|l| body(l)).unwrap_or_default();
    inserts(&mut out, 0, &first, &mut push);
    for (i, raw) in lines.iter().enumerate() {
        let n = i + 1;
        let original = body(raw);
        let own = edits
            .get(&n)
            .into_iter()
            .flatten()
            .find(|o| !matches!(o.change, Change::InsertAfter(_)));
        match own.map(|o| &o.change) {
            Some(Change::Delete) => {}
            Some(Change::Replace(t)) => push(&mut out, &with_indent(t, &original)),
            _ => {
                // Unchanged: keep it byte for byte (a last line may lack a newline).
                out.push_str(raw);
                if !raw.ends_with('\n') && edits.get(&n).is_some_and(|l| !l.is_empty()) {
                    out.push_str(newline);
                }
            }
        }
        inserts(&mut out, n, &original, &mut push);
    }
    if !source.ends_with('\n') && out.ends_with(newline) && !source.is_empty() {
        // Keep a missing final newline missing.
        out.truncate(out.len() - newline.len());
    }
    Ok(out)
}

/// Apply a batch. Returns the report printed to the agent.
pub fn run(project: &Project, batch: &str) -> Result<String> {
    let ops = parse_batch(batch)?;
    let tracked = state::load(project)?;
    let mut by_file: BTreeMap<&str, Vec<&Op>> = BTreeMap::new();
    for op in &ops {
        by_file.entry(op.file.as_str()).or_default().push(op);
    }
    let mut results: Vec<(&str, String)> = Vec::new();
    for (file, file_ops) in &by_file {
        let Some(record) = tracked.get(*file) else {
            bail!(
                "{file}: not a file Caldec tracks (paths are relative to the project root, as `caldec query` prints them; create new files with your editor)"
            );
        };
        let bytes = project
            .read_source(file)?
            .with_context(|| format!("{file}: no such file"))?;
        if blake3::hash(&bytes).to_hex().as_str() != record.hash {
            bail!(
                "{file} changed since Caldec last read it, so its line numbers may be stale: \
                 run `caldec query --sites <Name>` or `caldec query {file}` again, then apply"
            );
        }
        let source = String::from_utf8(bytes).with_context(|| format!("{file}: not UTF-8"))?;
        let new = apply_to(file, &source, file_ops)?;
        if let Some(adapter) = adapter_for(file) {
            let before = adapter.parse(file, source.as_bytes())?.error_lines.len();
            let after = adapter.parse(file, new.as_bytes())?;
            if after.error_lines.len() > before {
                // Error positions can cover the whole file; the edits are what to check.
                let edits: Vec<String> = file_ops
                    .iter()
                    .map(|o| match o.change {
                        Change::Replace(_) => o.line.to_string(),
                        Change::InsertAfter(_) => format!("{}+", o.line),
                        Change::Delete => format!("{}-", o.line),
                    })
                    .collect();
                bail!(
                    "{file}: the result doesn't parse (unbalanced brackets or a cut statement?); \
                     nothing was written. Check this file's edits: {}",
                    edits.join(", ")
                );
            }
        }
        results.push((file, new));
    }
    for (file, new) in &results {
        project.write_source(file, new.as_bytes())?;
    }
    // Bring the index up to date, so a follow-up batch or query sees the change.
    index::run(project)?;
    let shifted = ops.iter().any(|o| !matches!(o.change, Change::Replace(_)));
    let mut out = String::new();
    let _ = write!(
        out,
        "applied {} in {}:",
        plural(ops.len(), "edit"),
        plural(results.len(), "file")
    );
    for (file, list) in &by_file {
        let _ = write!(out, " {file} ({})", list.len());
    }
    out.push('\n');
    if shifted {
        out.push_str("lines were inserted or deleted: query again for current line numbers\n");
    }
    Ok(out)
}

/// `caldec rename <Name> <new>`: rename a symbol at every site `--sites`
/// lists, in one call. Each listed line has the name replaced as a whole
/// word; nothing else changes. Same checks as a batch (parse, tracked files).
pub fn rename(project: &Project, query: &str, new: &str) -> Result<String> {
    if new.is_empty()
        || !new.chars().all(|c| c.is_alphanumeric() || c == '_')
        || new.starts_with(|c: char| c.is_ascii_digit())
    {
        bail!("{new:?} is not a plain identifier");
    }
    index::run(project)?;
    let ix = crate::query::Index::load(project)?;
    let (file, s) = crate::query::one_symbol(&ix, query)?;
    let sites = crate::query::sites(project, &ix, file, s);
    let old = sites.short;
    if old == new {
        bail!("{query} is already called {new}");
    }
    let renamed = match s.name.rsplit_once('.') {
        Some((container, _)) => format!("{container}.{new}"),
        None => new.to_string(),
    };
    if crate::query::one_symbol(&ix, &format!("{file}#{renamed}")).is_ok() {
        bail!("{file} already has a symbol named {new}: pick another name");
    }
    let mut results: Vec<(&str, String, usize)> = Vec::new();
    for (f, lines) in &sites.lines {
        let Some(text) = sites.texts.get(f) else { continue };
        let source = String::from_utf8(project.read_source(f)?.unwrap_or_default())
            .with_context(|| format!("{f}: not UTF-8"))?;
        let mut out = String::with_capacity(source.len());
        let mut changed = 0;
        for (i, raw) in source.split_inclusive('\n').enumerate() {
            if let Some(what) = lines.get(&(i + 1))
                && text.get(i).is_some()
            {
                // With a shared name the other lines stay as they are, so in
                // `let scan = scan(p)` the variable must keep its name too.
                // Likewise in `fn scan() { state::scan() }`.
                let which = match *what {
                    "call" if !sites.unique => Which::Called,
                    "def" if !sites.unique => Which::First,
                    _ => Which::All,
                };
                let new_line = replace_word(raw, old, new, which);
                if new_line != raw {
                    changed += 1;
                }
                out.push_str(&new_line);
            } else {
                out.push_str(raw);
            }
        }
        if changed == 0 {
            continue;
        }
        if let Some(adapter) = adapter_for(f) {
            let before = adapter.parse(f, source.as_bytes())?.error_lines.len();
            if adapter.parse(f, out.as_bytes())?.error_lines.len() > before {
                bail!("{f}: renaming breaks its syntax; nothing was written");
            }
        }
        results.push((f, out, changed));
    }
    if results.is_empty() {
        bail!("found no lines naming {old} to change");
    }
    for (f, out, _) in &results {
        project.write_source(f, out.as_bytes())?;
    }
    index::run(project)?;
    let total: usize = results.iter().map(|r| r.2).sum();
    let mut msg = format!(
        "renamed {old} → {new} on {} in {}:",
        plural(total, "line"),
        plural(results.len(), "file")
    );
    for (f, _, n) in &results {
        let _ = write!(msg, " {f} ({n})");
    }
    msg.push('\n');
    if !sites.unique {
        let _ = writeln!(
            msg,
            "only its definition, imports and calls: other symbols are also named {old}, so uses that aren't calls (passed as a value, in a type) were left alone"
        );
    }
    let _ = writeln!(
        msg,
        "not covered: files Caldec doesn't index (docs, config, other languages)"
    );
    Ok(msg)
}

/// Which uses of a name on a line to rename.
#[derive(Clone, Copy, PartialEq)]
enum Which {
    All,
    /// The definition's own name.
    First,
    /// Those being called, if any is, else all: a call can continue on the
    /// next line, where the name alone doesn't show it.
    Called,
}

/// `line` with whole-word `old` replaced by `new`.
fn replace_word(line: &str, old: &str, new: &str, which: Which) -> String {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut words: Vec<usize> = line
        .match_indices(old)
        .map(|(i, _)| i)
        .filter(|&i| {
            !line[..i].ends_with(is_word) && !line[i + old.len()..].starts_with(is_word)
        })
        .collect();
    let called = |&i: &usize| {
        let after = &line[i + old.len()..];
        line[..i].ends_with(['<', '@'])
            || after.trim_start().starts_with('(')
            || ["<", "::<", "?.(", "!(", "`"].iter().any(|c| after.starts_with(c))
    };
    match which {
        Which::First => words.truncate(1),
        Which::Called if words.iter().any(called) => words.retain(called),
        _ => {}
    }
    let mut out = String::with_capacity(line.len());
    let mut from = 0;
    for i in words {
        out.push_str(&line[from..i]);
        out.push_str(new);
        from = i + old.len();
    }
    out.push_str(&line[from..]);
    out
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(src: &str, batch: &str) -> Result<String> {
        let ops = parse_batch(batch)?;
        let refs: Vec<&Op> = ops.iter().collect();
        apply_to("f", src, &refs)
    }

    #[test]
    fn replace_insert_delete_against_the_original_lines() {
        let src = "a\n    b\n    c\nd\n";
        let out = apply(src, "f:2 B\nf:3-\nf:1+ a2\nf:4+     e\n").unwrap();
        assert_eq!(out, "a\na2\n    B\nd\n    e\n");
    }

    #[test]
    fn insert_at_top_and_missing_final_newline_kept() {
        assert_eq!(apply("x\ny", "f:0+ top\nf:2 Y").unwrap(), "top\nx\nY");
    }

    #[test]
    fn crlf_is_kept() {
        assert_eq!(apply("a\r\nb\r\n", "f:1 A").unwrap(), "A\r\nb\r\n");
    }

    #[test]
    fn whole_words_only() {
        assert_eq!(replace_word("go(); gone; x.go; _go", "go", "run", Which::All), "run(); gone; x.run; _go");
    }

    #[test]
    fn calls_only_leaves_a_variable_of_the_same_name() {
        let r = |line| replace_word(line, "go", "run", Which::Called);
        assert_eq!(r("let go = m::go(go.x)?;"), "let go = m::run(go.x)?;");
        assert_eq!(r("let go = go::<u8>();"), "let go = run::<u8>();");
        assert_eq!(r("const go = api.go?.(1);"), "const go = api.run?.(1);");
        // The call continues on the next line: nothing here looks called.
        assert_eq!(r("  x.go"), "  x.run");
    }

    #[test]
    fn bad_batches_are_refused() {
        assert!(apply("a\n", "f:2 x").is_err());
        assert!(apply("a\n", "f:1 x\nf:1-").is_err());
        assert!(apply("a\n", "nonsense").is_err());
        assert!(apply("a\n", "f:1- text").is_err());
        assert!(apply("a\n", "").is_err());
    }
}
