//! Data flow: where a type goes, and the calls below a symbol.
//!
//! Not reachable from the CLI, and not described to agents, on purpose. As
//! part of `caldec query` these facts didn't lower the cost of an agent's run
//! (`t1207-combo`, `t1207b-combo`, `t1208-combo`). Kept, with its tests, for
//! the planned visualizer.

use crate::graph::{self, EdgeKind};
use crate::lang::{Kind, Symbol};
use crate::query::{Index, cut, first_line, tidy};
use std::collections::BTreeSet;
use std::fmt::Write;

/// Where a type goes (`dataflow.md` level B): `(file, "label:line")` entries.
#[derive(Default)]
pub struct TypeUsage<'a> {
    /// Functions and methods with a parameter of the type.
    pub taken: Vec<(&'a str, String)>,
    /// Functions and methods that return it (also inside `Promise<…>`, `Result<…>`, …).
    pub returned: Vec<(&'a str, String)>,
    /// Fields declared with it.
    pub held: Vec<(&'a str, String)>,
}

/// Matched by name, from the types written in signatures. When other types
/// share the name, only its own file and files that import it count.
pub fn type_usage<'a>(ix: &'a Index, file: &str, s: &Symbol) -> TypeUsage<'a> {
    let is_type = |k: Kind| matches!(k, Kind::Class | Kind::Interface | Kind::TypeAlias | Kind::Enum);
    let short = s.name.rsplit('.').next().unwrap_or(&s.name);
    let same_name = ix
        .facts
        .values()
        .flat_map(|p| &p.symbols)
        .filter(|o| is_type(o.kind) && o.name.rsplit('.').next() == Some(short))
        .count();
    let id = graph::symbol_id(file, &s.name);
    let importers: BTreeSet<&str> = ix
        .edges_into(&id)
        .filter(|e| e.kind == EdgeKind::Ref)
        .filter_map(|e| ix.owner(&e.from))
        .collect();
    let mut usage = TypeUsage::default();
    for (f, parsed) in &ix.facts {
        if same_name > 1 && f != file && !importers.contains(f.as_str()) {
            continue;
        }
        let lang = crate::types::Lang::of(f);
        for o in &parsed.symbols {
            let entry = || {
                let oid = graph::symbol_id(f, &o.name);
                (f.as_str(), format!("{}:{}", ix.label(&oid, file), o.lines.0))
            };
            match o.kind {
                Kind::Field => {
                    if crate::types::of_field(&o.signature, lang).iter().any(|n| n == short) {
                        usage.held.push(entry());
                    }
                }
                Kind::Function | Kind::Method | Kind::Variable => {
                    let t = crate::types::of_function(&o.signature, &o.name, lang);
                    // Constructors take what the class holds: `held by` shows it.
                    let ctor = matches!(o.name.rsplit('.').next(), Some("constructor" | "__init__"));
                    if !ctor && t.params.iter().any(|n| n == short) {
                        usage.taken.push(entry());
                    }
                    if t.returns.iter().any(|n| n == short) {
                        usage.returned.push(entry());
                    }
                }
                _ => {}
            }
        }
    }
    usage
}

/// A trace follows calls this many levels down.
const TRACE_DEPTH: usize = 3;
/// A trace shows at most this many calls (unless `all`).
const TRACE_MAX: usize = 30;
/// Overrides named under an overridden method in a trace.
const TRACE_OVERRIDES_MAX: usize = 6;
/// Characters of a signature shown per trace line.
const TRACE_SIG_MAX: usize = 100;

