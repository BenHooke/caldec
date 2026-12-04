//! `.caldec/index/deps`: what each file's resolution depended on, so the next
//! run knows which files a change affects.

use super::build::FileDeps;
use crate::project::Project;
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const DEPS_FILE: &str = "index/deps";
const HEADER: &str = "caldec-deps 1";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Deps {
    /// Every resolved file with an adapter, and what it depended on.
    pub files: BTreeMap<String, FileDeps>,
    /// Config files resolvers read. A change to any of them forces a full rebuild.
    pub configs: BTreeSet<String>,
    /// Resolver warnings, kept until the configs change and they're recomputed.
    pub warnings: Vec<String>,
}

pub fn save(project: &Project, deps: &Deps) -> Result<()> {
    project.write_internal(DEPS_FILE, serialize(deps).as_bytes())
}

/// The stored dependencies, or `None` if there are none yet.
pub fn load(project: &Project) -> Result<Option<Deps>> {
    let Some(bytes) = project.read_internal(DEPS_FILE)? else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes).context("deps file is not UTF-8")?;
    parse(&text).context("bad deps file").map(Some)
}

/// Format: a header line, then one record per line:
///
/// - `f\tfile\tunresolved[\tdep...]`: a resolved file
/// - `c\tpath`: a config file read by a resolver
/// - `w\tmessage`: a resolver warning
pub fn serialize(deps: &Deps) -> String {
    let mut out = format!("{HEADER}\n");
    for (file, d) in &deps.files {
        out.push_str(&format!("f\t{file}\t{}", d.unresolved));
        for dep in &d.deps {
            out.push('\t');
            out.push_str(dep);
        }
        out.push('\n');
    }
    for c in &deps.configs {
        out.push_str(&format!("c\t{c}\n"));
    }
    for w in &deps.warnings {
        out.push_str(&format!("w\t{}\n", w.replace(['\t', '\n', '\r'], " ")));
    }
    out
}

pub fn parse(text: &str) -> Result<Deps> {
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        bail!("unknown format (expected header {HEADER:?})");
    }
    let mut deps = Deps::default();
    for (i, line) in lines.enumerate() {
        let mut fields = line.split('\t');
        match fields.next() {
            Some("f") => {
                let (Some(file), Some(unresolved)) = (fields.next(), fields.next()) else {
                    bail!("line {} is malformed", i + 2);
                };
                let unresolved = unresolved
                    .parse()
                    .with_context(|| format!("line {}: bad unresolved count", i + 2))?;
                let file_deps = FileDeps {
                    unresolved,
                    deps: fields.map(str::to_string).collect(),
                };
                deps.files.insert(file.to_string(), file_deps);
            }
            Some("c") => match fields.next() {
                Some(path) => {
                    deps.configs.insert(path.to_string());
                }
                None => bail!("line {} is malformed", i + 2),
            },
            Some("w") => match line.split_once('\t') {
                Some((_, message)) => deps.warnings.push(message.to_string()),
                None => bail!("line {} is malformed", i + 2),
            },
            _ => bail!("line {}: unknown record", i + 2),
        }
    }
    Ok(deps)
}
