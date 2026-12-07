# Cal: Caldec's edit engine

> [!IMPORTANT]
> **Status: planning, not final.** The direction is agreed (§1). The design in
> §3 is a draft that the step 0 measurements (§5) will refine. This file is the
> source of truth for Cal; `plan.md` §3 points here. Notes go in §7.

---

## 1. Decisions so far

| Topic | Decision |
|---|---|
| **Target metric** | Lower **token cost**: cheaper sessions, and sessions that last longer before the context fills up. |
| **Language** | **No new terse language.** Code bodies are plain TypeScript, Python or Rust, written out in full. Caldec finds the place, inserts the code, formats it and handles imports. |
| **Templates** | **Dropped.** They save little (§2) and every template is documentation the agent would have to load each session. |
| **Safety** | Any Caldec command that changes code has several cautionary steps, so an agent that's only exploring can never change code by accident (§3.5). |
| **Human review** | A change log built when Caldec applies a batch, which humans can inspect afterwards (§3.6). A review step before applying may come later. |
| **Failure mode** | All-or-nothing or partial apply is **undecided**. We'll test both before choosing. |
| **Agents** | Build and test with Claude (Haiku, Sonnet, Opus) through Bash. Multi-agent support comes later through a thin MCP wrapper (§3.7). |
| **Order of work** | Measure edit tasks without Cal first (§5, step 0), then use the results to refine this plan. |
| **Benchmark repos** | Small and medium repos only. Twenty stays for exploration benchmarks and is never used for edit tasks. |
| **Where runs happen** | `~/projects/caldec_playground`, as for exploration, so this repo's `.caldec/` can't leak into `without` runs. The empty `benchmarks/with_caldec` and `without_caldec` directories are no longer needed. |
| **Task prompts** | Phrased like real requests, but unambiguous about the expected behaviour, so the agent isn't confused and the result can be checked automatically. |
| **`apply` or `Edit`** | Whichever is cheaper in tokens without giving up safety. The benchmarks decide, and the agent instructions follow. |
| **Name** | Cal stays, and history batches are `.cal` files. |
| **Shell edits** | Allowed in benchmarks. We work with the model's own cheapest route (`sed -i` for mechanical renames), not around it. |
| **Bar for building Cal** | It must save at least about 5% of cost on its best-case tasks. |
| **Cal patch format** | **Shelved** (2026-12-06): below the 5% bar even on its best case (§6.1). Kept on the shelf: revisit it once the edit map exists, since an edit map could make symbol-addressed patches cheaper to write. |
| **Next** | Build and benchmark an **edit map** (every place to change, with line text) together with **answers that cover the likely next question**, on the same edit suites (§7). |
| **Scope** | Go after the most expensive parts of a task that a static tool can take off the model, even if that moves away from the original roadmap. |

## 2. What Cal is now, and why it changed

