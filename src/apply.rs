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
    /// Lines `line..=end` become these lines (none: deleted).
    Replace(Vec<String>),
    /// These lines go after `line` (0: at the top).
    InsertAfter(Vec<String>),
}

#[derive(Debug, Clone)]
struct Op {
    file: String,
    line: usize,
    /// Last line replaced; `line` for one line.
    end: usize,
    change: Change,
    /// Line of the batch it came from, for error messages.
    at: usize,
}

/// `path:N text`, `path:N+ text`, `path:N-` or `path:N-M [text]`: the path,
/// first line, last line, the kind and the text on the head line.
fn parse_head<'a>(raw: &'a str, is_file: &dyn Fn(&str) -> bool) -> Option<(&'a str, usize, usize, char, Option<&'a str>)> {
    let (head, rest) = match raw.split_once(' ') {
        Some((h, r)) => (h, Some(r)),
        None => (raw.trim_end(), None),
    };
    let (file, pos) = head.rsplit_once(':')?;
    if file.is_empty() || !is_file(file) {
        return None;
    }
    if let Some(n) = pos.strip_suffix('+') {
        return Some((file, n.parse().ok()?, 0, '+', rest));
    }
    if let Some(n) = pos.strip_suffix('-') {
        let n = n.parse().ok()?;
        return Some((file, n, n, '-', rest));
    }
    if let Some((a, b)) = pos.split_once('-') {
        return Some((file, a.parse().ok()?, b.parse().ok()?, '=', rest));
    }
    let n = pos.parse().ok()?;
    Some((file, n, n, '=', rest))
}

/// A batch: heads, each optionally followed by more lines of its text (any
/// line that isn't a head, blank lines included; blank lines before the next
/// head are dropped).
fn parse_batch(text: &str, is_file: &dyn Fn(&str) -> bool) -> Result<Vec<Op>> {
    let mut ops: Vec<Op> = Vec::new();
    // The last head had no text: its block starts on the next line.
    let mut bare = false;
    for (i, raw) in text.lines().enumerate() {
        let at = i + 1;
        // Shaped like a head, but not a file Caldec tracks: a mistyped path,
        // never code to insert.
        if parse_head(raw, is_file).is_none()
            && let Some((file, ..)) = parse_head(raw, &|f: &str| f.contains('.') && !f.contains(char::is_whitespace))
        {
            bail!(
                "{file}: not a file Caldec tracks (paths are relative to the project root, as `caldec query` prints them; create new files with your editor)"
            );
        }
        let Some((file, line, end, kind, rest)) = parse_head(raw, is_file) else {
            match ops.last_mut() {
                Some(op) => {
                    let (Change::Replace(t) | Change::InsertAfter(t)) = &mut op.change;
                    if std::mem::take(&mut bare) {
                        t.clear();
                    }
                    t.push(raw.to_string());
                }
                None if raw.trim().is_empty() => {}
                None => bail!(
                    "batch line {at}: expected `path:N text`, `path:N+ text`, `path:N-` or `path:N-M`, \
                     with a path Caldec tracks, got {raw:?}"
                ),
            }
            continue;
        };
        let first: Vec<String> = rest.map(|r| vec![r.to_string()]).unwrap_or_default();
        let change = match kind {
            '+' => Change::InsertAfter(if first.is_empty() { vec![String::new()] } else { first }),
            '-' => {
                if rest.is_some_and(|r| !r.trim().is_empty()) {
                    bail!("batch line {at}: a delete (`{file}:{line}-`) takes no text");
                }
                Change::Replace(Vec::new())
            }
            _ if end != line => Change::Replace(first),
            _ => Change::Replace(if first.is_empty() { vec![String::new()] } else { first }),
        };
        if line == 0 && !matches!(change, Change::InsertAfter(_)) {
            bail!("batch line {at}: lines start at 1 (`path:0+` inserts at the top)");
        }
        if end < line && kind != '+' {
            bail!("batch line {at}: {line}-{end} runs backwards");
        }
        bare = rest.is_none_or(str::is_empty) && kind != '-';
        ops.push(Op { file: file.to_string(), line, end, change, at });
    }
    for op in &mut ops {
        let (Change::Replace(t) | Change::InsertAfter(t)) = &mut op.change;
        // Blank lines between one edit and the next head separate them.
        while t.len() > 1 && t.last().is_some_and(|l| l.trim().is_empty()) {
            t.pop();
        }
    }
    if ops.is_empty() {
        bail!("empty batch: nothing to apply");
    }
    Ok(ops)
}

