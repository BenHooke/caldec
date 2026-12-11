# Caldec Output Formats

A reference for everything Caldec emits: CLI output, error and warning
messages, and the files it writes under `.caldec/`. It describes the code as
it is now (end of Phase 5) and is meant to be the starting point when the
output engine is designed (Phase 5 in [`checklist.md`](checklist.md)).

Update this file whenever an output or on-disk format changes.

---

## 1. Conventions that apply everywhere

| Rule | Detail |
|---|---|
| **stdout is data, stderr is diagnostics** | Results go to stdout. `warning:` and `error:` lines go to stderr. An agent can read stdout without filtering noise. |
| **Exit codes** | `0` success, `1` any Caldec error, `2` bad CLI usage (from clap). Warnings never change the exit code. |
| **Paths** | Always project-relative, `/`-separated, UTF-8, e.g. `src/users/user.model.ts`. The only absolute paths printed are the `.caldec/` location from `init` and paths inside some error messages. |
| **Unrepresentable paths** | Paths that aren't UTF-8 or contain a tab or newline are skipped with a warning, so every path can be printed on one line and used as a tab-separated field. |
| **Ordering** | Deterministic. Change lists are sorted by path, the file state by path (byte order), and symbols in source order. |
| **Line-oriented** | One record per line, with no wrapping and no colors. Safe to `grep`, `cut`, and diff. |

---

## 2. CLI output

### `caldec init [--no-agent-files]`

```
initialized /abs/path/to/project/.caldec
created AGENTS.md
created .claude/skills/caldec/SKILL.md
```

The first line is `initialized` or `already initialized`, with the absolute,
canonical path (symlinks resolved). Then one line per agent instruction file
(§4.7): `created`, `updated` or `unchanged`. When `AGENTS.md` is a symlink
to `CLAUDE.md` the line reads `updated CLAUDE.md (AGENTS.md links to it)`. A
file left alone, or one the write guard refused, gets a `warning:` on stderr
instead and `init` still succeeds. `--no-agent-files` prints only the first line.

### `caldec status`

One line per change, sorted by path (renames sort by their new path):

```
M src/a.ts
D src/b.ts
R src/old.ts -> src/new.ts
A src/z.ts
```

| Prefix | Meaning |
|---|---|
| `A path` | Added since the last index |
| `M path` | Content or size changed |
| `D path` | Deleted |
| `R from -> to` | Same content (and non-empty) at a new path |

If nothing changed it prints a single line:

```
clean (28 files)
```

If the project has never been indexed, every file shows as `A`. `status`
never writes anything.

### `caldec index`

A summary line, plus a graph line when the graph was updated:

```
indexed <files> files, <changed> changed, parsed <parsed> (<symbols> symbols)[ (full rebuild)]
graph: <imports> imports (<unresolved> unresolved), <refs> refs, <calls> calls; re-resolved <resolved>/<code files> files
```

| Field | Meaning |
|---|---|
| `files` | Files tracked in the project after this run |
| `changed` | Entries in the change list (a rename counts once) |
| `parsed` | Files whose symbols were extracted this run (supported languages only) |
| `symbols` | Symbols found in those parsed files (not the project total) |
| `(full rebuild)` | Present when the symbol index was missing or outdated and every file was re-parsed |
| `imports` | `import` edges in the whole graph (file → file or package, one per pair) |
| `unresolved` | Import statements whose specifier didn't resolve (missing file, path alias, outside the project). Packages don't count. |
| `refs`, `calls` | `ref` and `call` edges in the whole graph |
| `resolved` | Files whose edges were recomputed this run (see §4.6) |
| `code files` | Files a language adapter handles. `resolved` equals it on a full graph rebuild. |

The graph line only appears when the graph was updated: when anything changed,
on a full rebuild, or when the graph or deps file was missing. A run with no
changes prints only the first line.

Examples (the digitalmachine copy; the last one is an edit to `lib/utils.ts`,
which most of the app imports):

```
indexed 1155 files, 1155 changed, parsed 651 (6624 symbols) (full rebuild)
graph: 3092 imports (1 unresolved), 3714 refs, 4522 calls; re-resolved 651/651 files

indexed 1155 files, 0 changed, parsed 0 (0 symbols)

indexed 1155 files, 1 changed, parsed 1 (2 symbols)
graph: 3092 imports (1 unresolved), 3714 refs, 4522 calls; re-resolved 77/651 files
```

### `caldec symbols <file>`

