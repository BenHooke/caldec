//! `caldec query "<the task, in a sentence>"`: one ranked map of the code a
//! task touches, under a fixed budget, to start from instead of exploring.
//!
//! Agents explore a new task with several searches and file reads, about
//! 36 KB before their first edit, and all of it stays in the context for the
//! rest of the run. The map is built from the task's own words: files ranked
//! by how many of the task's rarer words their code uses, and in each the
//! definitions that use them, with line ranges to read.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;

use crate::gather::is_test;
use crate::graph::EdgeKind;
use crate::lang::{Kind, Symbol};
use crate::project::Project;
use crate::query::{cut, field_uses, Index};

/// Bytes of map, at most.
pub const BUDGET: usize = 7500;
/// A question's map: the best few files, at under half the size (offline,
/// 31 benchmark questions: 54% of answer names at 2.9 KB, against 66% at 5.1 KB).
const QUESTION_BUDGET: usize = 3500;
const QUESTION_FILES: usize = 8;
/// Files shown in full; the rest that rank are named on one line.
const FILES_MAX: usize = 14;
/// Definitions listed per file.
const DEFS_MAX: usize = 8;
/// ... in the first few files; after that, this many.
const DEEP_FILES: usize = 3;
const DEFS_SHALLOW: usize = 3;
/// Files a quoted name or route pins into the map, per name and in all.
const PINNED_PER_ANCHOR: usize = 2;
const PINNED_MAX: usize = 6;
/// A class longer than this lists its matching members too.
const BIG_CLASS: usize = 40;
/// ... the best this many of them.
const MEMBERS_MAX: usize = 6;
/// Bytes of one file's block, about.
const BLOCK_MAX: usize = 1500;
const SIG_MAX: usize = 100;
/// Shares of a file's relevance passed along an import, to the imported
/// file and back to the importer; and to the imported definition itself.
const FORWARD: f64 = 0.6;
const BACKWARD: f64 = 0.3;
const DEF_TIE: f64 = 1.0;
/// An import whose names aren't the task's still ties the files, a little.
const LOOSE_TIE: f64 = 0.15;
/// A word used in more than this share of files says nothing about the task.
const COMMON: f64 = 0.25;
/// ... but still ties the rest together, a little.
const COMMON_WEIGHT: f64 = 0.2;
/// The weight left to a plain word no definition's name uses.
const PROSE: f64 = 0.25;
/// A definition longer than this uses more of the task's words by chance:
/// its score is scaled by the square root of this over its length.
const LONG_DEF: f64 = 60.0;

const STOP: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "into", "are", "was", "were", "has", "have", "had", "its", "their",
    "them", "they", "then", "than", "when", "which", "while", "will", "would", "should", "can", "could", "may", "must",
    "not", "but", "all", "any", "each", "every", "one", "two", "only", "also", "just", "like", "same", "other", "else",
    "otherwise", "add", "adds", "added", "let", "lets", "get", "gets", "new", "make", "use", "used", "using", "give", "gets",
    "given", "takes", "take", "return", "returns", "returned", "answer", "answers", "keep", "keeps", "kept", "change",
    "own", "way", "does", "done", "what", "who", "how", "there", "here", "those", "these", "after", "before", "about",
    "over", "under", "more", "most", "less", "least", "first", "last", "too", "very", "via", "per", "out", "off", "our",
    "your", "you", "she", "his", "her", "him", "back", "still", "ever", "never", "always", "some", "such", "being",
    "been", "both", "either", "neither", "nor", "yet", "least", "above", "below", "between", "together", "without",
];

