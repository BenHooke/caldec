//! `caldec query <word>`, when the word isn't a symbol's name: the source a
//! change to that topic needs, in one answer.
//!
//! Agents start a change by grepping a word and then reading whole files, or
//! wide slices, around the matches; about half of that is neighbouring code.
//! The index knows where each definition starts and ends, so this returns
//! just the definitions that are named after the word or mention it.

use crate::lang::{Kind, Symbol};
use crate::project::Project;
use crate::query::Index;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

/// Source shown, in bytes, before the rest is listed as one-line pointers.
pub const BUDGET: usize = 7000;
/// A definition named after the word is shown whole up to this many lines.
const NAMED_MAX: usize = 60;
/// One that only mentions it, up to this many; a longer one is cut to the
/// lines around each mention.
const MENTION_MAX: usize = 25;
const AROUND: usize = 2;
/// A block a mention opens (a match arm, an `if`) is shown up to this far.
const BLOCK_MAX: usize = 20;
/// Files listed without their source.
const POINTERS_MAX: usize = 12;

/// Part of a file to show: one definition, or lines outside any.
struct Piece<'a> {
    file: &'a str,
    /// The definition's name; empty for lines outside any.
    name: &'a str,
    lines: BTreeSet<usize>,
    /// 4 a type named after the word, 3 another definition named after it,
    /// 2 mentions it, 1 outside any definition.
    score: u8,
}

pub struct Gathered {
    pub text: String,
    /// All matching source is in it; none was left out for size.
    pub complete: bool,
}

/// What mentions `word`, ignoring case, in the files under `dir` (empty for
/// the whole project). `None` if nothing does.
pub fn run(project: &Project, ix: &Index, word: &str, dir: &str, budget: usize) -> Option<Gathered> {
    let words = [word.trim().to_lowercase()];
    if words[0].is_empty() {
        return None;
    }
    let dir = dir.trim_end_matches('/');
    let within = |f: &str| {
        dir.is_empty() || f == dir || f.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
    };
    let files: Vec<&str> = ix.tracked().filter(|f| within(f)).collect();
    let texts = matching(project, &files, &words);
    if texts.is_empty() {
        return None;
    }

    let mut pieces: Vec<Piece> = Vec::new();
    // Tests and files Caldec doesn't index: how many lines match.
    let mut tests: BTreeMap<&str, usize> = BTreeMap::new();
    let mut other: BTreeMap<&str, usize> = BTreeMap::new();
    for (&file, lines) in &texts {
        let hits = hit_lines(lines, &words);
        match ix.facts.get(file) {
            None => drop(other.insert(file, hits.len())),
            Some(_) if is_test(file) => drop(tests.insert(file, hits.len())),
            Some(parsed) => pieces.extend(pieces_of(file, &parsed.symbols, lines, &hits, &words)),
        }
    }
    let size = |p: &Piece| -> usize { p.lines.iter().map(|n| texts[p.file][n - 1].len() + 1).sum() };
    // Best first; among equals the small ones, so more of them fit.
    pieces.sort_by_key(|p| (std::cmp::Reverse(p.score), size(p), p.file));

    let mut shown: BTreeMap<&str, BTreeSet<usize>> = BTreeMap::new();
    // Agents pipe two of three answers through `head`: what's named after the
    // word comes first, so that is what they see.
    let mut best: BTreeMap<&str, u8> = BTreeMap::new();
    let mut rest: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut used = 0;
    for p in &pieces {
        let size = size(p);
        if used + size <= budget {
            used += size;
            shown.entry(p.file).or_default().extend(&p.lines);
            let b = best.entry(p.file).or_default();
            *b = p.score.max(*b);
        } else {
            let first = p.lines.first().copied().unwrap_or(0);
            rest.entry(p.file).or_default().push(match p.name {
                "" => first.to_string(),
                name => format!("{name}:{first}"),
            });
        }
    }

    let complete = rest.is_empty();
    let mut out = String::new();
    let mut files: Vec<(&&str, &BTreeSet<usize>)> = shown.iter().collect();
    files.sort_by_key(|(f, _)| (std::cmp::Reverse(best[**f]), **f));
    for (file, lines) in files {
        let text = &texts[file];
        let _ = writeln!(out, "== {file}");
        for (from, to) in ranges(lines, text) {
            let _ = writeln!(out, "@ {from}-{to}");
            for l in &text[from - 1..to] {
                let _ = writeln!(out, "{l}");
            }
        }
    }
    let source = out.len();
    let list = |out: &mut String, label: &str, items: Vec<String>| {
        if !items.is_empty() {
            let cut = items.len().saturating_sub(POINTERS_MAX);
            let _ = write!(out, "{label}: {}", items[..items.len() - cut].join(", "));
            out.push_str(&if cut > 0 { format!(" +{cut} more\n") } else { "\n".into() });
        }
    };
    list(
        &mut out,
        "not shown (over the size limit; add a directory to narrow it)",
        rest.iter().map(|(f, v)| format!("{f} {}", v.join(" "))).collect(),
    );
    let counted = |m: BTreeMap<&str, usize>| -> Vec<String> {
        m.into_iter().map(|(f, n)| format!("{f} ({n})")).collect()
    };
    list(&mut out, "tests with matching lines", counted(tests));
    list(&mut out, "other files with matching lines", counted(other));
    if out.len() > source {
        out.insert_str(source, "--\n");
    }
    Some(Gathered { text: out, complete })
}