`<file>` is resolved relative to the current directory and must be inside the
project. The output is the stored symbol records without the header line
(format in [§4.3](#43-indexfilespathsym)):

```
iface	User	x	1-5	0-81	interface User
field	User.id	-	2-2	26-36	id: string
method	User.save	-	4-4	57-78	save(): Promise<void>
type	UserId	x	6-6	82-114	type UserId = User['id']
```

Only symbol records are printed. The file's imports and call sites are in the
same `.sym` file but are shown resolved by `caldec graph`.

A supported file with no symbols prints nothing and exits `0`.

### `caldec query [<target>] [--all] [--sites] [--code] [--no-refresh]`

The agent-facing view of the index. Four levels, chosen by the argument:

| Argument | View |
|---|---|
| none | overview |
| an existing directory (`src/`, `.`) | directory |
| an existing file | file |
| anything else | symbol lookup |

Paths (here and in `symbols`, `graph`, and the file part of `file#name`) are
tried relative to the current directory first, then relative to the project
root, so any path Caldec printed works from any directory. A path that exists
but is outside the root, or inside a nested project, is an error, never a
fallback. Before answering, the query
runs an incremental `caldec index` (cheap when nothing changed) so answers
match the files on disk; its warnings go to stderr. `--no-refresh` skips that
and reads the stored index as is.

**Conventions shared by every view**

| Convention | Example |
|---|---|
| Line range first: `start-end`, or one number for a single line | `13-21 run(): User` |
| The signature is the entry (it already names the kind) | `export async function load(id: string)` |
| `export ` prefix for exported top-level symbols | `export class Svc` |
| Members indented one space under their class or interface | ` 3 find(id: string): User` |
| `→` lists what a symbol calls, two columns deeper than the symbol | `   → UserRepo.load` |
| Bare names for symbols in the same file or unique in the project (pasteable into `caldec query`); others grouped per file | `UserRepo.load, helper, components/ui/card.tsx#{Card,CardTitle}` |
| `←N`: used (referenced or called) in N other files | `export function Button(...) ←145` |
| File lists over 10 entries are summarized as per-directory counts, most first (8 shown, then `+N more`). A directory is split further while it holds more than half the entries, so counts land where the uses are | `callers (766 in 763 files): …/modules/settings/ 140, …/modules/object-record/ 66, … +52 more (--all to list)` |
| `--all` lists one entry per line (`  <file>  <caller>:<line>`), so it can be piped to `head` or `grep` | `callers (766 in 763 files):`<br>`  src/a.ts  CalendarEventRow:80` |
| Other long lists are cut off | `... +66 more` |
| Signature spacing is tidied (not inside strings) | `update(@Param('id') id: UUID, ...)` |

Constructor parameter properties are not repeated as separate fields: they
are visible in the constructor's signature. Fields are listed without their
decorators (validation metadata, mostly), and if the stored signature was cut
before the name (it's capped at 200 characters), just the field name is shown.
The symbol view keeps the full signature.

**Overview** (`caldec query`, digitalmachine copy, some lines trimmed)

```
project: 651 code files (1155 tracked), 6624 symbols
graph: 3092 imports, 3714 refs, 4522 calls (calls are inferred by name)
dirs (code files):
 ./ 1
 app/ 520 (api/ 273, services/ 192, profile/ 18, fibb/ 6, fireworks/ 5, journeyscore/ 4, sidekix/ 3, about-us/ 1 +15 more)
 components/ 85 (ui/ 60, landing/ 9, sql-editor/ 7, journeyscore/ 2, marketing/ 2, json/ 1, legal/ 1, sidekix/ 1)
 lib/ 22 (hooks/ 3, credits/ 2, agentic-slides/ 1, server/ 1, utils/ 1, validations/ 1)
other dirs (files, not indexed): public/ 48 (.svg 30, .png 12, .ico 2), docs/ 6 (.md 6)
most used (←N: used in N other files):
 lib/auth-middleware.ts#authenticateRequest ←257
 lib/backend-services.ts#callBackendService ←175
 components/ui/button.tsx#Button ←145
packages (files importing): next 327, react 253, lucide-react 179, firebase 25, ... +66 more
next: caldec query <dir>/ | <file> | <symbol>
```

Top-level directories with their subdirectories inline (largest first, 8
shown); top-level directories with no indexed code, with file counts and
their top 3 extensions (another language, assets, docs; dot-directories
skipped); the 10 most-used symbols; the 10 most-imported packages.

**Directory** (`caldec query lib/`)

```
lib/ 22 code files
 auth-middleware.ts: AuthenticatedUser, verifyFirebaseToken, createInternalJWT, authenticateRequest +1 internal
 utils.ts: cn
 hooks/ 3 files
next: caldec query lib/<file> | lib/<dir>/
```

Files directly in the directory with their exported top-level names (8
shown), a count of non-exported ones, then subdirectories with file counts.

**File** (`caldec query src/service.ts`)

```
src/service.ts: 4 symbols, used in 0 other files
imports:
 src/models/: user.ts{UserRepo,User}
 src/: util.ts{helper}
packages: @nestjs/common{Injectable}
unresolved: ./missing
used by: ...
6-15 export @Injectable() class Svc
 8 constructor(private readonly repo: UserRepo)
 9-14 run(id: string,): User
   → UserRepo.find, helper
module code → helper
```

| Line | Meaning |
|---|---|
| header | symbol count, number of other files that use this file |
| `imports:` | resolved project files with the imported names; one import on the same line, several as one indented line per directory (` dir/: file.ts{A}, other.ts{B}`) |
| `packages:` | external packages, with the imported names |
| `unresolved:` | specifiers that didn't resolve (missing files, unknown aliases) |
| `used by:` | other files that import, reference, or call this file's symbols |
| symbols | every symbol in source order, with `→` callees and `←N` |
| `module code →` | calls made by top-level code |

**Symbol** (`caldec query UserRepo.find`)

```
src/models/user.ts#UserRepo.find :3
find(id: string): User
callers (1): Svc.run:13
calls (1): UserRepo.load:3
```

| Line | Meaning |
|---|---|
| `<id> :<lines>` | full id and location |
| signature | with `export ` if exported; a class or interface also lists its members |
| `callers (N[ in M files]):` | each as `caller:line` (same-file callers by bare name) |
| `calls (N):` | what it calls, each as `callee:line` (line of the first call), in source order |
| `imported by (N):` | files that import it (when nothing calls it, e.g. a type) |
| `imported, not called, by (N):` | files that import it but don't call it |
| `no known users ...` | nothing references or calls it |

**Several targets.** `caldec query A B src/c.ts` answers each in turn,
with a blank line between answers. A target that fails prints
`<target>: error: <message>` in its place; the exit code is 1 only if all
fail.

**`--code`: the source.** For a symbol, the usual answer without its
signature line, then `code:` and its source lines, each as `<n> <text>`. At
most 80 lines; then `+N more lines (a-b; --all shows them)`. It's opt-in
because always showing short bodies cost more than it saved (`cal_lang.md`
§6.3). Asked for, it replaces a query followed by a separate read of the
range.

**A word that names no symbol** (`report`, a route, an enum variant): the
source that mentions it, if all of it fits in 6,000 bytes. With `--code`, up to
7,000 bytes of it however much there is. Run in a subdirectory, or with a
directory after the word (`caldec query invoice src/billing/`), it looks there
first. A field's name, and a name whose only symbols are outside that
directory, are answered the same way, after `"expires_at" is <symbols>; `.

```
the source in backend/ that mentions "report", complete, 150 lines, exact: edit from it, no need to read these files (imports left out)
== backend/app/models.py
@ 183-203
class PostReport(Base):
    ...
== backend/app/routers/admin.py
@ 116-139
@router.get("/reports", response_model=list[ReportRead])
    ...
--
not shown (over the size limit; add a directory to narrow it): backend/app/importer.py run:88
tests with matching lines: backend/tests/test_reports.py (3)
other files with matching lines: README.md (2)
```

- `== <file>`, then `@ <from>-<to>` before each run of lines, exactly as
  written.
- Files with a type named after the word come first, then those with another
  definition named after it. `complete` is
  missing from the first line when some source was left out.
- Any case, any part of a line. A definition named after the word is shown
  whole up to 60 lines, one that only mentions it up to 25. A longer one is cut
  to the line that names it, two lines around each mention, and the block a
  mention opens.
- Matching lines outside definitions are shown alone. Imports, and comments
  and docstrings outside definitions, aren't.
- `not shown` appears only with `--code`. Tests and files Caldec doesn't index
  are listed with their number of matching lines.

When the source doesn't fit, up to 4 symbols whose names contain the word are
described in full, if that takes at most 2,500 bytes; else their names are
listed (below). The same goes for a name that several symbols share.

**`--sites`: the edit map.** For a symbol, every line a change to it has to
touch, with the line's text, grouped by file: its definition (`def`, the line
that names it), the imports of it (`import`) and every call (`call`, not just
the first per caller). When the symbol's own name is unique in the project,
other lines in those files that mention it as a word are added (`text`:
type annotations, comments, strings). Up to 120 lines; `--all` for every one.

```
src/util.ts#helper :1
sites (4 in 2 files):
src/service.ts
 2 import  import { helper } from './util';
 12 call  helper();
 16 call  helper();
src/util.ts
 1 def  export function helper() {}
only calls and imports are listed: ...   (or `text: ...` when the name is unique)
calls are matched by name: dynamic or inherited calls may be missing
```

With 6 or more sites, one more line points to `caldec apply` (below): the
batch form, in one sentence, at the moment many small edits are about to be
made. It's here rather than in AGENTS.md because, measured, agents that
batch picked it up here, and in AGENTS.md it made smaller models do more work.

Lookup: `file#name` is exact; otherwise symbols whose full name matches
(`UserRepo`, `UserRepo.find`); otherwise members whose own name matches
(`find`). Names can be written as in code: `find()`, and in Rust
`Project::init` or `query::run` (`run` in the module `query`). More than one
match lists the candidates:

```
2 symbols match "findOne" (most used first):
 src/profiles/profiles.controller.ts#ProfilesController.findOne  @Get(':id') findOne(@Param('id', ParseUUIDPipe) id: UUID)
 src/profiles/profiles.service.ts#ProfilesService.findOne  findOne(id: string)
next: caldec query '<file>#<name>'
```

No exact match: a case-insensitive substring search over symbol names,
ranked most used (`←N`) first, then exported, top-level, shorter names, path.
15 are shown (`--all` for every one). A name unique in the project is shown
bare; others as `path#name`. Signatures in candidate and search lists are
cut at 60 characters. Only if nothing contains the text is it an error.

```
no symbol named "workspacecache"; 653 contain it (most used first):
 WorkspaceCacheService  @Injectable() class WorkspaceCacheService implements OnModuleIn... ←681
 ...
 +638 more
next: caldec query <name> (or '<file>#<name>' when it has a path)
```

### `caldec apply` (batch from stdin)

Many line edits in one call, numbered as `--sites` or a file view printed them:

```
caldec apply <<'CAL'
src/a.ts:12 const x = load(id, opts);     replace line 12
src/b.ts:3+ import { load } from './a';   insert after line 3 (0+ = at the top)
src/b.ts:40-                              delete line 40
CAL
```

All line numbers refer to the files before the batch, so order doesn't matter.
Text without leading whitespace takes the indentation of the line it replaces
or follows. Line endings and a missing final newline are kept. Nothing is
written unless every file passes these checks:
- Caldec tracks it;
- its content hash matches the index, so the numbers are not stale;
- no line is replaced or deleted twice;
- the result has no more syntax errors than before, for languages Caldec
  parses.

The path also can't be inside `.caldec/`, go through a symlink or into a
nested project. Then every file is written atomically and the index is updated.

```
applied 5 edits in 2 files: src/a.ts (2) src/b.ts (3)
lines were inserted or deleted: query again for current line numbers
```

The second line appears only when lines were inserted or deleted.

Errors (exit code 1, nothing written):

```
error: src/b.ts changed since Caldec last read it, so its line numbers may be stale: run `caldec query --sites <Name>` or `caldec query src/b.ts` again, then apply
error: src/b.ts: the result doesn't parse (unbalanced brackets or a cut statement?); nothing was written. Check this file's edits: 33+, 44, 50
```

### `caldec graph <file>`

Every graph edge that starts or ends at `<file>` or one of its symbols, in the
stored format ([§4.5](#45-indexgraph)), without the header:

```
import	c	src/service.ts	pkg:@nestjs/common	Injectable
import	c	src/service.ts	src/models/index.ts	UserRepo,User,h
ref	c	src/service.ts	src/models/user.ts#UserRepo	1
call	i	src/service.ts#Svc.run	src/models/user.ts#UserRepo.create	17
call	i	src/service.ts#Svc.run	src/service.ts#Svc.go	14
```

Both directions are included: `caldec graph src/util.ts` also lists the edges
from other files into `util.ts`. Edges are sorted by kind, then from, then to.

---

## 3. Errors and warnings

### Shape

```
error: <message>[: <cause>[: <cause>...]]
warning: <message>
```

Errors are chained from outer context to root cause, separated by `: `
(anyhow's `{:#}` format), e.g.:

```
error: bad symbol file for src/a.ts: line 3 is malformed: unknown kind
```

Only one `error:` line is ever printed, and it is always the last output.
Any number of `warning:` lines may come first.

### Errors by source

| Message | When |
|---|---|
| `not a caldec project: no .caldec/ in <dir> or any parent (run `caldec init`)` | Any command except `init` outside a project |
| `<path>/.caldec exists but is not a directory` | `init` where `.caldec` is a file or symlink |
| `not indexed: <path> (unsupported language, or run `caldec index`)` | `symbols` on a file with no stored symbols |
| `no graph yet (run `caldec index`)` | `graph` before the first index |
| `no index yet (run `caldec index`)` | `query --no-refresh` before the first index |
| `no symbol matches "<q>" (try a file or directory, ...)` | `query` with text that no symbol name contains |
| `no indexed code files under <dir>/` | `query` on a directory without supported files |
| `<dir>/ is a separate caldec project (run caldec from inside it)` | A path argument naming a nested project's directory |
| `<path> is in a separate caldec project (<dir>/, run caldec from inside it)` | A path argument inside a nested project |
| `bad graph file: ...` | Damaged `index/graph` (causes: `unknown format`, `line <n> is malformed`, `unknown edge kind`, `unknown confidence`) |
| `bad deps file: ...` | Damaged `index/deps` (causes: `unknown format`, `line <n> is malformed`, `line <n>: unknown record`, `line <n>: bad unresolved count`). Moving the file away forces a full rebuild. |
| `<abs path> is outside the project` | `symbols` on a file outside the root |
| `cannot resolve <path>` | A path that doesn't exist (e.g. `symbols` on a deleted file) |
| `refusing internal path "<rel>": must be a plain relative path` | Write guard: `..`, absolute, or empty path |
| `refusing <path>: is a symlink` | Write guard: the target inside `.caldec/` is a symlink |
| `refusing <path>: not a real directory` | Write guard: `.caldec/` or a folder inside it is a symlink or file (for agent files, a folder on the way such as `.claude/`) |
| `refusing <path>: inside a nested caldec project` | `init` would write an agent file into a nested project |
| `refusing "<rel>": not an agent instruction file` | Write guard: a path outside `.caldec/` that isn't in the fixed agent file list |
| `state file has an unknown format (expected header "caldec-files 2")` | `.caldec/files` damaged or from an incompatible version |
| `state file line <n> is malformed` / `state file line <n>: bad size` | Damaged `.caldec/files` |
| `bad symbol file for <path>: ...` | Damaged `.sym` file (causes: `unknown format`, `line <n> is malformed`, `wrong field count`, `unknown kind`, `bad range`) |
| `<language> failed on <path>: ...` | The adapter itself failed (not a syntax error in the source) |
| `cannot open/read/create/write/remove/inspect <path>: <os error>` | I/O failures |

### Warnings

| Message | When |
|---|---|
| `<config>: not valid JSON (<details>), its path aliases are ignored` | A tsconfig file (or one it `extends`) couldn't be parsed. Imports that needed its aliases count as unresolved. |
| `<config>: `extends` chain too long or circular, stopped here` | A tsconfig `extends` chain loops or is deeper than 8 |
| `<config>: baseUrl points outside the project, ignored` | `baseUrl` climbs above the project root |
| `<path>: syntax errors at line <n>, symbols may be incomplete` | Tree-sitter recovered from a syntax error. The file is still indexed. With several errors: `at lines 3, 9, 12, 20, 31 (+2 more)`. At most 5 lines are listed, sorted, each once. |
| `skipped unrepresentable path <path>` | Path is not UTF-8 or contains a tab/newline |
| `<path>: ... Permission denied ...` | A directory or file could not be read during the walk |
| `AGENTS.md: caldec markers are missing, repeated or out of order, left unchanged (...)` | `init` found a damaged caldec section in `AGENTS.md` |
| `.claude/skills/caldec/SKILL.md exists and wasn't generated by caldec, left unchanged` | `init` found a skill without the generated marker line |

---

## 4. On-disk formats (`.caldec/`)

```
.caldec/
├── config                     # project config
├── files                      # tracked file state
└── index/
    ├── version                # symbol index format version
    ├── graph                  # resolved edges between files and symbols
    ├── deps                   # what each file's resolution depended on
    ├── graph-version          # resolver version (`RESOLVER_VERSION`, now 9) that built graph + deps
    └── files/
        └── <path>.sym         # one per parsed source file, mirroring the tree
```

All files are UTF-8, use `\n` line endings, and are written atomically
(temp file `.<name>.tmp` + rename). When a source file is deleted, its `.sym`
file is removed and any directories under `index/files/` left empty are
removed with it (non-recursive `remove_dir`, which refuses non-empty folders). Each line-based format starts with a
**header line** naming the format and its version. Readers reject unknown
headers instead of guessing.

### 4.1 `config`

```
version=1
```

Written by `init`. Not read by anything yet.

### 4.2 `files` (tracked file state)

```
caldec-files 2
<blake3 hex, 64 chars>\t<size in bytes>\t<mtime ns>\t<path>
```

```
caldec-files 2
7826bf0715c7c9d3305a5b4fc6fff9314b9e8b127526908ab30a6ba2020123fc	224	1764709200123456789	Cargo.toml
b1f707516ead35b81aaee47ae29ba8ddaeb8bd39ed3c7508cd55f38e2827251e	23748	0	plan.md
```

- `mtime ns` is a shortcut only: a file whose size and modification time
  match its record keeps the recorded hash without being read. `0` means
  unknown, so it's always re-hashed. Files modified less than 2 s before a
  run are stored with `0` (racy timestamps). Changes are decided by hash and
  size alone. `caldec-files 1` (no mtime column) is still read.

- One line per tracked file (every file, not just supported languages), sorted by path.
- The path is the last field so it may contain spaces; it never contains tabs or newlines.
- Written last in `caldec index`, so an interrupted run is simply redone.
- Not rewritten when nothing changed, so concurrent read-only queries never race on it.

### 4.3 `index/files/<path>.sym`

Everything extracted from `<path>`: symbols, imports, local export lists,
member types, call sites and the default export. For example, `src/a.ts` is stored at
`index/files/src/a.ts.sym`. These are raw, **unresolved** facts. The graph
(§4.5) is built from them without re-reading the source.

```
caldec-sym 3
<kind>\t<name>\t<exported>\t<line_start>-<line_end>\t<byte_start>-<byte_end>\t<signature>
imp\t<line>\t<flags>\t<names>\t<source>
exp\t<local>\t<exported>
mtype\t<Class.member>\t<Type>
call\t<line>\t<caller>\t<callee>
dflt\t<name>
```

The first field says what each record is: a kind code is a symbol, otherwise
`imp`, `exp`, `mtype`, `call`, or `dflt`. Records are grouped in that order:
symbols (in source order), imports (in source order), export aliases, member
types, calls (by first occurrence), default export.

#### Symbol records

| Field | Format | Notes |
|---|---|---|
| `kind` | code, see below | |
| `name` | identifier | Members are `Container.member`. Anonymous default exports are `default`. `declare module "x"` keeps its quotes: `"x"`. |
| `exported` | `x` or `-` | Top-level only. Members are always `-` (visibility is in the signature). |
| lines | `start-end` | 1-based, inclusive |
| bytes | `start-end` | 0-based byte offsets, end exclusive: `source[start..end]` |
| `signature` | text | The last field, so it may contain spaces; never contains tabs or newlines |

**Kind codes**

| Code | Meaning (TypeScript) |
|---|---|
| `fn` | function, generator, `declare function`, or a `const`/`let` bound to an arrow or function expression |
| `class` | class or abstract class |
| `iface` | interface |
| `type` | type alias |
| `enum` | enum |
| `var` | `const` / `let` / `var` with any other value, and each name bound by destructuring |
| `ns` | `namespace X` or `declare module "x"` |
| `method` | class method, constructor, abstract method, interface method |
| `field` | class field, interface property, or constructor parameter property (`constructor(private svc: Svc)`) |

Codes are language-neutral on purpose. Future adapters map their constructs
onto the same set, adding codes only when nothing fits.

**Spans**

- An exported declaration's span covers the whole statement, including
  `export` and any decorators on it.
- A `const` with a single declarator covers the whole statement. With several
  declarators (`let a = 1, b = 2`), each covers only its own declarator.
- Every name bound by one destructuring shares that destructuring's span
  (`const { a, b } = obj` gives `a` and `b` the same span), since one name
  can't be cut out alone.
- A method's span starts at its first decorator. A field's decorators are
  part of the field, so its span includes them too. A field's trailing `;`
  is **not** included.

**Signatures**

The declaration header with the body removed:

| Kind | Signature ends... | Example |
|---|---|---|
| `fn` (declaration) | before the body | `async function load(id: string): Promise<User>` |
| `fn` (arrow const) | before the body, keeping `=>` | `const add = (a: number): number =>` |
| `var`, `field` | after the type annotation (or name); the value is dropped | `const routes: Route[]` |
| `var` (destructured) | after the value, which is kept because it's the only clue to the type; the name is shown in `{ }` or `[ ]` | `const { auth } = NextAuth(config)` |
| `class`, `iface`, `enum`, `ns` | before the `{` | `abstract class Svc<T> extends Base implements I` |
| `type` | never; the whole alias is kept | `type Id = string \| number` |
| `method` | before the body | `@Get(':id') findOne(id: string): User` |

Normalization, applied in this order:
1. Decorators come first: `@Controller('users') class UsersController`.
2. Every run of whitespace becomes one space.
3. A trailing `=`, `;`, or spaces are trimmed.
4. Text longer than 200 bytes is cut (on a character boundary) and `...` is appended.

Records appear in source order: a container comes before its members.

#### `imp`: import or re-export

```
imp	1	-	default:main,helper	./util
imp	3	-	*:util	./util
imp	4	t	User	./models
imp	7	-		./styles.css
imp	9	r	*	./all
imp	10	r	helper:h	../util
```

| Field | Format |
|---|---|
| line | 1-based line of the statement |
| flags | `r` re-export (`export ... from`), `t` type-only, both (`rt`), or `-` |
| names | Comma-separated. `imported` when bound under the same name, else `imported:local`. `default` is a default import, `*` a namespace import (`*:ns`) or `export *` (`*`). Empty for side-effect imports. For re-exports, `local` is the name it is exported as. |
| source | The specifier exactly as written, without quotes. Last field. |

#### `call`: call site

```
call	14	Svc.run	this.go
call	12	Svc.repo	new UserRepo
call	24	-	helper
```

| Field | Format |
|---|---|
| line | First line where this caller calls this callee (one record per pair) |
| caller | Innermost enclosing symbol (function, method, or field initializer), or `-` for module-level code |
| callee | Dotted path, at most three parts: `foo`, `ns.foo`, `this.m`, `this.repo.find`. `new ` prefix for constructor calls. Calls on call results, computed members (`a[0]()`), deeper chains, and `super()` are not recorded. |

Calls inside decorators (`@Get()`) are module-level calls. Rendering a JSX
component counts as a call: `<Sidebar />` and `<Card.Header>` are recorded as
callees `Sidebar` and `Card.Header`. Lowercase tags (`<div>`) are built-in
elements and aren't recorded.

#### `exp`: local export list entry

```
exp	hidden	visible
exp	y	y
```

One record per name in an `export { ... }` list without `from`:
`export { hidden as visible, y }`. `local` may be a symbol of this file or a
name it imported; both are followed when resolving.

#### `mtype`: class member type

```
mtype	UsersController.users	UsersService
mtype	UsersController.store	Store
```

The type of a class member, used to resolve `this.member.method()`. Taken from:
- a field annotation: `users: UsersService`, `repo: Repo<User>` → `Repo`,
  `cache: Cache | null` → `Cache`
- a constructor parameter property: `constructor(private users: UsersService)`
- an initializer: `repo = new Repo()`, `store = inject(Store)`

Primitive and complex types (`string`, `A | B`, object types) aren't recorded.

#### `dflt`: default export

```
dflt	main
```

The name of the symbol that is the module's default export: a named
declaration (`export default function main`), a name (`export default Foo`),
or `default` for an anonymous one. It may also name an imported binding
(`import Foo from './foo'; export default Foo`), which is followed when
resolving. Absent when there is none (`export default { ... }`).

### 4.4 `index/version`

The symbol index format version, with no trailing newline:

```
4
```

| Version | Change |
|---|---|
| `1` | First TypeScript extraction |
| `2` | Destructured names extracted; method spans include decorators |
| `3` | `.sym` format 2: imports, calls, default export |
| `4` | `.sym` format 3: `exp`, `mtype`; parameter properties as fields; JSX calls; `import = require` |
| `5` | Rust files extracted |
| `6` | Rust: typed locals (parameters, `let`, `Wrapper(x): Wrapper<T>`) turn `x.m()` into `Type::m` calls |
| `7` | Rust: `x.field.m(` inside macro arguments |
| `8` | Python files extracted |
| `9` | Python: imports inside functions |

If it is missing or doesn't match `INDEX_VERSION` in `src/symbols.rs`, the
next `caldec index` re-parses every file. Bump it whenever the `.sym` format
or what gets extracted changes.

### 4.5 `index/graph`

The resolved relationships between files, symbols and packages.

```
caldec-graph 1
<kind>\t<confidence>\t<from>\t<to>\t<detail>
```

**Node ids**

| Node | Id | Example |
|---|---|---|
| File | project-relative path | `src/util.ts`, `src/styles.css` |
| Symbol | `<file>#<name>` | `src/models/user.ts#UserRepo.find` |
| Package | `pkg:<name>` | `pkg:react`, `pkg:@nestjs/common`, `pkg:node:fs` |

A file's own symbols are not edges here. They are the symbol records in its
`.sym` file.

**Edge kinds**

| Kind | From → to | Confidence | Detail |
|---|---|---|---|
| `import` | file → file or package | `c` | Imported names, comma-separated, merged across statements (`default`, `*` as in `imp`). Empty for side-effect imports. |
| `ref` | file → symbol | `c` | Line of the import. An imported or re-exported name resolved to its definition, following re-exports. |
| `call` | symbol or file → symbol | `i` | Every line with such a call, ascending and comma-separated (`15,16`). A file as `from` means module-level code. |

**Confidence**

- `c`, confirmed: follows directly from the source and the project's files.
- `i`, inferred: resolved by name. A shadowing local variable could make it
  wrong, so treat it as a strong hint, not a fact.

**What resolves**

- Imports (TypeScript):
  1. Relative specifiers: tried as written, then `./x.js` → `x.ts`/`x.tsx`
     (also `.jsx`, `.mjs`, `.cjs`), then `.ts`/`.tsx`/`.d.ts` appended, then
     `index.ts`/`index.tsx`/`index.d.ts`.
  2. Other specifiers, using the nearest `tsconfig.json` at or above the
     importing file (with `extends` applied): `paths` first (an exact pattern,
     else the wildcard pattern with the longest prefix; targets tried in
     order, relative to `baseUrl` if set, else to the config that defined
     `paths`), then `baseUrl`.
  3. Workspace packages: a package name claimed by exactly one tracked
     `package.json` resolves into that package's source. Targets come from
     its `exports` entry for the subpath (`source`/`types` conditions first,
     `./*` patterns supported), plus `source`/`types`/`module`/`main` for the
     bare name; each is tried as written, then mapped from a build directory
     (`dist/`, `build/`, `lib/`, `out/`, `esm/`, `cjs/`) to `src/` with the
     extension dropped (`./dist/utils/index.d.ts` → `src/utils/index.ts`),
     then `src/<subpath>` and `<subpath>`. A change to any `package.json`
     rebuilds the graph.
  4. Anything still unmatched is a package if it looks like one (`react`,
     `@scope/name`, `node:fs`), otherwise unresolved (`@/missing`, `~/x`,
     `#x`, absolute paths).

  Only tracked files can match or be read (including tsconfig files), so
  resolution never leaves the project or enters a nested project.
- Imports (Rust), from the file layout (`mod` declarations aren't read, and
  `#[path]` isn't followed):
  1. Crate roots: `src/lib.rs`, `src/main.rs` (other `src/` files belong to
     `lib.rs` if there is one), `src/bin/*`, and the files in `tests/`,
     `examples/`, `benches/`, under the nearest directory with a
     `Cargo.toml`. A root's child modules live in its directory; another
     file's live in `<dir>/<stem>/`, `mod.rs`'s in its own directory.
  2. `crate::`, `self::`, `super::` (inside inline modules, `super` stays in
     the file), then each segment that names a child module (`x.rs` or
     `x/mod.rs`). A bare first segment is a child module, else another crate
     in the project by library name (`[lib] name`, else `[package] name`
     with `-` → `_`), else an external package (`pkg:serde`). A capitalized
     unknown first segment is an item of this file (`use Kind::*`).
  3. Up to two capitalized segments may follow the last module
     (`crate::lang::Kind`): they resolve to that module's file.
  4. `use a::b` where `b` is a module binds it like a namespace import;
     `use a::*` makes every name of `a` callable; `mod x;` is an import of
     `x`'s file with no names. A change to any `Cargo.toml` rebuilds the graph.
- Imports (Python), from the file layout. Sources are written in `::` form
  (`from ..a.b import c` → `..::a::b`, `import a.b` → `a::b`):
  1. A module `a.b` is `a/b.py` (or `.pyi`) or the package
     `a/b/__init__.py`; a directory of tracked files without `__init__.py` is
     a namespace package.
  2. Relative imports start from the importing file's directory (`.`) and
     climb one directory per extra dot.
  3. Absolute imports are looked up under each enclosing directory that
     isn't itself a package (where a script or the top-level package lives),
     nearest first, and its `src/`: a file in `backend/app/api/` importing
     `app.models` finds `backend/app/models.py`. Anything not found is an
     external package (`pkg:fastapi`).
  4. `from pkg import name` tries `name` as an item of the package, then as
     a submodule (`pkg/name.py`), which binds it like a namespace import;
     `from x import *` makes every name of `x` callable. An `__init__.py`
     re-exports what it imports, and so does any module for the names in
     its `__all__`.
- Refs: an exported symbol of the target file; then local export aliases
  (`export { a as b }`); a name the target imported and exports again; the
  default export via `dflt` (which may itself be an import); then re-exports
  (`export *`, `export { a as b } from`). Up to 8 hops; cycles stop.
- Calls: `f()` and `<F />` (local top-level or imported), `ns.f()` (namespace
  import or `import ns = require()`), `Class.m()` (static, local or imported
  class), `this.m()` (same class as the caller), `this.field.m()` (through the
  field's `mtype`, to a class or interface member), `new Class()`.
  TypeScript and Python: inherited members through `extends` / the first
  base class. Rust: `::` paths
  (`Type::new()`, `module::f()`, `crate::a::b::f()`, `a::Type::m()`), `Self`
  as the enclosing `impl`/trait type, struct literals (`Edge { .. }`) as
  calls to the struct, calls inside macro arguments (`assert_eq!(f(x), ..)`),
  and `x.m()` on a typed local (parameter, `let x: T`, `let x = T::new(..)?`,
  `State(x): State<T>`), also `x.field.m()` through the field's type.
  Not yet: methods on other locals (`for` loop variables, closure
  arguments, results of arbitrary calls), trait methods through generics.
  Python: calls through an imported name as `::` paths (`util.go()`,
  `pkg.mod.f()`, `mod.Class.m()`), `self.m()`/`cls.m()`, `self.attr.m()`
  (through a class annotation or what `__init__` assigns: a typed parameter
  or `Class(...)`), `super().m()` on the first base, decorators
  (`@login_required`) as calls, and `x.m()` on a typed local: a parameter
  annotation (`Optional[T]`, `T | None`, `Annotated[T, ...]` unwrapped),
  `x = T(...)`, a class factory `x = T.get_instance()`, or a typed module
  global; also `T().m()`. Missed: untyped parameters, values from other
  calls, and handler references passed without being called.

**Ordering and uniqueness**: one edge per (kind, from, to); sorted by kind
(`import`, `ref`, `call`), then from, then to.

The graph is updated incrementally (§4.6). The result is always identical to
a full rebuild.

### 4.6 `index/deps`

What each file's resolution depended on, so a change re-resolves only the
files it can affect.

```
caldec-deps 1
f\t<file>\t<unresolved>[\t<dep>...]
c\t<config path>
w\t<warning>
```

```
f	src/c.ts	0	src/missing	src/missing.ts
f	src/d.ts	0	src/tsconfig.json	src/util	src/util.ts	tsconfig.json
f	src/util.ts	0
c	tsconfig.json
w	tsconfig.json: not valid JSON (key must be a string at line 1 column 3), its path aliases are ignored
```

`src/c.ts` checked `src/missing` and found `src/missing.ts`. `src/d.ts`
imports `@/util`, so its resolution looked for the nearest `tsconfig.json`
(`src/tsconfig.json`, then `tsconfig.json`) and the alias target.

| Record | Meaning |
|---|---|
| `f` | A resolved file (one with an adapter), its unresolved-import count, then every path its resolution looked at, sorted: files whose facts were read (import targets, re-export chains, a member type's class) and paths checked for existence (import candidates, whether they existed or not). |
| `c` | A config file a resolver read (`tsconfig.json`, files it `extends`, `package.json`). |
| `w` | A resolver warning, kept until the configs change. |

**How an update works**

1. Every edge belongs to the file it comes from: its `from` node is the file
   or one of the file's symbols.
2. Files to re-resolve: the changed files, files with no `f` record yet, and
   files whose deps include any changed path (old and new path for renames).
3. Their old edges are dropped, as are edges owned by deleted files; the rest
   are kept. An edge pointing *into* a changed file always belongs to a file
   that looked at it, so that file is in the re-resolve set.
4. Facts are loaded on demand, so only the `.sym` files those resolutions
   need are read.

**Full rebuild** (every file re-resolved) when: the graph or deps file is
missing, the symbol index was rebuilt (format change), a changed path is a
recorded config (`c`), or any file named `tsconfig.json` was added, modified
or removed. A config is only recorded once a resolver reads it, which happens
when some file imports through a non-relative specifier.

### 4.7 Agent instruction files (outside `.caldec/`)

The only files Caldec writes outside `.caldec/`, written by `caldec init`
from `templates/` (compiled into the binary). Plain Markdown for agents, not
machine formats.

| Path | Contents | Ownership |
|---|---|---|
| `AGENTS.md` (or `CLAUDE.md` when `AGENTS.md` is a symlink to the root `CLAUDE.md`; any other symlink is left alone) | The `templates/AGENTS.md` section, wrapped in `<!-- caldec:begin ... -->` / `<!-- caldec:end -->` lines | Caldec owns only the text between the markers. It's appended to an existing file once, then replaced in place. |
| `.claude/skills/caldec/SKILL.md` | `templates/SKILL.md`: YAML frontmatter (`name`, `description`), then `<!-- generated by \`caldec init\` ... -->`, then the reference | Overwritten only while that marker line is present |

Both are tracked like any other project file.

---

## 5. Version identifiers

| Identifier | Where | Bump when |
|---|---|---|
| `caldec-files 2` | header of `.caldec/files` (1 is still read) | the file-state line format changes |
| `caldec-sym 3` | header of every `.sym` file | any `.sym` record format changes |
| `caldec-graph 1` | header of `.caldec/index/graph` | the edge line format changes |
| `caldec-deps 1` | header of `.caldec/index/deps` | the deps record format changes |
| `INDEX_VERSION` (`10`) | `.caldec/index/version` | the `.sym` format **or** extraction rules change (forces a full re-parse) |
| `version=1` | `.caldec/config` | the config format changes |

---

## 6. Output design: decisions and open questions

Storage formats (§4) are exact and easy to parse back. What an agent reads
is `caldec query` (§2), designed in Phase 5 and measured on the
digitalmachine copy (651 TypeScript files): an overview is ~300 tokens, and
all 651 file views together are 13.4% of the source size.

**Decided** (each was an open question before Phase 5):

- **Stored vs shown.** Views drop byte spans and edge confidence (all calls
  are inferred; the overview says so once). Storage keeps both.
- **No repeated names or kind codes.** The signature is the entry.
- **Members nested** under their container instead of repeating `Class.`.
- **Signature spacing** is tidied at output time, which needs no re-index.
  Rebuilding signatures from tokens is still an option if tidying falls short.
- **Repeated paths**: same-file targets are bare names; other targets are
  grouped per file (`path#{a,b}`).
- **`import` vs `ref`**: the file view shows imports with names, the symbol
  view shows callers first and lists importers only when they don't call.
- **Scoping**: four levels with `next:` hints; long file lists summarized by
  directory; `--all` for the full list.

**Open** (seen while measuring, not yet done):

- Interfaces with many fields make large views (`lib/api-client.ts` is 46%
  of its source). Collapsing members above some count is an option.
- In single-function files (page components) the `imports:` line and the
  function's `→` callees overlap.
- Every query loads all facts and the graph (~0.07 s). Fine at this size; a
  symbol-name index would help much larger projects.
- Token counts here are estimates (bytes ÷ 4). Real savings need the LLM
  benchmarks in plan §7.

The conventions in §1 (stdout vs. stderr, exit codes, deterministic order,
one record per line) carry over to the query views unchanged.