/// A word's forms: itself, singular, and the stem of `-ed`/`-ing`.
fn forms(w: &str) -> Vec<String> {
    let mut out = vec![w.to_string()];
    let mut add = |s: &str| {
        if s.len() >= 3 && !out.iter().any(|o| o == s) {
            out.push(s.to_string());
        }
    };
    if let Some(s) = w.strip_suffix("ies") {
        add(&format!("{s}y"));
    }
    if let Some(s) = w.strip_suffix("es") {
        add(s);
    }
    if let Some(s) = w.strip_suffix('s')
        && !w.ends_with("ss")
    {
        add(s);
    }
    for suf in ["ed", "ing"] {
        if let Some(s) = w.strip_suffix(suf) {
            add(s);
            let b = s.as_bytes();
            if b.len() >= 2 && b[b.len() - 1] == b[b.len() - 2] {
                add(&s[..s.len() - 1]);
            }
            add(&format!("{s}e"));
        }
    }
    out
}

/// A phrase and its singular: `lostitems`, `lostitem`.
fn phrase_forms(p: &str) -> Vec<String> {
    let mut out = vec![p.to_string()];
    for suf in ["ies", "es", "s"] {
        if let Some(s) = p.strip_suffix(suf) {
            out.push(if suf == "ies" { format!("{s}y") } else { s.to_string() });
        }
    }
    out
}

/// The parts of every identifier in `text`, lowercased: `LostItemRead` and
/// `lost_item_read` both give lost, item, read; the whole name too.
fn parts(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for id in text.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
        if id.is_empty() {
            continue;
        }
        let whole = id.to_lowercase().replace('_', "");
        let mut cur = String::new();
        let mut prev_lower = false;
        for c in id.chars() {
            if (c == '_' || (c.is_uppercase() && prev_lower)) && !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            if c != '_' {
                cur.extend(c.to_lowercase());
            }
            prev_lower = c.is_lowercase() || c.is_ascii_digit();
        }
        if !cur.is_empty() {
            out.push(cur);
        }
        out.push(whole);
    }
    out
}

struct Term {
    word: String,
    forms: Vec<String>,
    weight: f64,
}

/// The task's words worth looking for. Words in backticks count double.
fn terms(task: &str) -> Vec<(String, f64)> {
    let mut out: Vec<(String, f64)> = Vec::new();
    let mut quoted = false;
    for (i, chunk) in task.split('`').enumerate() {
        quoted = i % 2 == 1;
        // A name in backticks is matched whole: one that doesn't exist yet
        // (the field the task adds) finds nothing, rather than its parts
        // finding look-alikes.
        let words: Vec<String> = if quoted {
            chunk
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .filter(|w| !w.is_empty())
                .map(|w| w.to_lowercase().replace('_', ""))
                .collect()
        } else {
            parts(chunk)
        };
        for w in words {
            if w.len() < 3 || w.chars().all(|c| c.is_ascii_digit()) || STOP.contains(&w.as_str()) {
                continue;
            }
            let wt = if quoted { 2.0 } else { 1.0 };
            match out.iter_mut().find(|(o, _)| *o == w) {
                Some((_, x)) => *x = x.max(wt),
                None => out.push((w, wt)),
            }
        }
    }
    let _ = quoted;
    out
}

/// Two or three adjacent words of the task, joined (`lost items` and
/// `/lost-items` give `lostitems`): matched inside names and strings, they
/// pick out the code a task is about far better than its words one by one.
fn phrases(task: &str) -> Vec<(String, f64)> {
    let mut out: Vec<(String, f64)> = Vec::new();
    for (i, chunk) in task.split('`').enumerate() {
        // A route in backticks (`GET /lost-items`) is the surest anchor.
        let wt = if i % 2 == 0 { 1.0 } else if chunk.contains('/') { 3.0 } else { 2.0 };
        for run in chunk.split(['.', ',', ';', ':', '(', ')', '?', '=', '"', '!']) {
            let words: Vec<String> = run
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .map(|w| w.to_lowercase())
                .collect();
            for n in 2..=3 {
                for win in words.windows(n) {
                    if win.iter().any(|w| w.len() < 2) || STOP.contains(&win[0].as_str()) || STOP.contains(&win[n - 1].as_str()) {
                        continue;
                    }
                    let p: String = win.concat();
                    if p.len() < 7 {
                        continue;
                    }
                    match out.iter_mut().find(|(o, _)| *o == p) {
                        Some((_, x)) => *x = x.max(wt),
                        None => out.push((p, wt)),
                    }
                }
            }
        }
    }
    out
}