/// The calls below a symbol, `TRACE_DEPTH` levels deep: each callee with its
/// line range and signature, so a whole flow is one answer instead of one
/// query per hop. A callee already shown is marked `(above)`, not repeated.
pub fn trace(ix: &Index, file: &str, s: &Symbol, all: bool) -> String {
    let id = graph::symbol_id(file, &s.name);
    let mut out = format!("{id} :{}  {}\n", span(s), cut(&tidy(&s.signature), TRACE_SIG_MAX));
    if matches!(s.kind, Kind::Class | Kind::Interface) {
        // A class calls nothing itself: name the methods to trace instead.
        let prefix = format!("{}.", s.name);
        let methods: Vec<String> = ix.facts[file]
            .symbols
            .iter()
            .filter(|m| m.kind == Kind::Method && m.name.starts_with(&prefix))
            .map(|m| {
                let n = Trace { ix, file, chosen: BTreeSet::new() }
                    .callees(&graph::symbol_id(file, &m.name))
                    .len();
                format!("{} :{} ({n} calls)", &m.name[prefix.len()..], span(m))
            })
            .collect();
        if methods.is_empty() {
            out.push_str("no methods to trace\n");
        } else {
            let _ = writeln!(out, "a class: trace one of its methods");
            let _ = writeln!(out, "methods: {}", methods.join(", "));
        }
        return out;
    }
    let mut seen: BTreeSet<String> = BTreeSet::from([id.clone()]);
    let mut t = Trace { ix, file, chosen: BTreeSet::new() };
    // Pick what to show breadth-first, so every direct call is shown before
    // any detail two levels down; then print it as a tree.
    let max = if all { usize::MAX } else { TRACE_MAX };
    let mut hidden = 0;
    let mut queue = std::collections::VecDeque::from([(id.clone(), 0usize)]);
    t.chosen.insert(id.clone());
    while let Some((node, depth)) = queue.pop_front() {
        if depth == TRACE_DEPTH {
            continue;
        }
        for c in t.callees(&node) {
            if t.chosen.contains(&c) {
                continue;
            }
            if t.chosen.len() > max {
                hidden += 1;
                continue;
            }
            t.chosen.insert(c.clone());
            queue.push_back((c, depth + 1));
        }
    }
    t.expand(&mut out, &id, 1, &mut seen);
    if hidden > 0 {
        let _ = writeln!(out, "+{hidden} more calls deeper down (not shown)");
    }
    out.push_str("calls are matched by name: dynamic or injected calls may be missing\n");
    out
}

struct Trace<'a> {
    ix: &'a Index,
    file: &'a str,
    /// The calls picked to show (breadth-first, up to the budget).
    chosen: BTreeSet<String>,
}

impl Trace<'_> {
    /// Resolved callees of `node`, in call order, each once.
    fn callees(&self, node: &str) -> Vec<String> {
        let mut calls: Vec<(usize, &str)> = self
            .ix
            .edges_from(node)
            .filter(|e| e.kind == EdgeKind::Call)
            .map(|e| (first_line(&e.detail).parse().unwrap_or(0), e.to.as_str()))
            .filter(|(_, to)| self.ix.symbol(to).is_some())
            .collect();
        calls.sort();
        let mut out: Vec<String> = Vec::new();
        for (_, to) in calls {
            if !out.iter().any(|o| o == to) {
                out.push(to.to_string());
            }
        }
        out
    }

    /// The calls below `node` at `depth`: callees that call nothing
    /// themselves share one `uses:` line; the rest get a line each and are
    /// followed further.
    fn expand(&mut self, out: &mut String, node: &str, depth: usize, seen: &mut BTreeSet<String>) {
        let indent = "  ".repeat(depth - 1);
        // A method subclasses override is never a leaf: its overrides are the
        // real next steps (`this.run()` in a base class).
        let (leaves, branches): (Vec<String>, Vec<String>) = self
            .callees(node)
            .into_iter()
            .partition(|c| self.callees(c).is_empty() && self.ix.overrides(c).is_empty());
        let mut used = Vec::new();
        for leaf in &leaves {
            if !self.chosen.contains(leaf) {
                continue;
            }
            let label = self.ix.label(leaf, self.file);
            match self.ix.symbol(leaf) {
                Some((_, s)) if seen.insert(leaf.clone()) => used.push(format!("{label} :{}", span(s))),
                _ => used.push(label.to_string()),
            }
        }
        if !used.is_empty() {
            let _ = writeln!(out, "{indent}uses: {}", used.join(", "));
        }
        for callee in branches {
            if !self.chosen.contains(&callee) {
                continue;
            }
            let label = self.ix.label(&callee, self.file);
            if !seen.insert(callee.clone()) {
                let _ = writeln!(out, "{indent}→ {label} (above)");
                continue;
            }
            let Some((_, s)) = self.ix.symbol(&callee) else { continue };
            let _ = writeln!(out, "{indent}→ {label} :{}  {}", span(s), cut(&tidy(&s.signature), TRACE_SIG_MAX));
            let overrides = self.ix.overrides(&callee);
            if !overrides.is_empty() {
                let names: Vec<String> = overrides
                    .iter()
                    .take(TRACE_OVERRIDES_MAX)
                    .map(|(f, m)| format!("{} :{}", self.ix.label(&graph::symbol_id(f, &m.name), self.file), span(m)))
                    .collect();
                let more = overrides.len().saturating_sub(TRACE_OVERRIDES_MAX);
                let more = if more > 0 { format!(" +{more} more") } else { String::new() };
                let _ = writeln!(out, "{indent}  overridden by ({}): {}{more}; trace the one you need", overrides.len(), names.join(", "));
            }
            if depth < TRACE_DEPTH {
                self.expand(out, &callee, depth + 1, seen);
            }
        }
    }
}

fn span(s: &Symbol) -> String {
    if s.lines.0 == s.lines.1 {
        s.lines.0.to_string()
    } else {
        format!("{}-{}", s.lines.0, s.lines.1)
    }
}
