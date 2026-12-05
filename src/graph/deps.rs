//! `.caldec/index/deps`: what each file's resolution depended on, so the next
//! run knows which files a change affects.
//!
//! Every dependency key is stored once and files refer to keys by number. In
//! a monorepo most files import from a few barrels that re-export hundreds of
//! modules, so the same keys recur in tens of thousands of records: as
//! strings that was hundreds of MB to read and write on every incremental
//! update.

use super::build::FileDeps;
use crate::project::Project;
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub(super) const DEPS_FILE: &str = "index/deps";
const HEADER: &str = "caldec-deps 2";

/// One file's stored record: like [`FileDeps`], with keys as numbers.
#[derive(Debug, Default, Clone)]
pub struct Stored {
    pub unresolved: usize,
    /// Indexes into [`Deps::keys`], sorted.
    ids: Vec<u32>,
}

#[derive(Debug, Default, Clone)]
pub struct Deps {
    /// Every resolved file with an adapter, and what it depended on.
    pub files: BTreeMap<String, Stored>,
    /// Config files resolvers read. A change to any of them forces a full rebuild.
    pub configs: BTreeSet<String>,
    /// Resolver warnings, kept until the configs change and they're recomputed.
    pub warnings: Vec<String>,
    /// Dependency keys ([`super::build::dep_key`]); may hold some no file uses
    /// any more, which [`serialize`] leaves out.
    keys: Vec<String>,
    /// key → index in `keys`, built on the first [`Deps::insert`].
    ids: HashMap<String, u32>,
}

/// Equal when they record the same dependencies, however they're numbered.
impl PartialEq for Deps {
    fn eq(&self, other: &Self) -> bool {
        self.configs == other.configs
            && self.warnings == other.warnings
            && self.files.len() == other.files.len()
            && self.files.iter().all(|(f, s)| {
                other.files.get(f).is_some_and(|o| {
                    s.unresolved == o.unresolved && self.keys_of(s) == other.keys_of(o)
                })
            })
    }
}

impl Eq for Deps {}

impl Deps {
    /// Record (or replace) what resolving `file` depended on.
    pub fn insert(&mut self, file: String, deps: FileDeps) {
        if self.ids.len() != self.keys.len() {
            self.ids = (0u32..)
                .zip(&self.keys)
                .map(|(i, k)| (k.clone(), i))
                .collect();
        }
        let mut ids: Vec<u32> = deps
            .deps
            .into_iter()
            .map(|key| match self.ids.get(&key) {
                Some(&id) => id,
                None => {
                    let id = u32::try_from(self.keys.len()).expect("under 4G keys");
                    self.keys.push(key.clone());
                    self.ids.insert(key, id);
                    id
                }
            })
            .collect();
        ids.sort_unstable();
        let unresolved = deps.unresolved;
        self.files.insert(file, Stored { unresolved, ids });
    }

    /// The keys `file`'s resolution depended on, sorted.
    pub fn keys(&self, file: &str) -> Option<BTreeSet<&str>> {
        self.files.get(file).map(|s| self.keys_of(s))
    }

    fn keys_of(&self, stored: &Stored) -> BTreeSet<&str> {
        stored
            .ids
            .iter()
            .map(|&i| self.keys[i as usize].as_str())
            .collect()
    }

    /// Files that depended on any of `keys`.
    pub fn dependents(&self, keys: &HashSet<&str>) -> HashSet<&str> {
        let ids: HashSet<u32> = (0u32..)
            .zip(&self.keys)
            .filter(|(_, k)| keys.contains(k.as_str()))
            .map(|(i, _)| i)
            .collect();
        if ids.is_empty() {
            return HashSet::new();
        }
        self.files
            .iter()
            .filter(|(_, s)| s.ids.iter().any(|i| ids.contains(i)))
            .map(|(f, _)| f.as_str())
            .collect()
    }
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

/// Format: a header line, then one record per line, keys before files:
///
/// - `k\tkey`: a dependency key; the first is number 0, the next 1, …
/// - `f\tfile\tunresolved[\tkey number...]`: a resolved file
/// - `c\tpath`: a config file read by a resolver
/// - `w\tmessage`: a resolver warning
///
/// Only keys some file uses are written, numbered in order of first use.
pub fn serialize(deps: &Deps) -> String {
    let mut out = format!("{HEADER}\n");
    let mut renumber = vec![u32::MAX; deps.keys.len()];
    let mut used: Vec<u32> = Vec::new();
    for stored in deps.files.values() {
        for &id in &stored.ids {
            if renumber[id as usize] == u32::MAX {
                renumber[id as usize] = u32::try_from(used.len()).expect("under 4G keys");
                used.push(id);
            }
        }
    }
    for &id in &used {
        out.push_str("k\t");
        out.push_str(&deps.keys[id as usize]);
        out.push('\n');
    }
    let mut ids: Vec<u32> = Vec::new();
    for (file, stored) in &deps.files {
        out.push_str(&format!("f\t{file}\t{}", stored.unresolved));
        ids.clear();
        ids.extend(stored.ids.iter().map(|&id| renumber[id as usize]));
        ids.sort_unstable();
        for id in &ids {
            out.push('\t');
            out.push_str(&id.to_string());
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
            Some("k") => match fields.next() {
                Some(key) => deps.keys.push(key.to_string()),
                None => bail!("line {} is malformed", i + 2),
            },
            Some("f") => {
                let (Some(file), Some(unresolved)) = (fields.next(), fields.next()) else {
                    bail!("line {} is malformed", i + 2);
                };
                let unresolved = unresolved
                    .parse()
                    .with_context(|| format!("line {}: bad unresolved count", i + 2))?;
                let ids = fields
                    .map(|id| match id.parse::<u32>() {
                        Ok(id) if (id as usize) < deps.keys.len() => Ok(id),
                        _ => bail!("line {}: bad key number {id:?}", i + 2),
                    })
                    .collect::<Result<Vec<u32>>>()?;
                deps.files
                    .insert(file.to_string(), Stored { unresolved, ids });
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