fn squashed(line: &str) -> String {
    line.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// True when the argument reads as a task description rather than a name,
/// a path or a few words.
pub fn is_task(arg: &str) -> bool {
    arg.split_whitespace().count() >= 5
}

/// A question about the code rather than a change to it: a sentence ending
/// in `?`, or a first sentence that asks to trace, explain or summarize. Such
/// a task gets a small map: a few places to start, not every line to edit.
pub fn is_question(task: &str) -> bool {
    let mut text = String::new();
    let mut quoted = false;
    for c in task.chars() {
        if c == '`' {
            quoted = !quoted;
        } else if !quoted {
            text.push(c);
        }
    }
    let ends = |i: usize| text[i + 1..].chars().next().is_none_or(char::is_whitespace);
    if text.match_indices('?').any(|(i, _)| ends(i)) {
        return true;
    }
    let first = text.match_indices(['.', '!']).find(|&(i, _)| ends(i)).map_or(text.as_str(), |(i, _)| &text[..i]);
    let words: Vec<String> = first.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
    words.iter().any(|w| matches!(w.as_str(), "trace" | "overview" | "explain" | "describe" | "summarize" | "summarise"))
        || words.windows(2).any(|p| p[0] == "map" && p[1] == "of")
}

struct FileHits<'a> {
    file: &'a str,
    lines: Vec<String>,
    /// term index → lines (1-based) that use it
    uses: BTreeMap<usize, Vec<usize>>,
    score: f64,
}

