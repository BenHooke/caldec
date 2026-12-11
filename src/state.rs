//! Tracked file state: content hashes, persistence, and change detection.

use crate::project::Project;
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::ErrorKind;
use std::time::{SystemTime, UNIX_EPOCH};

/// Internal path (relative to `.caldec/`) of the file state record.
pub const STATE_FILE: &str = "files";
const HEADER: &str = "caldec-files 2";
/// Still readable (no modification times), so upgrading doesn't re-index.
const HEADER_V1: &str = "caldec-files 1";

/// A file modified this recently isn't trusted by its timestamp: another
/// write in the same clock tick would leave it unchanged ("racy" timestamps).
const RACY_NS: u128 = 2_000_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRecord {
    pub hash: String,
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch; 0 = unknown, so
    /// the file is always re-hashed. Only a shortcut: changes are decided by
    /// `hash` and `size`.
    pub mtime_ns: u64,
}

impl FileRecord {
    fn same_content(&self, other: &FileRecord) -> bool {
        self.hash == other.hash && self.size == other.size
    }
}

/// Project-relative path -> record. Ordered for deterministic output.
pub type FileState = BTreeMap<String, FileRecord>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Added(String),
    Modified(String),
    Deleted(String),
    Renamed { from: String, to: String },
}

impl Change {
    fn sort_key(&self) -> &str {
        match self {
            Change::Added(p) | Change::Modified(p) | Change::Deleted(p) => p,
            Change::Renamed { to, .. } => to,
        }
    }
}

/// Record every file in `files` (project-relative paths). A file whose size
/// and modification time match its record in `previous` keeps that hash
/// without being read; every other file is hashed.
///
/// A file that can't be opened is left out and reported in the second value:
/// one unreadable file must not stop every command. Entries that aren't
/// regular files, or are gone by now, are left out silently. (Sandboxes such
/// as Claude Code's mask files like `.bash_profile` with a device node.)
pub fn scan(
    project: &Project,
    files: &[String],
    previous: &FileState,
) -> Result<(FileState, Vec<String>)> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    // A stat per file (and a hash per changed one), on all cores.
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(16);
    let chunk = files.len().div_ceil(threads).max(1);
    let parts: Vec<Result<Vec<(String, Recorded)>>> = std::thread::scope(|scope| {
        let workers: Vec<_> = files
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    part.iter()
                        .map(|rel| Ok((rel.clone(), record(project, rel, previous, now)?)))
                        .collect()
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().expect("scan thread panicked"))
            .collect()
    });
    let mut state = FileState::new();
    let mut warnings = Vec::new();
    for part in parts {
        for (rel, recorded) in part? {
            match recorded {
                Recorded::File(r) => {
                    state.insert(rel, r);
                }
                Recorded::Unreadable => warnings.push(format!("{rel}: not readable, skipped")),
                Recorded::NotAFile => {}
            }
        }
    }
    Ok((state, warnings))
}

enum Recorded {
    File(FileRecord),
    Unreadable,
    NotAFile,
}

/// `rel`'s record: the previous one if its size and modification time still
/// match, else a fresh hash.
fn record(project: &Project, rel: &str, previous: &FileState, now: u128) -> Result<Recorded> {
    let path = project.root().join(rel);
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() => m,
        Ok(_) => return Ok(Recorded::NotAFile),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Recorded::NotAFile),
        Err(e) => return Err(e).with_context(|| format!("cannot inspect {}", path.display())),
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    // Too recent to trust next time: store "unknown" so it's re-hashed.
    let mtime_ns = if mtime == 0 || now.saturating_sub(mtime) < RACY_NS {
        0
    } else {
        u64::try_from(mtime).unwrap_or(0)
    };
    if let Some(prev) = previous.get(rel)
        && prev.mtime_ns != 0
        && prev.mtime_ns == mtime_ns
        && prev.size == meta.len()
    {
        return Ok(Recorded::File(prev.clone()));
    }
    let mut f = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::PermissionDenied => return Ok(Recorded::Unreadable),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Recorded::NotAFile),
        Err(e) => return Err(e).with_context(|| format!("cannot open {}", path.display())),
    };
    let mut hasher = blake3::Hasher::new();
    let size = std::io::copy(&mut f, &mut hasher)
        .with_context(|| format!("cannot read {}", path.display()))?;
    Ok(Recorded::File(FileRecord {
        hash: hasher.finalize().to_hex().to_string(),
        size,
        mtime_ns,
    }))
}

