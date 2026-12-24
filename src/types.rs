//! Types as data (`dataflow.md` levels A and B).
//!
//! Level A: the type names in a function's parameters and return type, and
//! in a field's declared type, read from the signature text the index
//! already stores. There's no type checker: only types written in the source
//! are seen (all of Rust, most TypeScript, annotated Python, and the
//! C-family languages, which write the type before the name).
//!
//! Level B (in `flow.rs`): per type, the functions that take it, return it,
//! and the fields that hold it.

/// The identifiers in a signature's parameter types and return type.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SigTypes {
    pub params: Vec<String>,
    pub returns: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Rust,
    Python,
    TypeScript,
    /// Java, C, C++, C#: `Type name`, the return type before the function.
    CLike,
}

impl Lang {
    pub fn of(path: &str) -> Lang {
        match path.rsplit('.').next() {
            Some("rs") => Lang::Rust,
            Some("py" | "pyi") => Lang::Python,
            Some("java" | "c" | "h" | "cc" | "cpp" | "cxx" | "c++" | "hh" | "hpp" | "hxx" | "h++" | "cs") => Lang::CLike,
            _ => Lang::TypeScript,
        }
    }
}

/// Types of a function or method `name` with signature `sig`. Empty if no
/// parameter list is found (a plain variable, say).
pub fn of_function(sig: &str, name: &str, lang: Lang) -> SigTypes {
    let short = name.rsplit('.').next().unwrap_or(name);
    let Some(open) = params_start(sig, short, lang) else {
        return SigTypes::default();
    };
    let Some(close) = matching(sig, open, lang) else {
        return SigTypes::default();
    };
    let mut params = Vec::new();
    for p in split_top(&sig[open + 1..close], ',') {
        let p = p.trim();
        // `self`, `&self`, `&'a mut self`: no type to record.
        if lang == Lang::Rust && p.split_whitespace().last().is_some_and(|w| w.trim_start_matches('&') == "self") {
            continue;
        }
        let ty = if lang == Lang::CLike { before_name(p) } else { annotation(p) };
        if let Some(ty) = ty {
            params.extend(idents(ty));
        }
    }
    let rest = &sig[close + 1..];
    if lang == Lang::CLike {
        // The return type comes first (`public List<User> find(`), or after
        // `->` (C++'s `auto f() -> T`). Modifiers drop out with the callers'
        // filter on type symbols.
        let name_at = sig[..open].rfind(short).unwrap_or(open);
        let mut returns = idents(&sig[..name_at]);
        if let Some((_, r)) = rest.split_once("->") {
            returns.extend(idents(cut_at_top(r, &["{"]).trim()));
        }
        return SigTypes { params, returns };
    }
    let ret = match lang {
        Lang::Rust | Lang::Python => rest.split_once("->").map(|(_, r)| r),
        Lang::TypeScript | Lang::CLike => rest.trim_start().strip_prefix(':'),
    };
    let returns = ret
        .map(|r| {
            let r = cut_at_top(r, &["{", "=>", " where "]);
            idents(r.trim().trim_end_matches(':'))
        })
        .unwrap_or_default();
    SigTypes { params, returns }
}

/// Type names in a field's declared type (`pub user: User`, `user?: User;`,
/// `user: Mapped[User] = relationship()`, `private final User user`).
pub fn of_field(sig: &str, lang: Lang) -> Vec<String> {
    let ty = if lang == Lang::CLike { before_name(sig) } else { annotation(sig) };
    ty.map(idents).unwrap_or_default()
}

/// The type in a C-family declaration `Type name` or `Type name = value`:
/// everything before the last word, without a default value. `None` when
/// there's only one word (an unnamed parameter, `void`).
fn before_name(p: &str) -> Option<&str> {
    let p = match find_top(p, '=') {
        Some(e) => &p[..e],
        None => p,
    };
    let p = p.trim().trim_end_matches(';').trim_end_matches("[]").trim_end();
    let cut = p.rfind(|c: char| !is_word(c))?;
    let ty = p[..=cut].trim();
    (!ty.is_empty()).then_some(ty)
}