pub fn run(project: &Project, ix: &Index, task: &str) -> String {
    // Code only, as benchmarked: templates, stylesheets, config and docs are
    // found from the code (`--sites`, file views), not ranked with it.
    let files: Vec<&str> =
        ix.tracked().filter(|f| !is_test(f) && ix.facts.contains_key(*f) && !crate::lang::is_format(f)).collect();
    let mut raw = terms(task);
    let words = raw.len();
    raw.extend(phrases(task));
    // Where each form is used, line by line.
    let mut hits: Vec<FileHits> = Vec::new();
    let all_forms: BTreeSet<String> = raw.iter().flat_map(|(w, _)| forms(w)).collect();
    for &file in &files {
        let Ok(Some(bytes)) = project.read_source(file) else { continue };
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<String> = text.lines().map(str::to_string).collect();
        let mut by_form: HashMap<String, Vec<usize>> = HashMap::new();
        for (n, l) in lines.iter().enumerate() {
            for p in parts(l) {
                if all_forms.contains(&p) {
                    let v = by_form.entry(p).or_default();
                    if v.last() != Some(&(n + 1)) {
                        v.push(n + 1);
                    }
                }
            }
        }
        // Path parts count as a use on line 0.
        for p in parts(file) {
            if all_forms.contains(&p) {
                by_form.entry(p).or_default().insert(0, 0);
            }
        }
        let squash: Vec<String> = lines.iter().map(|l| squashed(l)).collect();
        let path_squash = squashed(file);
        for (w, _) in &raw[words..] {
            let fs = phrase_forms(w);
            let mut ls: Vec<usize> = Vec::new();
            if fs.iter().any(|f| path_squash.contains(f.as_str())) {
                ls.push(0);
            }
            ls.extend(squash.iter().enumerate().filter(|(_, l)| fs.iter().any(|f| l.contains(f.as_str()))).map(|(n, _)| n + 1));
            if !ls.is_empty() {
                by_form.insert(format!("\u{1}{w}"), ls);
            }
        }
        let mut uses = BTreeMap::new();
        for (i, (w, _)) in raw.iter().enumerate() {
            if i >= words {
                if let Some(ls) = by_form.get(&format!("\u{1}{w}")) {
                    uses.insert(i, ls.clone());
                }
                continue;
            }
            let mut ls: Vec<usize> = forms(w).iter().filter_map(|f| by_form.get(f)).flatten().copied().collect();
            ls.sort_unstable();
            ls.dedup();
            if !ls.is_empty() {
                uses.insert(i, ls);
            }
        }
        if !uses.is_empty() {
            hits.push(FileHits { file, lines, uses, score: 0.0 });
        }
    }
    let n = files.len().max(1) as f64;
    let name_parts: BTreeSet<String> =
        files.iter().filter_map(|f| ix.facts.get(*f)).flat_map(|p| p.symbols.iter().flat_map(|s| parts(&s.name))).collect();
    let terms: Vec<Term> = raw
        .iter()
        .enumerate()
        .map(|(i, (w, wt))| {
            let df = hits.iter().filter(|h| h.uses.contains_key(&i)).count() as f64;
            let forms = if i >= words { phrase_forms(w) } else { forms(w) };
            let mut weight = if df == 0.0 { 0.0 } else if df / n > COMMON { wt * COMMON_WEIGHT } else { wt * (n / df).ln() };
            // A plain word that names nothing ("whose", "decimals") is rare in
            // code only because it's English.
            if i < words && *wt < 2.0 && !forms.iter().any(|f| name_parts.contains(f)) {
                weight *= PROSE;
            }
            Term { word: w.clone(), forms, weight }
        })
        .collect();
    // A task word that names a directory ("in the cloud_storage service")
    // says where to look.
    let scope: Vec<String> = terms
        .iter()
        .take(words)
        .filter(|t| t.weight > 0.0)
        .flat_map(|t| t.forms.clone())
        .filter(|f| files.iter().any(|p| p.split('/').rev().skip(1).any(|d| squashed(d) == *f)))
        .collect();
    // A task about an API or a route is mostly server code.
    let lower = task.to_lowercase();
    let api_task = lower.split(|c: char| !c.is_alphanumeric()).any(|w| matches!(w, "api" | "endpoint" | "endpoints"))
        || ["get /", "post /", "put /", "patch /", "delete /"].iter().any(|v| lower.contains(v));
    for h in &mut hits {
        // The best few definitions, by the weight of the distinct task words
        // they use together; a file that merely mentions everything somewhere
        // (a long one) doesn't win on volume.
        let mut defs: Vec<f64> = def_scores(ix, h, &terms);
        defs.sort_by(|a, b| b.total_cmp(a));
        let best: f64 = defs.iter().zip([1.0, 0.5, 0.25]).map(|(s, k)| s * k).sum();
        let named = h.uses.iter().filter(|(_, ls)| ls.first() == Some(&0)).map(|(&i, _)| terms[i].weight).sum::<f64>();
        let scoped = !scope.is_empty() && h.file.split('/').rev().skip(1).any(|d| scope.contains(&squashed(d)));
        h.score = best * (1.0 + named / 2.0) * if scoped { 3.0 } else if scope.is_empty() { 1.0 } else { 0.5 };
        if api_task && is_frontend(h.file) {
            h.score *= FRONTEND_IN_API_TASK;
        }
    }
    hits.retain(|h| h.score > 0.0);
    let refd = spread(ix, &mut hits, &terms);
    if std::env::var_os("CALDEC_TASKMAP_DEBUG").is_some() {
        for t in &terms {
            eprintln!("term {} {:.2}", t.word, t.weight);
        }
        for (i, h) in hits.iter().enumerate().take(40) {
            eprintln!("rank {} {:.2} {}", i + 1, h.score, h.file);
        }
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.file.cmp(b.file)));

    let looked: Vec<&str> = terms.iter().take(words).filter(|t| t.weight > 0.3).map(|t| t.word.as_str()).collect();
    let question = is_question(task);
    let mut out = String::new();
    if question {
        let _ = writeln!(
            out,
            "question map: where this question's words ({}) are used, most relevant first. Start there: query a name for its callers and callees, read only the ranges you need.",
            looked.join(", ")
        );
    } else {
        let _ = writeln!(
            out,
            "task map: the code using this task's words ({}), most relevant first. Line ranges are definitions: read those, not whole files.",
            looked.join(", ")
        );
    }
    // A name or route the task quotes, found as such in the code, is where
    // the task happens: its best files are shown whatever their rank.
    // Only a definition's name or a route anchors: a new name (the field the
    // task adds) turns up in unrelated text. Inside the task's scope, if any.
    let named: BTreeSet<String> = ix
        .facts
        .values()
        .flat_map(|p| p.symbols.iter().map(|s| squashed(s.name.rsplit('.').next().unwrap_or(&s.name))))
        .collect();
    let in_scope = |f: &str| scope.is_empty() || f.split('/').rev().skip(1).any(|d| scope.contains(&squashed(d)));
    let mut order: Vec<&FileHits> = Vec::new();
    for (i, (_, wt)) in raw.iter().enumerate() {
        let anchor = *wt >= 3.0 || (*wt >= 2.0 && terms[i].forms.iter().any(|f| named.contains(f)));
        if anchor && terms[i].weight > 0.0 {
            for h in hits.iter().filter(|h| h.uses.contains_key(&i) && in_scope(h.file)).take(PINNED_PER_ANCHOR) {
                if !order.iter().any(|o| o.file == h.file) {
                    order.push(h);
                }
            }
        }
    }
    order.sort_by(|a, b| b.score.total_cmp(&a.score));
    order.truncate(PINNED_MAX);
    for h in &hits {
        if !order.iter().any(|o| o.file == h.file) {
            order.push(h);
        }
    }
    if !question {
        out.push_str(&analogue(project, ix, &raw, &terms, &order, &named, api_task));
    }
    // For measuring the map at other sizes; not documented.
    let budget = std::env::var("CALDEC_TASKMAP_BUDGET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(if question { QUESTION_BUDGET } else { BUDGET });
    let files_max = if question { QUESTION_FILES } else { FILES_MAX };
    let mut shown = 0;
    let mut rest = Vec::new();
    for h in order {
        if shown >= files_max || out.len() >= budget {
            rest.push(h.file);
            continue;
        }
        let defs = if shown < DEEP_FILES { DEFS_MAX } else { DEFS_SHALLOW };
        let block = file_block(ix, h, &terms, &refd, defs);
        if block.is_empty() {
            continue;
        }
        if out.len() + block.len() > budget && shown > 0 {
            rest.push(h.file);
            continue;
        }
        out.push_str(&block);
        shown += 1;
    }
    if !rest.is_empty() {
        let more = if question { 5 } else { 12 };
        let names: Vec<&str> = rest.iter().take(more).copied().collect();
        let _ = writeln!(out, "also using them: {}{}", names.join(", "), if rest.len() > more { ", ..." } else { "" });
    }
    if shown == 0 {
        out.push_str("no code uses these words\n");
    }
    out
}

