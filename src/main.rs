use anyhow::{Context, Result};
use caldec::agents::{self, Outcome};
use caldec::graph;
use caldec::index;
use caldec::project::{AGENT_FILES, InitOutcome, Project};
use caldec::query;
use caldec::state::Change;
use caldec::symbols;
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "caldec", version, about = "Token-efficient context compiler")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Initialize Caldec in the current directory, and write or refresh
    /// AGENTS.md and the caldec skill so coding agents know how to use it
    Init {
        /// Don't write AGENTS.md or .claude/skills/caldec/SKILL.md
        #[arg(long)]
        no_agent_files: bool,
    },
    /// Show files changed since the last index
    Status,
    /// Build or refresh the index
    Index,
    /// Print the indexed symbols of a file
    Symbols {
        /// Source file (relative to the current directory)
        file: PathBuf,
    },
    /// Show project context: an overview, a directory, a file, or a symbol
    Query {
        /// Directory (`src/`), file (`src/a.ts`), symbol (`UserRepo.find`,
        /// `src/a.ts#UserRepo.find`), or any word, optionally followed by a
        /// directory to look in. Omit for a project overview.
        /// Several targets are answered one after another.
        target: Vec<String>,
        /// Don't bring the index up to date first
        #[arg(long)]
        no_refresh: bool,
        /// List every entry instead of summarizing long lists by directory
        #[arg(long)]
        all: bool,
        /// For a symbol: every line a change to it has to touch (definition,
        /// imports, calls), with the line's text
        #[arg(long)]
        sites: bool,
        /// For a symbol: also print its source lines, numbered
        #[arg(long)]
        code: bool,
        /// Accepted out of grep habit: name searches already ignore case
        #[arg(short = 'i', long = "ignore-case", hide = true)]
        _ignore_case: bool,
    },
    /// Apply many line edits at once, read from stdin: `path:N text` replaces
    /// line N, `path:N-M` replaces lines N to M, `path:N+` inserts after line N,
    /// `path:N-` deletes it. Lines after a head, up to the next head, are its
    /// block. Numbers are those before the batch; the edited lines come back
    /// with their new numbers
    Apply,
    /// Rename a symbol at its definition, imports, calls and (when its name
    /// is unique) other mentions, in every indexed file
    Rename {
        /// The symbol, as `caldec query` takes it (`Name` or `file#Name`)
        name: String,
        /// Its new name
        new_name: String,
    },
    /// Print the graph edges into and out of a file and its symbols
    Graph {
        /// Source file (relative to the current directory)
        file: PathBuf,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let cwd = std::env::current_dir()?;
    match cli.command {
        Command::Init { no_agent_files } => {
            let (project, outcome) = Project::init(&cwd)?;
            let verb = match outcome {
                InitOutcome::Created => "initialized",
                InitOutcome::AlreadyInitialized => "already initialized",
            };
            println!("{verb} {}", project.caldec_dir().display());
            if !no_agent_files {
                // One at a time, so an error never hides a file already written.
                // Problems are warnings: the project itself is initialized.
                for &path in AGENT_FILES {
                    let shown = match agents::agents_md_target(&project) {
                        Ok(t) if path == agents::AGENTS_MD && t != path => {
                            format!("{t} ({path} links to it)")
                        }
                        _ => path.to_string(),
                    };
                    match agents::install_one(&project, path) {
                        Ok(Outcome::Created) => println!("created {shown}"),
                        Ok(Outcome::Updated) => println!("updated {shown}"),
                        Ok(Outcome::Unchanged) => println!("unchanged {shown}"),
                        Ok(Outcome::Skipped(reason)) => eprintln!("warning: {reason}"),
                        Err(e) => eprintln!("warning: {path} not written: {e:#}"),
                    }
                }
            }
        }
        Command::Status => {
            let project = Project::discover(&cwd)?;
            let scan = index::scan(&project)?;
            warn(&scan.warnings);
            print_changes(&scan.changes);
            if scan.changes.is_empty() {
                println!("clean ({} files)", scan.current.len());
            }
        }
        Command::Index => {
            let project = Project::discover(&cwd)?;
            let r = index::run(&project)?;
            warn(&r.warnings);
            let full = if r.full { " (full rebuild)" } else { "" };
            println!(
                "indexed {} files, {} changed, parsed {} ({} symbols){full}",
                r.files, r.changed, r.parsed, r.symbols
            );
            if let Some(g) = r.graph {
                println!(
                    "graph: {} imports ({} unresolved), {} refs, {} calls; re-resolved {}/{} files",
                    g.imports, g.unresolved, g.refs, g.calls, g.resolved, g.files
                );
            }
        }
        Command::Symbols { file } => {
            let project = Project::discover(&cwd)?;
            let rel = project_relative(&project, &cwd, &file)?;
            let parsed = symbols::load(&project, &rel)?.with_context(|| {
                format!("not indexed: {rel} (unsupported language, or run `caldec index`)")
            })?;
            for s in &parsed.symbols {
                println!("{}", symbols::symbol_line(s));
            }
        }
        Command::Query {
            target,
            no_refresh,
            all,
            sites,
            code,
            _ignore_case,
        } => {
            let project = Project::discover(&cwd)?;
            if !no_refresh {
                // Cheap when nothing changed, and keeps answers current.
                let r = index::run(&project)?;
                warn_brief(&r.warnings);
            }
            let mut ix = query::Index::load(&project)?;
            let opts = query::Opts { all, sites, code };
            // `caldec query report backend/`: the word, within the directory.
            // So does running it from there, which agents do all the time.
            let here = project.locate(&cwd, ".")?.filter(|d| d != ".").unwrap_or_default();
            let mut target = target;
            let route = |w: &str| query::route_word(w).is_some() && !cwd.join(w).exists();
            ix.scope = match &target[..] {
                [word, dir] if (!word.contains('/') || route(word)) && cwd.join(dir).is_dir() && !ix.names(word) => {
                    let dir = project_relative(&project, &cwd, Path::new(dir))?;
                    target.truncate(1);
                    dir
                }
                _ => here,
            };
            let answer = |arg: Option<&str>| -> Result<String> {
                let target = query::target(&project, &cwd, arg)?;
                query::run(&project, &ix, &target, opts)
            };
            // `caldec query <<'TASK'` ... `TASK`: the task, whole, on stdin
            // (its backticks and apostrophes need no quoting there).
            let piped = if target.is_empty() && !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                piped_stdin().filter(|t| caldec::taskmap::is_task(t))
            } else {
                None
            };
            if let Some(task) = piped {
                show(&caldec::taskmap::run(&project, &ix, &task));
            } else if let [task] = &target[..]
                && caldec::taskmap::is_task(task)
                && !cwd.join(task).exists()
            {
                show(&caldec::taskmap::run(&project, &ix, task));
            } else if target.len() <= 1 {
                show(&answer(target.first().map(String::as_str))?);
            } else {
                // Several targets: one answer each, a failed one doesn't stop the rest.
                let mut failed = 0;
                for (i, arg) in target.iter().enumerate() {
                    if i > 0 {
                        show("\n");
                    }
                    match answer(Some(arg)) {
                        Ok(out) => show(&out),
                        Err(e) => {
                            failed += 1;
                            show(&format!("{arg}: error: {e:#}\n"));
                        }
                    }
                }
                if failed == target.len() {
                    std::process::exit(1);
                }
            }
            ix.leak();
        }
        Command::Apply => {
            let project = Project::discover(&cwd)?;
            let mut batch = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut batch)
                .context("cannot read the batch from stdin")?;
            print!("{}", caldec::apply::run(&project, &batch)?);
        }
        Command::Rename { name, new_name } => {
            let project = Project::discover(&cwd)?;
            print!("{}", caldec::apply::rename(&project, &name, &new_name)?);
        }
        Command::Graph { file } => {
            let project = Project::discover(&cwd)?;
            let rel = project_relative(&project, &cwd, &file)?;
            let edges = graph::load(&project)?.context("no graph yet (run `caldec index`)")?;
            for e in edges.iter().filter(|e| e.touches(&rel)) {
                println!("{}", graph::edge_line(e));
            }
        }
    }
    Ok(())
}