/// The `(` that opens `short`'s parameter list: after the name (and any
/// generics), or after `name = ` for arrow functions.
fn params_start(sig: &str, short: &str, lang: Lang) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = sig[from..].find(short).map(|i| i + from) {
        let before = sig[..i].chars().next_back();
        let end = i + short.len();
        let after = sig[end..].chars().next();
        from = end;
        if before.is_some_and(is_word) || after.is_some_and(is_word) {
            continue;
        }
        // Python decorators come first; the def follows them.
        if lang == Lang::Python && !sig[..i].trim_end().ends_with("def") {
            continue;
        }
        let mut j = end;
        let rest = sig[j..].trim_start();
        j = sig.len() - rest.len();
        if rest.starts_with('<') {
            j = matching(sig, j, lang)? + 1;
        }
        let rest = sig[j..].trim_start();
        let rest = rest
            .strip_prefix('=')
            .or_else(|| rest.strip_prefix(':').map(|r| r.split_once('=').map_or(r, |(_, b)| b)))
            .map_or(rest, |r| r.trim_start().trim_start_matches("async").trim_start());
        let j = sig.len() - rest.len();
        if rest.starts_with('<') {
            let k = matching(sig, j, lang)? + 1;
            return sig[k..].find('(').map(|p| p + k);
        }
        if rest.starts_with('(') {
            return Some(j);
        }
    }
    None
}

/// The type after a parameter's or field's first top-level `:`, without a
/// default value.
fn annotation(p: &str) -> Option<&str> {
    let i = find_top(p, ':')?;
    let ty = &p[i + 1..];
    Some(match find_top(ty, '=') {
        Some(e) if !ty[e..].starts_with("=>") => &ty[..e],
        _ => ty,
    }
    .trim()
    .trim_end_matches(';'))
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Every identifier in a type expression. Callers keep the ones that name a
/// type symbol, so keywords and builtins drop out there.
fn idents(ty: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in ty.chars().chain(std::iter::once(' ')) {
        if is_word(c) {
            cur.push(c);
        } else if !cur.is_empty() {
            if !cur.starts_with(|c: char| c.is_ascii_digit()) && !out.contains(&cur) {
                out.push(cur.clone());
            }
            cur.clear();
        }
    }
    out
}

fn opens(c: u8) -> bool {
    matches!(c, b'(' | b'[' | b'{' | b'<')
}

fn closes(c: u8) -> bool {
    matches!(c, b')' | b']' | b'}' | b'>')
}

/// `<` and `>` are brackets except in `=>`, `->`, `>=`, `<=`.
fn bracket(b: &[u8], i: usize) -> Option<bool> {
    let c = b[i];
    if c == b'>' && i > 0 && matches!(b[i - 1], b'=' | b'-') {
        return None;
    }
    if (c == b'<' || c == b'>') && b.get(i + 1) == Some(&b'=') {
        return None;
    }
    if opens(c) {
        Some(true)
    } else if closes(c) {
        Some(false)
    } else {
        None
    }
}

/// The index of the bracket closing the one at `open`.
fn matching(s: &str, open: usize, lang: Lang) -> Option<usize> {
    let b = s.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    for i in open..b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        if matches!(c, b'"' | b'\'' | b'`') && i > open {
            // A Rust lifetime (`'a`) isn't a quote.
            let lifetime = lang == Lang::Rust
                && c == b'\''
                && b.get(i + 1).is_some_and(|n| n.is_ascii_alphabetic())
                && b.get(i + 2) != Some(&b'\'');
            if !lifetime {
                quote = Some(c);
            }
            continue;
        }
        match bracket(b, i) {
            Some(true) => depth += 1,
            Some(false) => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            None => {}
        }
    }
    None
}

/// Positions of `sep` outside brackets and quotes.
fn top_positions(s: &str, sep: char) -> Vec<usize> {
    let b = s.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut out = Vec::new();
    for (i, &c) in b.iter().enumerate() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        if matches!(c, b'"' | b'`') {
            quote = Some(c);
            continue;
        }
        match bracket(b, i) {
            Some(true) => depth += 1,
            Some(false) => depth -= 1,
            None if depth == 0 && c == sep as u8 => out.push(i),
            None => {}
        }
    }
    out
}

fn find_top(s: &str, sep: char) -> Option<usize> {
    top_positions(s, sep).first().copied()
}

fn split_top(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    for i in top_positions(s, sep) {
        out.push(&s[start..i]);
        start = i + 1;
    }
    out.push(&s[start..]);
    out.retain(|p| !p.trim().is_empty());
    out
}