Cal is a **compact patch format addressed by symbol**. The agent says *where*
(a symbol from Caldec's index) and *what to do* (insert, replace, delete). The
new code is plain target-language code. Caldec resolves the positions, inserts
the code, re-indents and formats it, adds imports, checks the result and
reports back.

The savings come from cutting **redundancy**, not information:

- **Anchors.** `Edit` makes the model restate existing code (`old_string`)
  just to point at a spot.
- **Repeated context.** `new_string` often repeats unchanged lines around the
  change.
- **Imports and indentation**, which can be worked out from the index and the
  target file.
- **Turns.** Every tool call re-reads the whole context. Putting N edits in one
  call saves N−1 round trips, and for long sessions that may matter more than
  output tokens.

Non-goals, so they aren't proposed again:

- **No new syntax for code.** Common identifiers and keywords are already one
  token each. A new syntax would cost instructions in every session, and every
  error would cost a retry.
- **No templates or generated code.** A template can't know a codebase's URLs,
  types, clients or conventions. The agent writes every line itself and knows
  exactly what's there.
- **No translating code between languages.** Bodies are written in the target
  language.
- **No file indices or absolute line numbers as the main addressing.** Paths
  and symbols can't be misread, and positions refer to the file as it was
  before the batch.

## 3. Design (draft)

### 3.1 Format sketch (syntax not final)

```
@src/api/users.ts
+>UserService.getUser                 insert after this symbol
  async deleteUser(id: string) {
    return this.db.user.delete({ where: { id } });
  }
-UserService.legacyFind               delete the whole symbol
=UserService.list:4                   replace line 4 of the symbol
    const limit = opts.limit ?? 50;
@src/routes.ts
+>registerUserRoutes:7
  router.delete("/users/:id", users.deleteUser);
```

- **Addresses are symbols** from the index (`Class.method`, or `path#Name`
  when the name is ambiguous), optionally with a line offset inside the symbol.
  Plain absolute line numbers are a fallback at most.
- **Snapshot semantics.** Every address refers to the file before the batch.
  Caldec resolves all addresses first and then applies the edits, so the order
  of operations never matters.
- **Small vocabulary:** insert before or after, replace (a whole symbol or
  lines inside one), delete, and create a file. Nothing else until the data
  asks for it.

### 3.2 Formatting

Your answer asked for "inject and format", but formatting has to stay inside
the edited code. Reformatting lines nobody asked to change breaks the
tight-targeting rule.

1. **Always:** re-indent each body to match its anchor, so the agent writes
   code without the outer indentation.
2. **The project's formatter, only when it's safe:** where the formatter
   supports ranges (`prettier --range-*`, `ruff format --range`), format only
   the touched ranges. Where it doesn't (`rustfmt`), format the whole file only
   if the original file was already clean under that formatter, so the only
   changes are in our code.
3. **Never** install a formatter or guess a config.

### 3.3 Imports

When a body uses a symbol the index can resolve **uniquely**, Caldec adds the
import if it's missing. If the name is ambiguous, Caldec leaves the import out
and says so in the report. It never guesses. Calls are matched by name today,
so this needs stricter resolution than reading does.

### 3.4 Validation and failure

- **Staleness guard.** If a target file changed since the agent read it, or a
  symbol is missing or ambiguous, Caldec refuses. This replaces the check that
  `Edit`'s `old_string` gives for free.
- After applying, Caldec **re-parses every touched file with tree-sitter**. A
  new syntax error counts as a failure.
- Compiler and test runs stay the agent's job. They're slow, and the agent
  knows when it needs them.
- **All-or-nothing or partial apply:** to be tested (§5, step 2).

### 3.5 Cautionary steps (code-changing commands only)

1. **A separate command** (`caldec apply`). `query` and every other command
   stay strictly read-only, forever.
2. **Opt-in per project.** Applying is off until it's enabled, for example
   with `caldec init --edits` or a config flag. The agent instructions for
   `apply` are only installed then, so exploring agents never even see it.
3. **Hard limits:** nothing outside the project root, in nested projects,
   through symlinks, in `.caldec/`, or in ignored or generated files.
4. **The staleness guard and validation** from §3.4.
5. **Big deletions have to be explicit.** Deleting a whole symbol or more
   than N lines needs a marker in the batch, so a typo can't wipe out a class.
6. **Undo.** `caldec undo` restores the last batch from Caldec's own backups.

### 3.6 Review and history

- **The agent gets a compact report:** for each operation, the symbol, its
  new line range, and any warnings (imports skipped, formatter not run). No
  diffs, because the agent wrote the code and doesn't need it back.
- **Humans get a change log.** Each batch is saved as
  `.caldec/history/NNN.cal` with a matching `NNN.diff`, and `caldec log`
  summarises them. `git diff` works as usual too.
- **Later, maybe:** a review mode where Caldec stages the rendered changes
  and waits for `caldec apply --confirm`. That adds a turn per batch, so it
  should be opt-in.

### 3.7 Invocation

- **For now, Bash with stdin:** `caldec apply <<'CAL' … CAL`. That's one tool
  call. The agent never writes a file, which also resolves the clash with
  "Never edit `.caldec/`" in AGENTS.md. Quoting the delimiter turns off shell
  expansion, and a delimiter like `CAL` won't collide with code the way `EOF`
  might.
- **Starting with Bash is reasonable even for multi-agent support later.**
  Codex, Cursor, Aider and others can all run shell commands. The rule is to
  keep the engine a library function (`apply(batch) -> Report`) and make the
  CLI a thin wrapper, so an MCP server is a second thin wrapper later. MCP
  adds a typed schema and avoids quoting problems, but it isn't needed to
  start.

## 4. Risks to watch

1. **The instructions cost something in every session.** Keep the `apply`
   docs short, and measure them like the query instructions.
2. **Retries.** One bad batch and its resend can wipe out the savings from
   several good edits. Measure the error rate per batch.
3. **Blind spots.** Caldec-generated changes (imports, formatting) have to be
   predictable or reported, or the agent ends up reading files again to check.
4. **Name-based resolution.** Anything that touches code across files (imports
   today, renames later) needs stricter resolution than the call graph has.
5. **`Edit` may simply win on small edits.** A one-line change with plain
   `Edit` is already cheap. Cal may only pay off for multi-edit or cross-file
   changes. The data decides when agents should use it.

## 5. Plan of work

### Step 0: Measure edit tasks (no code changes to Caldec)

Goal: find out where tokens and turns go in real edit tasks, which sets the
most Cal can possibly save.

**The harness needs three additions** (`benchmarks/bench.py`):

- **Grading by workspace state, not by answer text.** Each task gets a
  `verify` step that runs in the workspace after the agent finishes: a build
  or type check (`cargo check`, `tsc --noEmit` scoped to the package,
  `pytest`) plus task-specific checks (the symbol exists, the old one is gone,
  the test passes).
- **Keep the resulting `git diff` for each run**, so we can compare the size
  of the real change with the tokens written to make it.
- **New metrics** from the stream-json transcripts, which already keep every
  `tool_use` input:
  - output tokens by category: `Edit.old_string`, the unchanged-context share
    of `Edit.new_string`, `Write` content, `Bash`, and everything else
    (reasoning and prose)
  - turns spent on edits
  - context growth: tokens added to the context per task
  - the ratio of edit-tool bytes written to the size of the final diff

**Task mix** (on the existing benchmark repo copies):

| Kind | Example |
|---|---|
| A small single edit | Change a default value, or fix a condition. |
| Several edits in one file | Add a method and update two callers in the same file. |
| A feature across files | Add a field and carry it through the model, the API and a route. |
| Delete or rename | Remove a deprecated function and its call sites. |
| A new file | Add a module and wire it in. |

**Conditions:** `without`, and `with` (Caldec query, as today). Cal will be
measured later as `with + apply` against `with`, because Cal sits on top of
query.

**Run order:** first a **pilot** (1 rep, Haiku only) to check the tasks and
the grading, then the full run (Haiku and Sonnet, 5 reps), watching for the
5-hour usage limit.

### Step 1: Minimum viable Cal

Insert, replace and delete addressed by symbol, plus file creation. Snapshot
semantics, the staleness guard, tree-sitter validation, re-indenting, the
compact report, history and undo, and the opt-in. Then benchmark `with +
apply` against `with` on the step 0 tasks.

### Step 2: Refine with data

Settle all-or-nothing vs. partial apply. Then, ranked by what step 0 shows:
auto-imports, formatter integration, structural operations (move, change a
signature).

## 6. Step 0 pilot results (2026-12-06)

Haiku, 1 rep, two suites (`edit-foundlost`, Python; `edit-caldec`, Rust), five
tasks each, `without` and `with` (query only). Results:
`benchmarks/results/p1206-edit-*-haiku/`. **One rep is a direction, not a
measurement:** single runs vary by ±25% or more.

- **All 20 runs solved their task** (after fixing one check that wrongly
  failed agents for also updating the docs).
- **Output tokens are 17–26% of the cost.** The rest is input: context
  re-read every turn, file reads and test output.
- **Most output is reasoning the transcript doesn't show:** 65–78% of output
  tokens. Edit and Write input is 9–16% of output tokens.
- **The redundancy Cal's addressing would remove** (`old_string` anchors plus
  unchanged lines repeated in `new_string`) **is about 1–4% of total cost.**
  All Edit and Write input together is 2–8%. That's the ceiling for §2's
  first two savings on tasks like these.
