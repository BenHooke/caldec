//! Long definitions, folded: the outer lines, and line ranges for the rest.
//!
//! The first 80 lines of a 600-line function say little about where to edit
//! it. Its outline does, and the indentation gives that in any language.

/// One entry of a folded view: source line `from`, or lines `from..=to`
/// left out.
#[derive(Clone, Copy)]
enum Part {
    Line(usize),
    Gap(usize, usize),
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// Lines `start..=end` (1-based) of `text` in at most about `max` lines, each
/// starting with its line number. A `N-M` line stands for a whole block, with
/// `…` where its inside was left out. Blank lines are dropped.
pub fn fold(text: &[String], start: usize, end: usize, max: usize) -> Vec<String> {
    let lines: Vec<usize> = (start..=end.min(text.len()))
        .filter(|&n| !text[n - 1].trim().is_empty())
        .collect();
    if lines.len() <= max {
        return lines.iter().map(|&n| format!("{n} {}", text[n - 1])).collect();
    }
    let mut depths: Vec<usize> = lines.iter().map(|&n| indent(&text[n - 1])).collect();
    depths.sort_unstable();
    depths.dedup();
    // The deepest level that fits, then the smallest gaps while there's room.
    let mut parts = at_depth(text, &lines, depths[0]);
    for (i, &d) in depths[1..].iter().enumerate() {
        let next = at_depth(text, &lines, d);
        let fits = join(text, &next).len() <= max;
        // Just the signature isn't an outline: the body's own level always
        // shows, if need be only its start.
        if fits || i == 0 {
            parts = next;
        }
        if !fits {
            break;
        }
    }
    let mut gaps: Vec<(usize, usize)> = parts
        .iter()
        .filter_map(|p| match *p {
            Part::Gap(a, b) => Some((a, b)),
            Part::Line(_) => None,
        })
        .collect();
    gaps.sort_by_key(|&(a, b)| (b - a, a));
    for gap in gaps {
        let opened: Vec<Part> = parts
            .iter()
            .flat_map(|p| match *p {
                Part::Gap(a, b) if (a, b) == gap => lines
                    .iter()
                    .filter(|&&n| a <= n && n <= b)
                    .map(|&n| Part::Line(n))
                    .collect(),
                p => vec![p],
            })
            .collect();
        if join(text, &opened).len() > max {
            break;
        }
        parts = opened;
    }
    let mut out = join(text, &parts);
    if out.len() > max {
        out.truncate(max);
        out.push(format!("… (up to {end})"));
    }
    out
}

/// The lines indented at most `depth`; runs of deeper ones become gaps.
fn at_depth(text: &[String], lines: &[usize], depth: usize) -> Vec<Part> {
    let mut out: Vec<Part> = Vec::new();
    for &n in lines {
        if indent(&text[n - 1]) <= depth {
            out.push(Part::Line(n));
        } else if let Some(Part::Gap(_, to)) = out.last_mut() {
            *to = n;
        } else {
            out.push(Part::Gap(n, n));
        }
    }
    for p in &mut out {
        match *p {
            Part::Gap(a, b) if a == b => *p = Part::Line(a),
            _ => {}
        }
    }
    out
}

/// The parts as text. An opening line, its gap and a closing bracket share one
/// line: `12-40 fn run() { … }`.
fn join(text: &[String], parts: &[Part]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        match (parts[i], parts.get(i + 1), parts.get(i + 2)) {
            (Part::Line(a), Some(Part::Gap(..)), Some(&Part::Line(b))) if closes(&text[b - 1]) => {
                out.push(format!("{a}-{b} {} … {}", text[a - 1], text[b - 1].trim()));
                i += 3;
                continue;
            }
            (Part::Line(a), ..) => out.push(format!("{a} {}", text[a - 1])),
            (Part::Gap(a, b), ..) => out.push(format!("{a}-{b} …")),
        }
        i += 1;
    }
    out
}

fn closes(line: &str) -> bool {
    let l = line.trim();
    l.starts_with(['}', ')', ']']) && l.len() <= 40 && !l.ends_with(['{', '(', '['])
}
