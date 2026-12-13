# Caldec

A token-efficient context compiler for coding agents. Caldec indexes a
codebase's structure (symbols, imports, calls) so an agent can ask "where is
X, who calls it, what does this file contain?" and get exact line ranges back
in a fraction of the tokens that grepping and reading files would take.

**Languages:** TypeScript, Rust and Python today, with more to come.

> **Status: early development.**
> - **Supported languages:** TypeScript (`.ts`, `.tsx`, `.mts`, `.cts`), Rust (`.rs`) and Python (`.py`, `.pyi`). Files in other languages are tracked but not yet indexed.
> - **Leaves your code alone** unless asked: `caldec apply` and `caldec rename`
>   edit files when called. Otherwise it writes only its own `.caldec/` folder and,
>   on `caldec init`, an `AGENTS.md` section and `.claude/skills/caldec/SKILL.md`
>   (skip those with `--no-agent-files`).
> - Formats and commands may change without notice. Output reference: [`docs/output_formats.md`](docs/output_formats.md).

## Early benchmarks

Fresh Claude Code agents did the same work with and without Caldec (December
2026, Claude Code 2.1.346). The agents weren't told about Caldec; they found it
through what `caldec init` sets up. Every run was graded automatically.

**Code changes.** Each run is a working session: three features, one after
another, in one conversation. Each feature is checked by hidden tests on the
final code (Sonnet, 5 runs each way, 40 runs).

| Repo | Language | Cost change | Checks passed (without → with) |
|---|---|---|---|
| [healthchecks/healthchecks](https://github.com/healthchecks/healthchecks) (Django) | Python | **−24%** | 100% → 100% |
| A Next.js + FastAPI app | Python | **−16%** | 96.5% → 96.5% |
| A Rust + SvelteKit app | Rust | **−14%** | 100% → 100% |
| A FastAPI + React app | Python | **−10%** | 100% → 100% |
| **All 4** | | **−16%** (average) | 99.2% → 99.2% |

The checks missed in the Next.js + FastAPI app are one and the same, missed
equally with and without Caldec: a feature description that agents read
differently from its test (capping a tag list before or after removing
duplicates).

**Questions about the code** (where is X, what calls it, what would a change
affect), 3 runs each way per question (372 runs):

| Repo | Language | Files | Questions | Sonnet | Haiku |
|---|---|---|---|---|---|
| [twentyhq/twenty](https://github.com/twentyhq/twenty) | TypeScript | ~48,000 | 7 | +9% | **−28%** |
| A Next.js + FastAPI app | Python | ~1,150 | 5 | **−16%** | **−37%** |
| A FastAPI + React app | Python | ~130 | 5 | **−18%** | **−32%** |
| A Rust + SvelteKit app | Rust | ~375 | 5 | **−9%** | **−27%** |
| Caldec itself | Rust | ~35 | 5 | **−31%** | **−34%** |
| **All 5 (average)** | | | 27 | **−13%** | **−32%** |

Two repos had only 2 questions each (6 runs per condition), too few to
measure, so they're left out of the averages. Their results:

| Repo | Language | Files | Questions | Sonnet | Haiku |
|---|---|---|---|---|---|
| A small Django site | Python | ~30 | 2 | +26% | **−19%** |
| A small Rust TUI | Rust | ~10 | 2 | **−26%** | **−22%** |

With them, the averages are −9% (Sonnet) and −30% (Haiku).

Accuracy stayed the same: 99.1% → 99.4% for Sonnet, 99.2% → 98.7% for Haiku.
Caldec's own output and instructions are counted in these figures.

Known weak spot: on questions in the largest repo, Sonnet often starts with
the task map (`caldec query <<'TASK'`, below), which is built for code changes,
and then reads as much as it would have without it. The edit sessions cover
Python and Rust only; TypeScript is covered by the questions alone.

To measure it on your own project, see [`docs/benchmarking.md`](docs/benchmarking.md).

Treat this as an early signal, not a guarantee: a handful of repos, few runs
per task, and results vary from run to run and between Claude Code versions.
Your results will vary with your codebase, model and task.

## Requirements

- **Rust 1.85+** (edition 2024). Install with [rustup](https://rustup.rs), or update with `rustup update`.
- **A C compiler**, because the tree-sitter parsers are built from C:
  - Linux: `gcc` or `clang` (e.g. `sudo apt install build-essential`, `sudo pacman -S base-devel`)
  - macOS: Xcode Command Line Tools (`xcode-select --install`)
  - Windows: through WSL2, untested: see [`docs/caldec_on_windows.md`](docs/caldec_on_windows.md)

## Build and set up the alias

There's no install step yet: build the debug binary and point an alias at it.

```sh
git clone https://github.com/BenHooke/caldec.git caldec && cd caldec
cargo build
echo "alias caldec='$PWD/target/debug/caldec'" >> ~/.bashrc   # Linux (bash)
echo "alias caldec='$PWD/target/debug/caldec'" >> ~/.zshrc    # macOS (zsh, the default)
```

Open a new terminal (or `source` that file). After pulling changes, run
`cargo build` again; the alias keeps working. `cargo test` runs the test suite.

Coding agents run commands in their own shell, which may not load your aliases.
If yours can't find `caldec`, symlink the binary onto your `PATH` instead:
`ln -s "$PWD/target/debug/caldec" ~/.local/bin/caldec` (make sure
`~/.local/bin` is on your `PATH`; on macOS you may need to create it).

## Try it

From the root of a project in a supported language:

```sh
caldec init                 # creates .caldec/ and the agent instructions
caldec index                # first run parses everything; later runs are incremental
caldec query                # overview: directories, most-used symbols, packages
caldec query src/           # a directory
caldec query src/main.rs    # a file: symbols with line ranges, imports, users
caldec query Parser         # a symbol: definition, callers, callees
caldec query parse          # no exact match: searches names containing it
caldec query --sites Parser # every line to change before editing or renaming it
caldec status               # files changed since the last index
```

For a new task, paste the task itself: Caldec answers with one map of the code
it most likely touches, with line ranges to read.

```sh
caldec query <<'TASK'
Add an optional `nickname` field to users, returned by the profile API
TASK
```

`caldec apply` makes several line edits in one call and prints the edited
lines with their new numbers (format: `caldec apply --help`).

`query` refreshes the index itself, and paths work from any subdirectory. Add
`--all` to expand a summarized list. To use it with an agent (Claude Code,
Codex, etc.), just run `caldec init`: the generated `AGENTS.md` section and
skill tell the agent to reach for `caldec query` first.

To remove Caldec from a project: delete `.caldec/` and
`.claude/skills/caldec/`, and the section between the `caldec:begin` and
`caldec:end` markers in `AGENTS.md`.