- **Agents already batch.** Haiku sent 7 Reads in one request and then 7
  Edits in the next, as parallel tool calls. Every run made all its edits in
  one or two requests, so batching saves few turns.
- **Agents edit through the shell when it's cheaper.** Both rename runs on
  the Rust suite used `sed -i` inside a compound Bash command (the harness's
  read-only Bash list didn't stop it). The `with` run renamed 32 lines in one
  call for $0.0025, against $0.0133 for the `without` run, which ended up
  doing 7 Reads and 7 Edits.
- **Instructions cost too.** Caldec's query instructions are about 840 tokens
  per request (about 1.3% of a small run). Docs for `apply` would add a
  similar fixed cost, which could take up most of a 1–4% saving.

**What this means so far:** on small and medium edits, a symbol-addressed
patch format can't save much, because the waste it targets is small. Cal's
best case hasn't been tested yet: large files edited in the middle, many
scattered edits, big refactors. That's the next measurement.

### 6.1 Best-case run (2026-12-06)

Four tasks built to favour Cal: scattered edits in a 519-line file
(`fl-audit-email`), a signature change with guards removed across files
(`fl-wkb-none`), a flag threaded through a 930-line file (`c-all-hints`), and
a return-type change with 27 call sites (`c-init-struct`). Haiku and Sonnet,
3 reps, `without` and `with`: 48 runs, 47 fully correct (one partly correct).
Results: `benchmarks/results/b1206-best-*`.

| | Edit and Write input, share of cost | The part Cal would remove |
|---|---|---|
| Haiku | 5–6% | **2.8–3.4%** |
| Sonnet | 5–6% | **2.1–2.3%** |
| Highest single task | 10.6% | 6.4% |

- **Cal doesn't reach the 5% bar, even on its best case.** And that's the
  ceiling, before the cost of its instructions (about 1–2%) and of retrying
  malformed batches.
- **With Caldec query, these edit tasks were not cheaper:** Haiku +6%,
  Sonnet +27% (3 reps, so very noisy). Exploration tasks were 21–26% cheaper.
  The difference: for an edit, the agent needs the exact lines to change.
  `grep -n` gives the line text directly. `caldec query` gives symbols and
  ranges, so the agent then reads (Sonnet's `c-init-struct` runs with Caldec
  spent 29% of their cost on reads, against 7% without).

### 6.2 Where the cost goes (all ~990 runs so far)

`benchmarks/costmap.py` splits each run's billed cost by the source of its
tokens, from the exact per-request token counts in the transcripts. The parts
add up to the billed cost within ±2% for every group.

| Source | Share of cost | Can a static tool change it? |
|---|---|---|
| Fixed starting context (system prompt, tools, instructions), re-read every request | 15–55% | Only through fewer requests, plus our own ~880 tokens of instructions. |
| File reads and searches | 30–50% without Caldec, 10–30% with | Yes. This is what query cuts. |
| Caldec's own output | 1–29% of runs with Caldec | Yes: shorter output or fewer calls. |
| Model output (reasoning, tool calls, written answers) | 20–45% | Mostly not. |
| Edit and Write input (Cal's target) | 2–10% | The redundant part is 1–6%. |
| Test and build output | 1–4% | Small on these tasks. |

Agents already batch: 497 of 920 Caldec calls chained several queries, and
edits go out as parallel tool calls. The remaining requests are the ones that
depend on the previous answer.

**Conclusion:** the expensive part of editing isn't writing the change. It's
finding the exact lines and reading around them, plus every extra round trip
re-reading the whole context.

### 6.3 Edit map and short bodies (2026-12-06)

Built in Caldec (178 tests pass):
- **Every call line is kept** on call edges, not just the first per caller
  (`RESOLVER_VERSION` 9).
- **`caldec query --sites <Name>`, the edit map:** the definition, each import
  and every call, each with its line number and text, grouped by file. When
  the name is unique in the project, other lines in those files that mention
  it are added (types, comments).
- **Agent instructions** point to `--sites` for renames and signature
  changes. Before, they told agents to grep.
- **Short bodies were tried and removed:** symbol answers included the body
  of functions of up to 12 lines. Sonnet exploration cost 11–15% more with
  them than with the previous Caldec on the same day (n=15 per suite).

**Drift warning.** The same Caldec binary cost $0.031 per Sonnet
exploration task on 12-05 and $0.047 on 12-06 (more cache creation and more
output). Runs from different sessions can't be compared: an apparent "+27% →
0%" for Sonnet edits was cross-session and is withdrawn. The harness now
interleaves (rep, task, condition) for edit suites, and
`--alt-caldec LABEL=PATH` runs another Caldec build as condition
`with@LABEL`, so builds are compared side by side.

**Same-session results:**

| Comparison | Result |
|---|---|
| Haiku, edit best-case, interleaved, 12 runs each: without / previous Caldec / new Caldec | $0.0058 / $0.0059 / $0.0062. **No measurable difference.** `--sites` was used in 10 of 12 runs. |
| Sonnet, same comparison | **Unfinished:** stopped at the account's 5-hour usage limit (15 of 36 runs per model done). Resume with `--resume --run-id i1206-best-{foundlost,caldec}-sonnet`. |
| Sonnet exploration, new Caldec without bodies against the previous Caldec, same day, not interleaved | $0.038–0.040 against $0.047–0.048 (−17 to −19%, n=15 each). Promising, but this needs an interleaved rerun before it counts. |

**Edit output has a fixed cost per call.** A regression over all 92 edit runs
(R² 0.96–0.98) gives each **Edit call about 150–190 output tokens of its own**
(Sonnet and Haiku), on top of about 1.2–1.6 tokens per token of edit
content. Output costs 5× input. So for many small edits, the number of calls
costs more than their content: Sonnet's 27-call-site task made 20 Edit calls
with about 600 tokens of content, but about 5,300 output tokens.

§6.1 missed this by counting repeated code in bytes. **It brings back a narrow
version of the shelved patch format:** one call that applies many small edits
at the lines the edit map lists:

```
caldec apply <<'CAL'
src/main.rs:78 let init = Project::init(&cwd)?;
tests/agents.rs:15     Project::init(dir).unwrap().project
CAL
```

Each line replaces one listed line. There's no `old_string`: the staleness
guard is that the file must be unchanged since the edit map was printed.
The regression shows correlation, not cause, so only a prototype can tell
whether 20 calls becoming 1 really saves those output tokens. If it does,
that's about 3,000 output tokens, roughly a third of that task's cost.

### 6.4 Same-session results (2026-12-06, evening)

All interleaved, n=3 per task and condition, so differences per task under
about 20% are noise. Costs are higher than earlier in the day for every
condition (drift again); only comparisons within one table hold.

**Sonnet edits** (4 best-case tasks): without $0.0736, previous Caldec
$0.0851 (+16%), new Caldec $0.0777 (+6%). The new build recovers about
half of what the previous one cost, but it is still not cheaper than no
Caldec on edits.

**Exploration, Sonnet** (10 tasks): previous $0.0486, new $0.0470 (−3%).
The −17% seen earlier in the day without interleaving was mostly drift.
Clear wins only on impact and locate tasks (c-impact-write −29%,
c-locate-atomic −22%), which is where `--sites` helps.

**Cal lite** (`with` against `with@apply`, same build, docs differ):

| | Haiku | Sonnet |
|---|---|---|
| Pooled (4 tasks) | $0.0059 → $0.0058 (0%) | $0.0683 → $0.0697 (+2%) |
| c-init-struct (27 call sites) | +4%, Edit calls 20 → 10 | **−25%**: output 5,445 → 3,760, Edit calls 16.7 → 5.7 |
| fl-audit-email (10 sites) | **−19%**, Edit calls 10.7 → 3.7 | +9% (not used) |

`apply` itself worked every time it ran (25–43 edits per batch, no bad
writes). But **9 of the 19 apply calls were refused by the benchmark's Bash
permissions** before they ran, because agents chained other commands after
the batch (`... CAL` then `git diff`, `grep`, `pytest`). Each refusal costs
a turn, and sometimes the agent gave up and used Edit. All three Sonnet
fl-wkb-none runs hit this (+35% there). Real users' permission settings
would refuse the same way, so this is a real failure, not just a harness
artifact.

Fix made (not yet measured): `templates/APPLY.md` now tells agents to run
`caldec apply` as a command on its own.

**Reading:** batching does cut output where it is meant to (the
many-call-site tasks: −19% and −25%, the largest single savings measured
so far). It is neutral or worse on tasks with only a few edits.

### 6.5 Where the edit overhead comes from (Sonnet, `i1206b`)

Cost map in dollars per task, new Caldec against no Caldec:

| Suite | Total | Caldec output | Saved on reads + search | Base context |
|---|---|---|---|---|
| best-caldec (Rust) | −$0.0004 | +$0.0052 | −$0.0057 | −$0.0005 |
| best-foundlost (Python) | +$0.0086 | +$0.0093 | −$0.0033 | −$0.0032 |

**The instructions aren't the overhead:** base context is slightly *lower*
with Caldec. On Rust, Caldec pays for itself. On Python, the gap is one
task. In fl-audit-email every run starts with `caldec query` on the
519-line router (6–8 KB, about a third of the file), then greps the same
file anyway. `caldec query --sites log_event` would have listed the 10 lines
the task changes, in about 1 KB. Agents reach for the file view because the
prompt names the file, not the function.

Shortening decorator arguments in Python views was checked and saves only
13% of that view: not worth it. The bigger lever is getting agents from
"change X in this file" to the edit map. The `--sites` hint can't do that
(it only shows once `--sites` is used). One option: when a file view shows
a function called from many places in the file, it could add a line like
`log_event: 10 calls here (--sites log_event lists them)`.

### 6.6 Cal lite rerun: documented against hinted (`c1206b`)

Same build, three ways to tell agents about `caldec apply`, interleaved,
n=3 per task:
- `with`: not mentioned;
- `with@apply`: in AGENTS.md, now with "run it on its own";
- `with@hint`: only as one line at the end of `--sites` output with 6 or
  more sites.

| | Haiku | Sonnet |
|---|---|---|
| Not mentioned | $0.0053 | $0.0693 |
| In AGENTS.md | $0.0062 (**+19%**) | $0.0626 (−10%) |
| Hint in `--sites` | $0.0055 (+5%, noise: never used) | $0.0612 (**−12%**) |
| c-init-struct, Sonnet | | $0.1269 → $0.0752 docs (−41%), $0.0864 hint (−32%) |

- **Sonnet uses the hint every time:** it saw it in 6 runs and applied in
  all 6. On c-init-struct, Edit calls fell from 18 to 1–3 and output from
  6,040 to 2,758–3,549 tokens.
- **Haiku ignores the hint** (shown in 8 runs, used in none) and misuses
  the docs. On fl-audit-email it made 12 Edit calls instead of 4 and cost
  73% more: the instructions add work without the batching.
- **Permission refusals are mostly gone:** 2 in 16 calls, down from 9 in 19.
- **The parse guard caught a real mistake:** a batch that left a struct
  unclosed was refused, and the agent fixed it on the next try. The error
  said "near line 1", which was unhelpful. It now lists the batch's edits to
  that file.
- **Quality held:** the failed grades are in runs that didn't use `apply`,
  or match the plain build's failure rate.

**Reading:** the hint gets the savings with none of the cost. It only
appears when there are many edits to make, and Haiku pays nothing for
ignoring it. Recommended as the default; the AGENTS.md text should stay off.

### 6.7 Confirmation run, and a second measurement bias (`k1206`, 2026-12-07)

The current build (`--sites` hint and `repeated calls:` line in file views)
against the same build with both off. All 14 edit tasks, 3 reps, both
models, plus 10 exploration tasks on Sonnet. 228 runs, grades 100% everywhere.

**Bias found:** interleaved runs share the prompt cache. A condition run
right after another with the same prefix (system prompt, AGENTS.md) skips the
first request's cache write: 154 tokens written against 1,903. That made the
second condition look 10–15% cheaper; in real use the write is the same for
both. `bench.py` now records `first_cache_write` and `cost_adj_usd` (that
write priced as a read) and compares conditions by it. Earlier results
corrected below.

| Comparison | As billed | Adjusted |
|---|---|---|
| Hint + note, Sonnet edits (14 tasks) | −14% | **−3%** (cheaper on 8/14) |
| Hint + note, Haiku edits (14 tasks) | −18% | **−12%** (9/14) |
| Hint + note, Sonnet exploration (10 tasks) | −11% | **−0.5%**: no cost, as intended |
| §6.6 hint, Sonnet / Haiku | −12% / +5% | −12% / +5% (same prefix, no bias) |
| §6.6 AGENTS.md text, Sonnet / Haiku | −10% / +19% | **−17%** / +13% |
| §6.4 new Caldec against none, Sonnet edits | +6% | **+10%** |

**Reading:**
- The gains are real but concentrated in tasks with many edit sites:
  c-init-struct −32% on both models; Sonnet fl-rename-throttle and
  c-search-limit, Haiku c-rename-adapter. Elsewhere it's noise.
- Haiku gains more from the note than from the hint: it uses `--sites`
  (it ran in 27 of 42 runs) but rarely `apply`.
- On Sonnet, the AGENTS.md text beat the hint (−17% vs −12%), but it costs
  Haiku 13%. The hint stays as the default; a short AGENTS.md line could be
  retested now that the bias is gone.
- **Still open:** Caldec on Sonnet edits costs more than no Caldec (+10%
  adjusted, previous build, 4 tasks). Edits are where Caldec has the least to
  offer: the agent has to open the file anyway.

### 6.8 Caldec against no Caldec on all 14 edit tasks (`n1207`, adjusted costs)

| | Without | With | Change | Tasks cheaper |
|---|---|---|---|---|
| Sonnet | $0.0566 | $0.0540 | **−4.6%** | 8/14 |
| Haiku | $0.0037 | $0.0041 | **+11.9%** | 5/14 |

Grades are equal (100%; one Haiku task at 92% in both).

**Where it loses:**
1. **Renames.** Without Caldec, agents rename with one
   `grep -rl | xargs sed -i`. Haiku c-rename-adapter costs $0.0013 in 4 turns
   that way. With Caldec, the instruction "to rename a symbol or change its
   signature, `--sites` lists…" sent Haiku down the edit map to 33 Edits:
   $0.0081, +524%, which alone is most of Haiku's pooled loss. Sonnet ran sed
   and then an `apply` batch as well (+52%).
2. **Haiku chains queries with full reads.** It sends commands like
   `caldec query src/main.rs; sed -n 1,200p src/main.rs`, paying for both.
   That's agent habit, not something Caldec's output can fix.
3. **A lookup miss.** `--sites src/project.rs#init` answered "no symbol
   named": the symbol is `Project.init`.

**Fixed:**
- **`caldec rename <Name> <NewName>`:** renames at every site the edit map
  lists (definition, imports, calls, and other mentions when the name is
  unique), as whole words. That's one call, as cheap as sed, and narrower:
  other symbols with the same name are left alone. It reindexes first, so
  there are no stale line numbers. It refuses invalid or clashing names, and
  results that break the syntax. It reports what it didn't cover (docs,
  config). AGENTS.md and SKILL.md now point renames to it, and `--sites` to
  signature changes.
- **`file#name` also finds a member called `name` in that file.**
- **AGENTS.md no longer says Caldec is read-only.** Now `caldec query` is
  read-only, and `rename`/`apply` write.

**Tried on a copy of the Rust repo:** `caldec rename adapter_for
language_adapter` changed 32 lines in 7 files in one call. No `adapter_for`
was left anywhere, the copy builds, and the task's grader passes it on all
three checks. The rerun against no Caldec is `n1207b-*`.

### 6.9 Rerun with `caldec rename` (`n1207b`, adjusted costs)

| | Without | With | Change | Tasks cheaper |
|---|---|---|---|---|
| Sonnet | $0.0579 | $0.0475 | **−18.0%** (was −4.6%) | 9/14 |
| Haiku | $0.0036 | $0.0039 | **+7.4%** (was +11.9%) | 6/14 |

- **Agents used `caldec rename` in every rename run (12 of 12).**
  - Sonnet: c-rename-adapter −81% (14.7 → 3.3 turns), fl-rename-throttle −75%.
  - Haiku: −38% and −28%.
  - Grades stayed at 100%.
- **Haiku's remaining loss is mostly fl-audit-email (+163%).** One of its
  three runs looked like the runs without Caldec; another tried `sed -i`,
  was refused, and fell back to 10 single Edits.
- **Harness bug:** edit suites never allowed `sed -i`. It was refused 44
  times across both conditions and got through only as
  `… | xargs sed -i` (because `xargs` is allowed). Fixed: `sed -i` is now in
  every edit suite's `allowed_bash`. Earlier edit results carry that
  handicap on both sides.

### 6.10 Fair comparison: `sed -i` allowed (`n1207c`, adjusted costs)

| | Without | With | Change | Tasks cheaper | Grades |
|---|---|---|---|---|---|
| Sonnet | $0.0519 | $0.0443 | **−14.6%** | 7/14 | 100% → 100% |
| Haiku | $0.0036 | $0.0032 | **−9.1%** | 9/14 | 99.4% → 100% |

This is the first run where Caldec is cheaper than no Caldec on edit tasks
for both models.

- **Renames are the biggest win, even against sed.** Agents without Caldec
  now sed every rename (3/3). `caldec rename` still beats it: Sonnet −53% and
  −79%, Haiku −35% and −66%. Sed needs a grep to find the files first, and a
  build-and-fix pass afterwards.
- **Large changes win:** Sonnet c-files-command −51% and c-init-struct −22%.
- **Small edits in one file still lose a little:** Sonnet c-all-hints +30%,
  fl-limiter-clock +29%, fl-report-contact +21%; Haiku fl-audit-email
  +84% ($0.0016 → $0.0030). For these, the agent's first grep already finds
  everything, and the Caldec query is extra.
- **Permission refusals are about even** (43 without, 49 with), mostly
  compound commands such as `sed -i … && cargo build`. They don't skew the
  comparison.

## 7. Open questions

1. **Small single-file edits** (§6.10) are where Caldec still costs extra.
   Option: AGENTS.md could say a task that names one file and one change can
   skip Caldec. That risks steering agents away from it when it would help;
   it would need a test.
2. **Haiku's query-plus-cat habit** (§6.8 point 2): leave it, or word
   AGENTS.md against it? Retest if worded.
3. **Commit point.** `caldec apply`, `caldec rename`, the edit map, the
   `--sites` hint, the `repeated calls:` line and the harness fixes are all
   uncommitted.

## 8. Notes

_(Space for your replies and new ideas.)_