/// Load the last saved state. Empty if the project has never been indexed.
pub fn load(project: &Project) -> Result<FileState> {
    match project.read_internal(STATE_FILE)? {
        None => Ok(FileState::new()),
        Some(bytes) => {
            let text = String::from_utf8(bytes).context("state file is not UTF-8")?;
            parse(&text)
        }
    }
}

pub fn save(project: &Project, state: &FileState) -> Result<()> {
    project.write_internal(STATE_FILE, serialize(state).as_bytes())
}

/// Format: a header line, then one `hash\tsize\tmtime_ns\tpath` line per file.
pub fn serialize(state: &FileState) -> String {
    let mut out = format!("{HEADER}\n");
    for (path, r) in state {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            r.hash, r.size, r.mtime_ns, path
        ));
    }
    out
}

pub fn parse(text: &str) -> Result<FileState> {
    let mut lines = text.lines();
    let v2 = match lines.next() {
        Some(HEADER) => true,
        Some(HEADER_V1) => false,
        _ => bail!("state file has an unknown format (expected header {HEADER:?})"),
    };
    let mut state = FileState::new();
    for (i, line) in lines.enumerate() {
        let mut fields = line.splitn(if v2 { 4 } else { 3 }, '\t');
        let hash = fields.next();
        let size = fields.next();
        let mtime = if v2 { fields.next() } else { Some("0") };
        let (Some(hash), Some(size), Some(mtime), Some(path)) = (hash, size, mtime, fields.next())
        else {
            bail!("state file line {} is malformed", i + 2);
        };
        let size = size
            .parse()
            .with_context(|| format!("state file line {}: bad size", i + 2))?;
        let mtime_ns = mtime
            .parse()
            .with_context(|| format!("state file line {}: bad mtime", i + 2))?;
        state.insert(
            path.to_string(),
            FileRecord {
                hash: hash.to_string(),
                size,
                mtime_ns,
            },
        );
    }
    Ok(state)
}

/// Compare two states. A deleted and an added file with identical non-empty
/// content are reported as a rename.
pub fn diff(old: &FileState, new: &FileState) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut added = Vec::new();
    // hash -> deleted paths with that content, in path order
    let mut deleted: HashMap<&str, Vec<&str>> = HashMap::new();

    for (path, rec) in new {
        match old.get(path) {
            None => added.push(path.as_str()),
            Some(prev) if !prev.same_content(rec) => changes.push(Change::Modified(path.clone())),
            Some(_) => {}
        }
    }
    for (path, rec) in old {
        if !new.contains_key(path) {
            deleted.entry(rec.hash.as_str()).or_default().push(path);
        }
    }
    for v in deleted.values_mut() {
        v.reverse(); // so pop() yields the first path
    }

    for path in added {
        let rec = &new[path];
        let from = (rec.size > 0)
            .then(|| deleted.get_mut(rec.hash.as_str()).and_then(|v| v.pop()))
            .flatten();
        match from {
            Some(from) => changes.push(Change::Renamed {
                from: from.to_string(),
                to: path.to_string(),
            }),
            None => changes.push(Change::Added(path.to_string())),
        }
    }
    for paths in deleted.into_values() {
        changes.extend(paths.into_iter().map(|p| Change::Deleted(p.to_string())));
    }

    changes.sort_by(|a, b| a.sort_key().cmp(b.sort_key()));
    changes
}
