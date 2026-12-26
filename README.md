# Caldec

A token-efficient context compiler for coding agents. Caldec indexes a
codebase's structure (symbols, imports, calls) so an agent can ask "where is
X, who calls it, what does this file contain?" and get exact line ranges back
in a fraction of the tokens that grepping and reading files would take.

**Languages:** TypeScript, JavaScript, Python, Rust, Java, C#, C, C++ and shell scripts, plus outlines of SQL, HTML and templates, CSS/SCSS, JSON/YAML/TOML and Markdown.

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

**Code changes.** Fresh Claude Code agents worked through the same sessions
with and without Caldec: three features, or three bug reports, graded by
hidden tests. Every task asks for tests with the change, except gson's
(JUnit can't be fetched in the offline sandbox). With Caldec, Sonnet hands
the work to a Haiku subagent and reviews it; sessions take 1.4–2.3× as long.

| Repo | Language | Work | Cost, Sonnet | Checks passed (without → with) |
|---|---|---|---|---|
| A Next.js + FastAPI app | Python | features | **−80%** | 99.1% → 93.9% |
| A Rust + SvelteKit app | Rust | features | **−79%** | 100% → 95.7% |
| A FastAPI + React app | Python | features | **−74%** | 82.2% → 100% |
| [google/gson](https://github.com/google/gson) | Java | features | **−71%** | 100% → 100% |
| [healthchecks/healthchecks](https://github.com/healthchecks/healthchecks) (Django) | Python | features | **−61%** | 100% → 100% |
| [google/leveldb](https://github.com/google/leveldb) | C++ | features | **−52%** | 100% → 100% |
| healthchecks, with planted bugs | Python | bug fixes | **−52%** | 100% → 100% |
| The FastAPI + React app, with a bug | TypeScript, Python | a front-end change, bug fixes | **−24%** | 100% → 100% |
| **Features (average)** | | | **−69%** | 96.9% → 98.3% |
| **All 8 (average)** | | | **−62%** | 97.7% → 98.7% |

Haiku working alone, details, caveats and earlier results:
[docs/past_benchmarks.md](docs/past_benchmarks.md).

## Try it

From the root of a project in a supported language:

```sh
caldec init                 # creates .caldec/ and the agent instructions
caldec query                # overview: directories, most-used symbols, packages
caldec query src/main.rs    # a file: symbols with line ranges, imports, users
caldec query Parser         # a symbol: definition, callers, callees
```

That's all the setup an agent needs: `caldec init` writes an `AGENTS.md`
section and a Claude Code skill that tell it to use Caldec, and two Haiku
subagents in `.claude/agents/`: `caldec-worker`, which makes changes, and
`caldec-scout`, which answers questions. Output reference:
[`docs/output_formats.md`](docs/output_formats.md).

Handing work to `caldec-worker` saves the most on bigger changes but takes
longer. Sonnet and Opus make one-line changes to a named file themselves, and
if you're in a hurry, say so: they'll do the work themselves, at the usual cost.

To remove Caldec from a project: delete `.caldec/`,
`.claude/skills/caldec/` and `.claude/agents/caldec-{worker,scout}.md`, and the section between the `caldec:begin` and
`caldec:end` markers in `AGENTS.md`.

## Measure it on your own project

If you're feeling generous, I would love to see how Caldec performs on your own
projects, you can follow our benchmarking guide below and send the results to
<ben.caldec@gmail.com>, thank you in advance!

See [`docs/benchmarking.md`](docs/benchmarking.md).

---

**Status: early development.** Formats and commands may change without notice.
Supported files: TypeScript (`.ts`, `.tsx`, `.mts`, `.cts`), JavaScript (`.js`,
`.jsx`, `.mjs`, `.cjs`), Python (`.py`, `.pyi`), Rust (`.rs`), Java (`.java`),
C# (`.cs`), C and C++ (`.c`, `.h`, `.cc`, `.cpp`, `.hpp` and the like) and shell
scripts (`.sh`, `.bash`), plus outlines of SQL, HTML and templates, CSS/SCSS,
JSON/YAML/TOML and Markdown; files in other languages are tracked but not indexed.
Caldec leaves your code alone unless asked (`caldec apply` and `caldec rename`
edit files when called): otherwise it writes only its own `.caldec/` folder
and, on `caldec init`, the `AGENTS.md` section and
`.claude/skills/caldec/SKILL.md` (skip those with `--no-agent-files`).