/// One file: its definitions that use the task's words, best first, then in
/// line order.
fn file_block(ix: &Index, h: &FileHits, terms: &[Term], refd: &HashMap<String, f64>, defs_max: usize) -> String {
    let Some(parsed) = ix.facts.get(h.file) else { return String::new() };
    let tops: Vec<&Symbol> = parsed.symbols.iter().filter(|s| !s.name.contains('.')).collect();
    let used_on = |a: usize, b: usize| -> f64 {
        h.uses
            .iter()
            .filter(|(_, ls)| ls.iter().any(|&l| l >= a && l <= b))
            .map(|(&i, _)| terms[i].weight)
            .sum()
    };
    let mut picked: Vec<(f64, &Symbol)> = tops
        .iter()
        .map(|s| (used_on(s.lines.0, s.lines.1) + name_bonus(&s.name, h, terms) + refd.get(&format!("{}#{}", h.file, s.name)).copied().unwrap_or(0.0), *s))
        .filter(|(sc, _)| *sc > 0.0)
        .collect();
    // Lines outside every definition (route tables, module code) as one piece.
    picked.sort_by(|a, b| b.0.total_cmp(&a.0));
    picked.truncate(defs_max);
    picked.sort_by_key(|(_, s)| s.lines.0);
    if picked.is_empty() {
        return String::new();
    }
    let mut out = format!("== {}\n", h.file);
    for (_, s) in picked {
        let sig = cut(&s.signature, SIG_MAX);
        let _ = writeln!(out, "{}-{} {}", s.lines.0, s.lines.1, sig);
        if s.lines.1 - s.lines.0 > BIG_CLASS {
            let prefix = format!("{}.", s.name);
            let mut ms: Vec<(f64, &Symbol)> = parsed
                .symbols
                .iter()
                .filter(|m| m.name.starts_with(&prefix))
                .map(|m| (used_on(m.lines.0, m.lines.1) + name_bonus(&m.name, h, terms), m))
                .filter(|(sc, _)| *sc > 0.0)
                .collect();
            ms.sort_by(|a, b| b.0.total_cmp(&a.0));
            ms.truncate(MEMBERS_MAX);
            ms.sort_by_key(|(_, m)| m.lines.0);
            for (_, m) in ms {
                let _ = writeln!(out, " {}-{} {}", m.lines.0, m.lines.1, cut(&m.signature, SIG_MAX));
            }
        }
        if out.len() > BLOCK_MAX {
            break;
        }
    }
    let _ = &h.lines;
    out
}