/// `s` up to the first top-level occurrence of any of `stops`.
fn cut_at_top<'a>(s: &'a str, stops: &[&str]) -> &'a str {
    let b = s.as_bytes();
    let mut depth = 0i32;
    for i in 0..b.len() {
        if depth == 0 && stops.iter().any(|p| s[i..].starts_with(p)) {
            return &s[..i];
        }
        match bracket(b, i) {
            Some(true) => depth += 1,
            Some(false) => depth -= 1,
            None => {}
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(sig: &str, name: &str, lang: Lang) -> (Vec<String>, Vec<String>) {
        let t = of_function(sig, name, lang);
        (t.params, t.returns)
    }
    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn rust() {
        assert_eq!(
            f("pub fn init(dir: &Path) -> Result<(Project, InitOutcome)>", "Project.init", Lang::Rust),
            (v(&["Path"]), v(&["Result", "Project", "InitOutcome"]))
        );
        assert_eq!(
            f("fn get<'a>(&'a self, id: &str, m: HashMap<K, V>) -> Option<&'a Row>", "get", Lang::Rust),
            (v(&["str", "HashMap", "K", "V"]), v(&["Option", "a", "Row"]))
        );
        assert_eq!(f("fn run(&mut self)", "run", Lang::Rust), (v(&[]), v(&[])));
    }

    #[test]
    fn python() {
        assert_eq!(
            f("@router.get(\"/x\", response_model=Out) def list_items(db: Session = Depends(get_db), q: str | None = None) -> list[ItemRead]:", "list_items", Lang::Python),
            (v(&["Session", "str", "None"]), v(&["list", "ItemRead"]))
        );
        assert_eq!(f("def go(self, x):", "Svc.go", Lang::Python), (v(&[]), v(&[])));
    }

    #[test]
    fn typescript() {
        assert_eq!(
            f("async findOne(@Param('id') id: string, opts?: FindOptions<User>): Promise<User | null>", "Svc.findOne", Lang::TypeScript),
            (v(&["string", "FindOptions", "User"]), v(&["Promise", "User", "null"]))
        );
        assert_eq!(
            f("const make = async ({ a, b }: MakeArgs): Promise<Made> => {", "make", Lang::TypeScript),
            (v(&["MakeArgs"]), v(&["Promise", "Made"]))
        );
        assert_eq!(
            f("export function id<T extends Base>(x: T): T", "id", Lang::TypeScript),
            (v(&["T"]), v(&["T"]))
        );
        assert_eq!(f("const LIMIT = 5", "LIMIT", Lang::TypeScript), (v(&[]), v(&[])));
    }

    #[test]
    fn c_like() {
        assert_eq!(
            f("@Override public List<User> findAll(Pageable page, final String q)", "Repo.findAll", Lang::CLike),
            (v(&["Pageable", "final", "String"]), v(&["Override", "public", "List", "User"]))
        );
        assert_eq!(f("public async Task<User?> Get(int id = 0)", "Svc.Get", Lang::CLike), (v(&["int"]), v(&["public", "async", "Task", "User"])));
        assert_eq!(f("static struct node *find(const struct list *l, int)", "find", Lang::CLike), (v(&["const", "struct", "list"]), v(&["static", "struct", "node"])));
        assert_eq!(f("auto Repo::get(Id id) -> std::optional<Row>", "Repo.get", Lang::CLike), (v(&["Id"]), v(&["auto", "Repo", "std", "optional", "Row"])));
    }

    #[test]
    fn fields() {
        assert_eq!(of_field("pub root: PathBuf", Lang::Rust), v(&["PathBuf"]));
        assert_eq!(of_field("private readonly repo: Repository<User>;", Lang::Rust), v(&["Repository", "User"]));
        assert_eq!(of_field("owner: Mapped[User] = relationship(back_populates=\"x\")", Lang::Rust), v(&["Mapped", "User"]));
        assert_eq!(of_field("count = 0", Lang::Rust), v(&[]));
        assert_eq!(of_field("private final List<User> users", Lang::CLike), v(&["private", "final", "List", "User"]));
        assert_eq!(of_field("struct node *next", Lang::CLike), v(&["struct", "node"]));
    }
}