/// Print an answer. Agents pipe them through `head`, which closes the pipe
/// early: that's not an error, and `print!` would panic.
fn show(text: &str) {
    let _ = std::io::Write::write_all(&mut std::io::stdout(), text.as_bytes());
}

/// A user-supplied file path as a project-relative path (see [`Project::locate`]).
fn project_relative(project: &Project, cwd: &Path, arg: &Path) -> Result<String> {
    project
        .locate(cwd, &arg.to_string_lossy())?
        .with_context(|| format!("cannot resolve {}", arg.display()))
}

fn warn(warnings: &[String]) {
    for w in warnings {
        eprintln!("warning: {w}");
    }
}

/// Warnings shown by a query's implicit refresh. Agents read stderr with the
/// answer, and a large refresh (after an upgrade or a pull) can warn about
/// hundreds of files; a few lines say the same.
const QUERY_WARNINGS_MAX: usize = 3;

fn warn_brief(warnings: &[String]) {
    warn(&warnings[..warnings.len().min(QUERY_WARNINGS_MAX)]);
    if warnings.len() > QUERY_WARNINGS_MAX {
        eprintln!(
            "warning: +{} more like these",
            warnings.len() - QUERY_WARNINGS_MAX
        );
    }
}

fn print_changes(changes: &[Change]) {
    for c in changes {
        match c {
            Change::Added(p) => println!("A {p}"),
            Change::Modified(p) => println!("M {p}"),
            Change::Deleted(p) => println!("D {p}"),
            Change::Renamed { from, to } => println!("R {from} -> {to}"),
        }
    }
}

/// What's piped to stdin, if anything arrives. A heredoc is written before
/// the command starts, so its first bytes are there at once; a pipe that is
/// open but idle (an inherited one from a shell) gives nothing, instead of
/// a wait forever for its end.
fn piped_stdin() -> Option<String> {
    use std::io::Read;
    use std::sync::mpsc;
    use std::time::Duration;
    enum Got {
        Started,
        Done(String),
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut first = [0u8; 8192];
        let n = stdin.read(&mut first).unwrap_or(0);
        let mut bytes = first[..n].to_vec();
        if n > 0 {
            let _ = tx.send(Got::Started);
            let _ = stdin.read_to_end(&mut bytes);
        }
        let _ = tx.send(Got::Done(String::from_utf8_lossy(&bytes).into_owned()));
    });
    match rx.recv_timeout(Duration::from_millis(300)).ok()? {
        Got::Done(text) => Some(text),
        Got::Started => match rx.recv().ok()? {
            Got::Done(text) => Some(text),
            Got::Started => None,
        },
    }
}