/// The files that mention a word, with their lines. Read on all cores.
fn matching<'a>(project: &Project, files: &[&'a str], words: &[String]) -> BTreeMap<&'a str, Vec<String>> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
    let chunk = files.len().div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        let workers: Vec<_> = files
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    let read = |f: &&'a str| {
                        let source = project.read_source(f).ok()??;
                        let text = String::from_utf8(source).ok()?;
                        let lower = text.to_lowercase();
                        words
                            .iter()
                            .any(|w| lower.contains(w.as_str()))
                            .then(|| (*f, text.lines().map(str::to_string).collect()))
                    };
                    part.iter().filter_map(read).collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().expect("gather thread panicked"))
            .collect()
    })
}

fn hit_lines(lines: &[String], words: &[String]) -> Vec<usize> {
    let hit = |l: &str| {
        let l = l.to_lowercase();
        words.iter().any(|w| l.contains(w.as_str()))
    };
    (1..=lines.len()).filter(|&n| hit(&lines[n - 1])).collect()
}

fn pieces_of<'a>(
    file: &'a str,
    symbols: &'a [Symbol],
    text: &[String],
    hits: &[usize],
    words: &[String],
) -> Vec<Piece<'a>> {
    let len = |s: &Symbol| s.lines.1 + 1 - s.lines.0;
    let named = |s: &Symbol| {
        let short = s.name.rsplit('.').next().unwrap_or(&s.name).to_lowercase();
        words.iter().any(|w| short.contains(w.as_str()))
    };
    // A field or a constant is only worth showing as part of what holds it.
    let holds = |s: &&Symbol| !matches!(s.kind, Kind::Field | Kind::Variable) || len(s) > 1;
    let mut by_def: BTreeMap<(usize, usize), Piece> = BTreeMap::new();
    let mut loose = BTreeSet::new();
    let prose = prose(file, text);
    for &n in hits {
        let around = |s: &&Symbol| s.lines.0 <= n && n <= s.lines.1;
        let defs = || symbols.iter().filter(holds).filter(around);
        // The widest definition named after the word that fits, else the innermost.
        let def = defs()
            .filter(|s| named(s) && len(s) <= NAMED_MAX)
            .max_by_key(|s| len(s))
            .or_else(|| defs().min_by_key(|s| len(s)));
        let Some(s) = def else {
            if !is_import(&text[n - 1]) && !prose.contains(&n) {
                loose.insert(n);
            }
            continue;
        };
        let whole = len(s) <= if named(s) { NAMED_MAX } else { MENTION_MAX };
        let piece = by_def.entry(s.lines).or_insert_with(|| Piece {
            file,
            name: &s.name,
            lines: BTreeSet::new(),
            score: match s.kind {
                _ if !named(s) => 2,
                Kind::Class | Kind::Interface | Kind::TypeAlias | Kind::Enum => 4,
                _ => 3,
            },
        });
        if whole {
            piece.lines.extend(s.lines.0..=s.lines.1);
        } else {
            // Its first line, to say what it's in, and what surrounds the mention.
            let short = s.name.rsplit('.').next().unwrap_or(&s.name);
            let name_line = (s.lines.0..=s.lines.1.min(text.len())).find(|&i| text[i - 1].contains(short));
            piece.lines.insert(name_line.unwrap_or(s.lines.0));
            let from = n.saturating_sub(AROUND).max(s.lines.0);
            let to = (n + AROUND).max(block_end(text, n)).min(s.lines.1);
            piece.lines.extend(from..=to);
        }
    }
    let mut out: Vec<Piece> = by_def.into_values().collect();
    for p in &mut out {
        p.lines.retain(|&n| n <= text.len());
    }
    if !loose.is_empty() {
        out.push(Piece { file, name: "", lines: loose, score: 1 });
    }
    out
}

