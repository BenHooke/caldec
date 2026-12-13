# Caldec

A token-efficient context compiler for coding agents. Caldec indexes a
codebase's structure (symbols, imports, calls) so an agent can ask "where is
X, who calls it, what does this file contain?" and get exact line ranges back
in a fraction of the tokens that grepping and reading files would take.

**Languages:** TypeScript, Rust and Python today, with more to come.

**Note:** Caldec is currently built for Claude Code, an agent-agnostic MCP server is planned for the future.

## Installation

### Requirements

- **Rust 1.85+** (edition 2024). Install with [rustup](https://rustup.rs), or update with `rustup update`.
- **A C compiler**, because the tree-sitter parsers are built from C:
  - Linux: `gcc` or `clang` (e.g. `sudo apt install build-essential`, `sudo pacman -S base-devel`)
  - macOS: Xcode Command Line Tools (`xcode-select --install`)

### Linux & Mac

There's no install step yet: build the debug binary and point an alias at it.
The alias goes in your shell's config file, which depends on your shell (bash,
zsh, fish, etc.). Not sure which you use? Run `echo $SHELL`.

```sh
git clone https://github.com/BenHooke/caldec.git caldec && cd caldec
cargo build
echo "alias caldec='$PWD/target/debug/caldec'" >> ~/.bashrc   # Linux (bash)
echo "alias caldec='$PWD/target/debug/caldec'" >> ~/.zshrc    # macOS (zsh, the default)
```

For fish, use `~/.config/fish/config.fish` instead. Open a new terminal (or
`source` the file). After pulling changes, run `cargo build` again; the alias
keeps working.

Coding agents run commands in their own shell, which may not load your aliases.
If yours can't find `caldec`, symlink the binary onto your `PATH` instead:
`ln -s "$PWD/target/debug/caldec" ~/.local/bin/caldec` (make sure
`~/.local/bin` is on your `PATH`; on macOS you may need to create it).

### Windows

**Option 1 (Recommended):** Install Linux.

**Option 2 (Easier):** Use WSL2, untested: see [`docs/caldec_on_windows.md`](docs/caldec_on_windows.md).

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

Treat this as an early signal, not a guarantee: a handful of repos, few runs
per task, and results vary from run to run and between Claude Code versions.
Your results will vary with your codebase, model and task.

## Try it

From the root of a project in a supported language:

```sh
caldec init                 # creates .caldec/ and the agent instructions
caldec query                # overview: directories, most-used symbols, packages
caldec query src/main.rs    # a file: symbols with line ranges, imports, users
caldec query Parser         # a symbol: definition, callers, callees
```

That's all the setup an agent needs: `caldec init` writes an `AGENTS.md`
section and a Claude Code skill that tell it to use Caldec. Output reference:
[`docs/output_formats.md`](docs/output_formats.md).

To remove Caldec from a project: delete `.caldec/` and
`.claude/skills/caldec/`, and the section between the `caldec:begin` and
`caldec:end` markers in `AGENTS.md`.

## Measure it on your own project

If you're feeling generous, I would love to see how Caldec performs on your own
projects, you can follow our benchmarking guide below and send the results to
<ben.caldec@gmail.com>, thank you in advance!

See [`docs/benchmarking.md`](docs/benchmarking.md).

---

**Status: early development.** Formats and commands may change without notice.
Supported files: TypeScript (`.ts`, `.tsx`, `.mts`, `.cts`), Rust (`.rs`) and
Python (`.py`, `.pyi`); files in other languages are tracked but not indexed.
Caldec leaves your code alone unless asked (`caldec apply` and `caldec rename`
edit files when called): otherwise it writes only its own `.caldec/` folder
and, on `caldec init`, the `AGENTS.md` section and
`.claude/skills/caldec/SKILL.md` (skip those with `--no-agent-files`).
