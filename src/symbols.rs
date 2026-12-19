//! Per-file storage of extracted facts under `.caldec/index/files/<path>.sym`:
//! symbols, imports, call sites, and the default export.

use crate::lang::{Call, ExportAlias, Import, ImportName, Kind, MemberType, Parsed, Symbol};
use crate::project::{InternalReader, Project};
use anyhow::{Context, Result, bail};

const HEADER: &str = "caldec-sym 3";
/// Bump when the stored format or extraction changes; forces a full re-parse.
pub const INDEX_VERSION: &str = "11";
const VERSION_FILE: &str = "index/version";

fn sym_path(source: &str) -> String {
    format!("index/files/{source}.sym")
}

pub fn save(project: &Project, source: &str, parsed: &Parsed) -> Result<()> {
    project.write_internal(&sym_path(source), serialize(parsed).as_bytes())
}

/// Stored facts for `source`, or `None` if it isn't indexed.
/// `error_lines` is always empty: it isn't persisted.
pub fn load(project: &Project, source: &str) -> Result<Option<Parsed>> {
    load_with(&mut project.reader(), source)
}

/// [`load`] through a shared reader, for loading many files.
pub fn load_with(reader: &mut InternalReader, source: &str) -> Result<Option<Parsed>> {
    let Some(bytes) = reader.read(&sym_path(source))? else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes).context("symbol file is not UTF-8")?;
    parse(&text)
        .with_context(|| format!("bad symbol file for {source}"))
        .map(Some)
}

pub fn remove(project: &Project, source: &str) -> Result<()> {
    project.remove_internal(&sym_path(source))
}

pub fn is_current(project: &Project) -> Result<bool> {
    Ok(project.read_internal(VERSION_FILE)?.as_deref() == Some(INDEX_VERSION.as_bytes()))
}

pub fn mark_current(project: &Project) -> Result<()> {
    project.write_internal(VERSION_FILE, INDEX_VERSION.as_bytes())
}

/// Format: a header line, then one record per line. The first field says
/// what the record is:
///
/// - a kind code (`fn`, `class`, ...): a symbol, see [`symbol_line`]
/// - `imp\tline\tflags\tnames\tsource`: an import or re-export
/// - `exp\tlocal\texported`: a local `export { local as exported }`
/// - `mtype\tClass.member\tType`: the declared type of a class member
/// - `call\tline\tcaller\tcallee`: a call site
/// - `dflt\tname`: the default export
pub fn serialize(parsed: &Parsed) -> String {
    let mut out = format!("{HEADER}\n");
    for s in &parsed.symbols {
        out.push_str(&symbol_line(s));
        out.push('\n');
    }
    for i in &parsed.imports {
        let mut flags = String::new();
        if i.reexport {
            flags.push('r');
        }
        if i.type_only {
            flags.push('t');
        }
        if flags.is_empty() {
            flags.push('-');
        }
        let names: Vec<String> = i
            .names
            .iter()
            .map(|n| match n.imported == n.local {
                true => n.imported.clone(),
                false => format!("{}:{}", n.imported, n.local),
            })
            .collect();
        out.push_str(&format!(
            "imp\t{}\t{flags}\t{}\t{}\n",
            i.line,
            names.join(","),
            clean(&i.source)
        ));
    }
    for e in &parsed.export_aliases {
        out.push_str(&format!(
            "exp\t{}\t{}\n",
            clean(&e.local),
            clean(&e.exported)
        ));
    }
    for m in &parsed.member_types {
        out.push_str(&format!(
            "mtype\t{}\t{}\n",
            clean(&m.member),
            clean(&m.type_name)
        ));
    }
    for c in &parsed.calls {
        let caller = c.caller.as_deref().unwrap_or("-");
        out.push_str(&format!(
            "call\t{}\t{}\t{}\n",
            c.line,
            clean(caller),
            clean(&c.callee)
        ));
    }
    if let Some(d) = &parsed.default_export {
        out.push_str(&format!("dflt\t{}\n", clean(d)));
    }
    out
}

/// `kind\tname\texported(x|-)\tline_start-line_end\tbyte_start-byte_end\tsignature`
pub fn symbol_line(s: &Symbol) -> String {
    format!(
        "{}\t{}\t{}\t{}-{}\t{}-{}\t{}",
        s.kind.code(),
        clean(&s.name),
        if s.exported { "x" } else { "-" },
        s.lines.0,
        s.lines.1,
        s.bytes.0,
        s.bytes.1,
        clean(&s.signature),
    )
}

pub fn parse(text: &str) -> Result<Parsed> {
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        bail!("unknown format (expected header {HEADER:?})");
    }
    let mut parsed = Parsed::default();
    for (i, line) in lines.enumerate() {
        parse_line(line, &mut parsed).with_context(|| format!("line {} is malformed", i + 2))?;
    }
    Ok(parsed)
}

fn parse_line(line: &str, out: &mut Parsed) -> Result<()> {
    let tag = line.split('\t').next().unwrap_or("");
    match tag {
        "imp" => {
            let f: Vec<&str> = line.splitn(5, '\t').collect();
            let [_, num, flags, names, source] = f[..] else {
                bail!("wrong field count")
            };
            let names = names
                .split(',')
                .filter(|n| !n.is_empty())
                .map(|n| {
                    let (imported, local) = n.split_once(':').unwrap_or((n, n));
                    ImportName {
                        imported: imported.to_string(),
                        local: local.to_string(),
                    }
                })
                .collect();
            out.imports.push(Import {
                line: num.parse()?,
                source: source.to_string(),
                names,
                reexport: flags.contains('r'),
                type_only: flags.contains('t'),
            });
        }
        "call" => {
            let f: Vec<&str> = line.splitn(4, '\t').collect();
            let [_, num, caller, callee] = f[..] else {
                bail!("wrong field count")
            };
            out.calls.push(Call {
                line: num.parse()?,
                caller: (caller != "-").then(|| caller.to_string()),
                callee: callee.to_string(),
            });
        }
        "exp" | "mtype" => {
            let f: Vec<&str> = line.splitn(3, '\t').collect();
            let [_, a, b] = f[..] else {
                bail!("wrong field count")
            };
            let (a, b) = (a.to_string(), b.to_string());
            match tag {
                "exp" => out.export_aliases.push(ExportAlias {
                    local: a,
                    exported: b,
                }),
                _ => out.member_types.push(MemberType {
                    member: a,
                    type_name: b,
                }),
            }
        }
        "dflt" => {
            let (_, name) = line.split_once('\t').context("wrong field count")?;
            out.default_export = Some(name.to_string());
        }
        _ => out.symbols.push(parse_symbol(line)?),
    }
    Ok(())
}

fn parse_symbol(line: &str) -> Result<Symbol> {
    let f: Vec<&str> = line.splitn(6, '\t').collect();
    let [kind, name, flag, lines, bytes, signature] = f[..] else {
        bail!("wrong field count")
    };
    Ok(Symbol {
        kind: Kind::from_code(kind).context("unknown kind")?,
        name: name.to_string(),
        exported: flag == "x",
        lines: range(lines)?,
        bytes: range(bytes)?,
        signature: signature.to_string(),
    })
}

fn range(s: &str) -> Result<(usize, usize)> {
    let (a, b) = s.split_once('-').context("bad range")?;
    Ok((a.parse()?, b.parse()?))
}

/// Tabs and newlines would break the line format.
fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}