/// The last line of the block line `n` opens, or `n`: up to where the
/// indentation is back to that of `n`.
fn block_end(text: &[String], n: usize) -> usize {
    let indent = |l: &str| l.len() - l.trim_start().len();
    let line = &text[n - 1];
    if !line.trim_end().ends_with(['{', '(', '[', ':']) {
        return n;
    }
    let close = (n + 1..=text.len())
        .take(BLOCK_MAX)
        .find(|&i| !text[i - 1].trim().is_empty() && indent(&text[i - 1]) <= indent(line));
    match close {
        // A closing bracket belongs to the block, the next statement doesn't.
        Some(i) if text[i - 1].trim_start().starts_with(['}', ')', ']']) => i,
        Some(i) => i - 1,
        None => (n + BLOCK_MAX).min(text.len()),
    }
}

/// Comment lines, and for Python the lines of docstrings.
fn prose(file: &str, text: &[String]) -> BTreeSet<usize> {
    let python = file.ends_with(".py") || file.ends_with(".pyi");
    let mut inside = false;
    let mut out = BTreeSet::new();
    for (i, l) in text.iter().enumerate() {
        let l = l.trim();
        let quotes = if python { l.matches("\"\"\"").count() } else { 0 };
        let comment = if python {
            l.starts_with('#')
        } else {
            ["//", "/*", "* ", "*/"].iter().any(|c| l.starts_with(c))
        };
        if inside || comment || l.starts_with("\"\"\"") {
            out.insert(i + 1);
        }
        inside ^= quotes % 2 == 1;
    }
    out
}

/// An import statement, or a name on its own line inside a longer one.
fn is_import(line: &str) -> bool {
    let l = line.trim();
    ["import ", "from ", "use ", "pub use ", "export {", "export * ", "} from "]
        .iter()
        .any(|p| l.starts_with(p))
        || l.trim_end_matches(',')
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == ' ')
            && l.ends_with(',')
}

pub(crate) fn is_test(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    file.split('/').any(|d| matches!(d, "tests" | "test" | "__tests__" | "e2e"))
        || name.starts_with("test_")
        || [".test.", ".spec.", "_test."].iter().any(|t| name.contains(t))
}

/// Runs of shown lines; gaps of blank lines, or of a single line, are filled.
fn ranges(lines: &BTreeSet<usize>, text: &[String]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for &n in lines {
        match out.last_mut() {
            Some((_, to)) if n <= *to + 2 || (*to + 1..n).all(|i| text[i - 1].trim().is_empty()) => *to = n,
            _ => out.push((n, n)),
        }
    }
    out
}