fn name_bonus(name: &str, h: &FileHits, terms: &[Term]) -> f64 {
    let ps = parts(name);
    h.uses
        .keys()
        .filter(|&&i| terms[i].forms.iter().any(|f| ps.contains(f)))
        .map(|&i| terms[i].weight)
        .sum()
}

/// Per definition (and the lines outside any, as one more): the squared sum
/// of the weights of the distinct task words it uses, plus those in its name.
fn def_scores(ix: &Index, h: &FileHits, terms: &[Term]) -> Vec<f64> {
    let Some(parsed) = ix.facts.get(h.file) else { return Vec::new() };
    let tops: Vec<&Symbol> = parsed.symbols.iter().filter(|s| !s.name.contains('.')).collect();
    let mut out = Vec::new();
    let mut outside: BTreeSet<usize> = BTreeSet::new();
    for (&i, ls) in &h.uses {
        for &l in ls {
            if l > 0 && !tops.iter().any(|s| l >= s.lines.0 && l <= s.lines.1) {
                outside.insert(i);
            }
        }
    }
    for s in &tops {
        let used: f64 = h
            .uses
            .iter()
            .filter(|(_, ls)| ls.iter().any(|&l| l >= s.lines.0 && l <= s.lines.1))
            .map(|(&i, _)| terms[i].weight)
            .sum();
        let len = (s.lines.1 - s.lines.0 + 1) as f64;
        let v = (used + name_bonus(&s.name, h, terms)) * (LONG_DEF / len).sqrt().min(1.0);
        if v > 0.0 {
            out.push(v * v);
        }
    }
    let o: f64 = outside.iter().map(|&i| terms[i].weight).sum();
    if o > 0.0 {
        out.push(o * o);
    }
    out
}

/// How strongly an imported name ties two files for this task: fully when the
/// name uses a task word or phrase, a little otherwise.
fn tie(name: &str, terms: &[Term]) -> f64 {
    let ps = parts(name);
    let sq = squashed(name);
    let hit = terms.iter().filter(|t| t.weight > 0.3).any(|t| t.forms.iter().any(|f| ps.contains(f) || (f.len() >= 7 && sq.contains(f.as_str()))));
    if hit { 1.0 } else { LOOSE_TIE }
}

