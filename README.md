# Caldec

A token-efficient context compiler for coding agents. Caldec indexes a
codebase's structure (symbols, imports, calls) so an agent can ask "where is
X, who calls it, what does this file contain?" and get exact line ranges back
in a fraction of the tokens that grepping and reading files would take.

**Languages:** TypeScript, Rust and Python today, with more to come.

**Early benchmark.** On [twentyhq/twenty](https://github.com/twentyhq/twenty)
(a large TypeScript monorepo, ~42k files), fresh Claude Code agents
answered 7 code-exploration questions with and without Caldec, 5 runs each.
With Caldec, Claude Sonnet used **42% less spend, 67% fewer tool calls**, with
the same accuracy (100%); Claude Haiku saved a more modest 10%. On three
smaller Rust repos (12 questions), Sonnet used 35% less and Haiku 22% less,
and on three Python repos (12 questions) 29% and 16% less, with accuracy
about the same throughout. Treat this as a promising early signal, not a
guarantee: it's a handful of repos, a small set of read-only tasks, and
results vary from run to run. Your mileage will vary with your
codebase, model and task.

> **Status: early development.**
> - **Supported languages:** TypeScript (`.ts`, `.tsx`, `.mts`, `.cts`), Rust (`.rs`) and Python (`.py`, `.pyi`). Files in other languages are tracked but not yet indexed.
> - **Read-only** toward your code. It writes only its own `.caldec/` folder and,
>   on `caldec init`, an `AGENTS.md` section and `.claude/skills/caldec/SKILL.md`
>   (skip those with `--no-agent-files`).
> - Formats and commands may change without notice. Output reference: [`output_formats.md`](output_formats.md).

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
