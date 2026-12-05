# Caldec

A token-efficient context compiler for coding agents. Caldec indexes a
codebase's structure (symbols, imports, calls) so an agent can ask "where is
X, who calls it, what does this file contain?" and get exact line ranges back
in a fraction of the tokens that grepping and reading files would take.

**Languages:** TypeScript, Rust and Python today, with more to come.

> **Status: early development.**
> - **Supported languages:** TypeScript (`.ts`, `.tsx`, `.mts`, `.cts`), Rust (`.rs`) and Python (`.py`, `.pyi`). Files in other languages are tracked but not yet indexed.
> - **Read-only** toward your code. It writes only its own `.caldec/` folder and,
>   on `caldec init`, an `AGENTS.md` section and `.claude/skills/caldec/SKILL.md`
>   (skip those with `--no-agent-files`).
> - Formats and commands may change without notice. Output reference: [`output_formats.md`](output_formats.md).

## Early benchmarks

Fresh Claude Code agents answered the same code-exploration questions with
and without Caldec, 5 runs each (900 runs in all, December 2026). The agents
weren't told about Caldec; they found it through what `caldec init` sets up.

| Repo | Language | Files | Questions | Cost change, Sonnet | Cost change, Haiku |
|---|---|---|---|---|---|
| [twentyhq/twenty](https://github.com/twentyhq/twenty) | TypeScript | ~48,000 | 7 | **−21%** | **−23%** |
| A Next.js + FastAPI app | Python | ~1,150 | 5 | **−33%** | **−19%** |
| A FastAPI + React app | Python | ~130 | 5 | **−31%** | **−8%** |
| A small Django site | Python | ~30 | 2 | **−4%** | **−14%** |
| A Rust + SvelteKit app | Rust | ~375 | 5 | **−32%** | **−26%** |
| Caldec itself | Rust | ~35 | 5 | **−27%** | **−27%** |
| A small Rust TUI | Rust | ~10 | 2 | **−16%** | **−23%** |
| **All 7 (average)** | | | 31 | **−26%** | **−21%** |

Accuracy stayed the same: 100% for Sonnet with and without Caldec, 99.5% →
99.6% for Haiku. Agents read 40–50% less tool output. Caldec's own output and
instructions account for 14–17% of what remains, and are already counted
in the figures above.

Treat this as a promising early signal, not a guarantee. Caldec is still in
early development and testing: these are a handful of repos and a small set of
read-only tasks, and results vary from run to run. Your results will vary with
your codebase, model and task.

## Requirements

- **Rust 1.85+** (edition 2024). Install with [rustup](https://rustup.rs), or update with `rustup update`.
- **A C compiler**, because the tree-sitter parsers are built from C:
  - Linux: `gcc` or `clang` (e.g. `sudo apt install build-essential`, `sudo pacman -S base-devel`)
  - macOS: Xcode Command Line Tools (`xcode-select --install`)

## Build and set up the alias

There's no install step yet: build the debug binary and point an alias at it.

```sh
git clone <this repo> caldec && cd caldec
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
caldec status               # files changed since the last index
```

`query` refreshes the index itself, and paths work from any subdirectory. Add
`--all` to expand a summarized list. To use it with an agent (Claude Code,
Codex, etc.), just run `caldec init`: the generated `AGENTS.md` section and
skill tell the agent to reach for `caldec query` first.

To remove Caldec from a project: delete `.caldec/` and
`.claude/skills/caldec/`, and the section between the `caldec:begin` and
`caldec:end` markers in `AGENTS.md`.