/// Relevance spreads along the index's links, like activation: a file passes
/// a share of its score to the files it imports from (more when the imported
/// names are the task's), and less back to the files importing it. Returns
/// the definitions that relevant files refer to, with the weight they get.
fn spread<'a>(ix: &'a Index, hits: &mut Vec<FileHits<'a>>, terms: &[Term]) -> HashMap<String, f64> {
    let top = hits.iter().map(|h| h.score).fold(0.0, f64::max);
    if top <= 0.0 {
        return HashMap::new();
    }
    let own: HashMap<&str, f64> = hits.iter().map(|h| (h.file, h.score / top)).collect();
    let mut gain: HashMap<String, f64> = HashMap::new();
    let mut refd: HashMap<String, f64> = HashMap::new();
    for (&file, &a) in &own {
        for e in ix.edges_from(file) {
            if e.kind != EdgeKind::Ref {
                continue;
            }
            let Some((to, name)) = e.to.split_once('#') else { continue };
            if to == file || !ix.facts.contains_key(to) || is_test(to) || crate::lang::is_format(to) {
                continue;
            }
            let t = tie(name, terms);
            *gain.entry(to.to_string()).or_default() += a * t * FORWARD;
            *refd.entry(e.to.clone()).or_default() += a * t * DEF_TIE;
            if let Some(&b) = own.get(to) {
                let _ = b;
            }
            *gain.entry(format!("\u{1}{file}")).or_default() += own.get(to).copied().unwrap_or(0.0) * t * BACKWARD;
        }
    }
    let mut extra: Vec<(String, f64)> = Vec::new();
    for (k, g) in gain {
        let (file, g) = match k.strip_prefix('\u{1}') {
            Some(f) => (f.to_string(), g),
            None => (k, g),
        };
        match hits.iter_mut().find(|h| h.file == file) {
            Some(h) => h.score += g * top,
            None => extra.push((file, g * top)),
        }
    }
    for (file, g) in extra {
        if crate::lang::is_format(&file) {
            continue;
        }
        if let Some((f, _)) = ix.facts.get_key_value(file.as_str()) {
            match hits.iter_mut().find(|h| h.file == f.as_str()) {
                Some(h) => h.score += g,
                None => hits.push(FileHits { file: f.as_str(), lines: Vec::new(), uses: BTreeMap::new(), score: g }),
            }
        }
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.file.cmp(b.file)));
    let rtop = refd.values().copied().fold(0.0, f64::max).max(1e-9);
    let best_term = terms.iter().map(|t| t.weight).fold(0.0, f64::max);
    refd.values_mut().for_each(|v| *v = *v / rtop * best_term);
    refd
}

/// A field's uses: file → line → kind of use.
type Uses<'a> = BTreeMap<&'a str, BTreeMap<usize, &'static str>>;

/// Bytes for the analogue's sites, at most.
const ANALOGUE_MAX: usize = 3000;
/// Optional text fields, in the languages Caldec reads.
const OPTIONAL_TEXT: &[&str] = &["Option<String>", "Option<&str>", "Optional[str]", "str | None", "None | str", "string | null", "?: string", "string | undefined"];