fn indent_of(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

/// The new lines: as given, or, when the first has no indentation of its
/// own, all shifted by `like`'s (keeping their indentation relative to it).
fn with_indent(text: &[String], like: &str) -> Vec<String> {
    let shift = match text.iter().find(|t| !t.trim().is_empty()) {
        Some(f) if !f.starts_with([' ', '\t']) => indent_of(like),
        _ => "",
    };
    text.iter().map(|t| if t.is_empty() { String::new() } else { format!("{shift}{t}") }).collect()
}

/// Apply `ops` (all for one file) to `source`. Line numbers refer to
/// `source`. Also returns the new line ranges that changed, to show.
fn apply_to(file: &str, source: &str, ops: &[&Op]) -> Result<(String, Spans)> {
    let lines: Vec<&str> = source.split_inclusive('\n').collect();
    let newline = if source.contains("\r\n") { "\r\n" } else { "\n" };
    let mut replaced: BTreeMap<usize, &Op> = BTreeMap::new();
    let mut inserts: BTreeMap<usize, Vec<&Op>> = BTreeMap::new();
    for op in ops {
        let last = if matches!(op.change, Change::InsertAfter(_)) { op.line } else { op.end };
        if last > lines.len() {
            bail!("batch line {}: {file} has {} lines, no line {last}", op.at, lines.len());
        }
        match op.change {
            Change::InsertAfter(_) => inserts.entry(op.line).or_default().push(op),
            Change::Replace(_) => {
                for n in op.line..=op.end {
                    if replaced.insert(n, op).is_some() {
                        bail!("{file}:{n} is replaced or deleted more than once in the batch");
                    }
                }
            }
        }
    }
    let body = |l: &str| l.trim_end_matches(['\n', '\r']).to_string();
    let mut out = String::with_capacity(source.len());
    let mut at = 0usize; // lines written so far
    let mut changed: Vec<(usize, usize)> = Vec::new();
    let emit = |out: &mut String, at: &mut usize, changed: &mut Vec<(usize, usize)>, text: Vec<String>| {
        if text.is_empty() {
            return;
        }
        let from = *at + 1;
        for t in text {
            out.push_str(&t);
            out.push_str(newline);
            *at += 1;
        }
        match changed.last_mut() {
            Some(r) if r.1 + 1 >= from => r.1 = *at,
            _ => changed.push((from, *at)),
        }
    };
    let first = lines.first().map(|l| body(l)).unwrap_or_default();
    for op in inserts.get(&0).into_iter().flatten() {
        if let Change::InsertAfter(t) = &op.change {
            emit(&mut out, &mut at, &mut changed, with_indent(t, &first));
        }
    }
    for (i, raw) in lines.iter().enumerate() {
        let n = i + 1;
        let original = body(raw);
        match replaced.get(&n) {
            Some(op) if op.line == n => {
                if let Change::Replace(t) = &op.change {
                    if t.is_empty() {
                        // Deleted: mark the spot.
                        match changed.last_mut() {
                            Some(r) if r.1 >= at => {}
                            _ => changed.push((at + 1, at)),
                        }
                    }
                    emit(&mut out, &mut at, &mut changed, with_indent(t, &original));
                }
            }
            Some(_) => {}
            None => {
                // Unchanged: keep it byte for byte (a last line may lack a newline).
                out.push_str(raw);
                if !raw.ends_with('\n') && inserts.contains_key(&n) {
                    out.push_str(newline);
                }
                at += 1;
            }
        }
        let anchor = if replaced.contains_key(&n) { lines.get(n.saturating_sub(1)).map(|l| body(l)).unwrap_or_default() } else { original };
        for op in inserts.get(&n).into_iter().flatten() {
            if let Change::InsertAfter(t) = &op.change {
                emit(&mut out, &mut at, &mut changed, with_indent(t, &anchor));
            }
        }
    }
    if !source.ends_with('\n') && out.ends_with(newline) && !source.is_empty() {
        // Keep a missing final newline missing.
        out.truncate(out.len() - newline.len());
    }
    Ok((out, changed))
}

/// New line ranges that an edit changed.
type Spans = Vec<(usize, usize)>;

/// Lines of the edited stretches shown back, at most.
const ECHO_MAX: usize = 80;

/// Apply a batch. Returns the report printed to the agent.
pub fn run(project: &Project, batch: &str) -> Result<String> {
    let tracked = state::load(project)?;
    let ops = parse_batch(batch, &|f| tracked.contains_key(f))?;
    let mut by_file: BTreeMap<&str, Vec<&Op>> = BTreeMap::new();
    for op in &ops {
        by_file.entry(op.file.as_str()).or_default().push(op);
    }
    let mut results: Vec<(&str, String, Spans)> = Vec::new();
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
        let (new, changed) = apply_to(file, &source, file_ops)?;
        if let Some(adapter) = adapter_for(file) {
            let before = adapter.parse(file, source.as_bytes())?.error_lines.len();
            let after = adapter.parse(file, new.as_bytes())?;
            if after.error_lines.len() > before {
                // Error positions can cover the whole file; the edits are what to check.
                let edits: Vec<String> = file_ops
                    .iter()
                    .map(|o| match &o.change {
                        Change::InsertAfter(_) => format!("{}+", o.line),
                        Change::Replace(t) if t.is_empty() => format!("{}-", o.line),
                        Change::Replace(_) if o.end != o.line => format!("{}-{}", o.line, o.end),
                        Change::Replace(_) => o.line.to_string(),
                    })
                    .collect();
                bail!(
                    "{file}: the result doesn't parse (unbalanced brackets or a cut statement?); \
                     nothing was written. Check this file's edits: {}",
                    edits.join(", ")
                );
            }
        }
        results.push((file, new, changed));
    }
    for (file, new, _) in &results {
        project.write_source(file, new.as_bytes())?;
    }
    // Bring the index up to date, so a follow-up batch or query sees the change.
    index::run(project)?;
    let shifted = ops.iter().any(|o| match &o.change {
        Change::InsertAfter(_) => true,
        Change::Replace(t) => t.len() != o.end - o.line + 1,
    });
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
    // The edited stretches as they are now, with their new numbers: no need
    // to read the file again to check, and the next batch can use them.
    let mut shown = 0;
    for (file, new, changed) in &results {
        let lines: Vec<&str> = new.lines().collect();
        let _ = writeln!(out, "== {file}");
        for &(a, b) in changed {
            if b < a {
                let _ = writeln!(out, "(deleted before line {a})");
                continue;
            }
            for n in a..=b {
                if shown >= ECHO_MAX {
                    break;
                }
                let _ = writeln!(out, "{n} {}", lines.get(n - 1).copied().unwrap_or(""));
                shown += 1;
            }
        }
    }
    if shown >= ECHO_MAX {
        out.push_str("(more edited lines not shown)\n");
    }
    if shifted {
        out.push_str("lines moved: the numbers above are current, earlier listings are not\n");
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
        let ops = parse_batch(batch, &|f| f == "f")?;
        let refs: Vec<&Op> = ops.iter().collect();
        apply_to("f", src, &refs).map(|(t, _)| t)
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