/// A task that adds a field (it quotes a name no code uses yet) touches the
/// places an existing field of the same kind is used: the most widely used
/// optional text field of the entity the task is about, with its sites.
fn analogue(project: &Project, ix: &Index, raw: &[(String, f64)], terms: &[Term], order: &[&FileHits], named: &BTreeSet<String>, api_task: bool) -> String {
    // A task that describes a field, or quotes a name nothing has yet.
    let quoted = raw.iter().any(|(_, wt)| *wt >= 2.0);
    let describes = raw.iter().any(|(w, _)| matches!(w.as_str(), "field" | "fields" | "optional" | "characters"));
    let adds = quoted
        && (describes || raw.iter().enumerate().any(|(i, (_, wt))| *wt >= 2.0 && !terms[i].forms.iter().any(|f| named.contains(f))));
    if !adds {
        return String::new();
    }
    let entity_word = |class: &str| {
        let ps = parts(class);
        terms.iter().filter(|t| t.weight > 0.0).any(|t| t.forms.iter().any(|f| ps.contains(f)))
    };
    let mut cands: Vec<(usize, usize, String, Uses)> = Vec::new();
    for h in order.iter().filter(|h| !(api_task && is_frontend(h.file))).take(ANALOGUE_FILES) {
        let Some(parsed) = ix.facts.get(h.file) else { continue };
        for f in parsed.symbols.iter().filter(|f| f.kind == Kind::Field) {
            let Some((class, field)) = f.name.split_once('.') else { continue };
            if !entity_word(class) || !OPTIONAL_TEXT.iter().any(|t| f.signature.contains(t)) || cands.iter().any(|c| c.2.ends_with(&format!(".{field}"))) {
                continue;
            }
            let (uses, _) = field_uses(project, ix, h.file, f);
            let files = uses.len();
            let lines: usize = uses.values().map(BTreeMap::len).sum();
            cands.push((files, lines, f.name.clone(), uses));
        }
    }
    cands.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
    cands.retain(|c| c.0 >= 2);
    cands.truncate(ANALOGUES);
    if cands.is_empty() {
        return String::new();
    }
    let names: Vec<String> = cands.iter().map(|c| format!("`{}`", c.2)).collect();
    let mut uses: BTreeMap<&str, BTreeMap<usize, &'static str>> = BTreeMap::new();
    for c in &cands {
        for (f, ls) in &c.3 {
            uses.entry(f).or_default().extend(ls.iter().map(|(&l, &k)| (l, k)));
        }
    }
    let mut out = format!(
        "the new field likely goes where fields like it are used ({}). Those lines, as they are: edit them by number, all at once, \
with `caldec apply <<'CAL'` ... `CAL` (`path:N text` replaces line N, `path:N+ text` inserts after it; more lines below a head are a block):\n",
        names.join(", ")
    );
    let mut short: Vec<String> = Vec::new();
    for (file, lines) in &uses {
        let text = std::fs::read_to_string(project.root().join(file)).unwrap_or_default();
        let text: Vec<&str> = text.lines().collect();
        let mut block = format!("== {file}\n");
        for &l in lines.keys() {
            if let Some(t) = text.get(l - 1) {
                let _ = writeln!(block, "{l} {}", cut(t.trim(), LINE_MAX));
            }
        }
        if out.len() + block.len() > ANALOGUE_MAX {
            // Out of room: the rest by number only.
            let list: Vec<String> = lines.keys().map(usize::to_string).collect();
            short.push(format!("{file}:{}", list.join(",")));
            continue;
        }
        out.push_str(&block);
    }
    if !short.is_empty() {
        let _ = writeln!(out, "also at: {}", short.join(" "));
    }
    out
}
/// Characters of a site's line shown.
const LINE_MAX: usize = 110;
/// Files searched for the entity's fields.
const ANALOGUE_FILES: usize = 12;
/// Fields like the new one whose sites are shown together.
const ANALOGUES: usize = 2;

/// Client code: a component, page or browser module.
fn is_frontend(file: &str) -> bool {
    let ext = file.rsplit('.').next().unwrap_or("");
    matches!(ext, "tsx" | "jsx" | "vue" | "svelte")
        || file.split('/').any(|d| matches!(d, "frontend" | "web" | "client" | "components" | "pages" | "widget" | "ui"))
}
/// Weight left to client code in a task about an API.
const FRONTEND_IN_API_TASK: f64 = 0.4;
