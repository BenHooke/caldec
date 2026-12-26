# Past benchmarks

Every benchmark Caldec has published, newest first. In each one, fresh Claude
Code agents did the same work with and without Caldec. They weren't told
about Caldec, and found it through what `caldec init` sets up. Every run was
graded automatically. To run the benchmark on your own code, see
[benchmarking.md](benchmarking.md).

Compare results within one benchmark, not across them. Caldec changed between
benchmarks, and so did Claude Code: a newer version changed how much agents
read without Caldec, which moved the baselines.

## December 25, 2026: Java and C++

Claude Code 2.1.346, the same instructions as December 21, and a newer index
(it now indexes JavaScript member assignments and uses less memory; Java and
C++ graphs are unchanged by it). Two new sessions of three features each on
public repos, built offline in a sandbox: gson at e44a74a (Java, 21 checks)
and leveldb at 2946558 (C++, 18 checks). leveldb's tasks ask for tests;
gson's say not to add them, because JUnit can't be fetched offline. Sonnet,
5 runs each way per session (20 runs), on one day, interleaved. No runs were
excluded.

| Repo | Work | Sonnet, without → with | Change | Time | Checks passed (without → with) |
|---|---|---|---|---|---|
| gson | features | $0.257 → $0.076 | **−71%** | 1.40× | 100% → 100% |
| leveldb | features | $0.161 → $0.077 | **−52%** | 1.56× | 100% → 100% |

- Sonnet handed the work off and the worker used Caldec in all 10 runs with
  Caldec; no run without it used Caldec. No commands were refused.
- These are the only Java and C++ sessions so far, both feature work. Bug
  fixes in these languages haven't been measured.

## December 21, 2026: Sonnet hands off every change

Claude Code 2.1.346. `caldec init` now tells Sonnet and Opus that their first
call is the `caldec-worker` subagent for every code change, bug fixes too,
before any query or read of their own. Before, Sonnet often ran the task map
itself and then did the work without handing it off, mostly on bug fixes.
Same sessions as December 20 (every task asks for tests), Sonnet, 5 runs each
way per session (60 runs), on one day. No runs were excluded.

| Repo | Work | Sonnet, without → with | Change | Time | Checks passed (without → with) |
|---|---|---|---|---|---|
| A Next.js + FastAPI app | features | $0.588 → $0.118 | **−80%** | 1.45× | 99.1% → 93.9% |
| A Rust + SvelteKit app | features | $0.463 → $0.099 | **−79%** | 1.78× | 100% → 95.7% |
| A FastAPI + React app | features | $0.304 → $0.078 | **−74%** | 1.50× | 82.2% → 100% |
| healthchecks (Django) | features | $0.237 → $0.091 | **−61%** | 2.32× | 100% → 100% |
| healthchecks, with planted bugs | bug fixes | $0.118 → $0.057 | **−52%** | 1.43× | 100% → 100% |
| The FastAPI + React app, with a bug | bug fixes | $0.109 → $0.083 | **−24%** | 1.52× | 100% → 100% |

- Sonnet handed the work off in 28 of 30 runs (all but two on the FastAPI +
  React bug).
- Missed checks with Caldec: in 3 of 30 runs the subagent left out most of
  one of the three changes (message pins on the Rust app; memory pins and
  part of the greeting change on the Next.js app), and Sonnet passed on its
  report without checking. Without Caldec, 2 of 30 runs missed checks; one
  of them left out the FastAPI + React app's nearby search.

## December 20, 2026: every task asks for tests

Claude Code 2.1.346, same Caldec setup as December 17. In later runs, Sonnet
without Caldec stopped writing tests and docs for the healthchecks features
(3.4 test files a run on December 17, none later), while Caldec's Haiku
worker kept writing them, so the two sides were no longer doing the same work.
The feature tasks now end with "add tests for each change"; the bug tasks
already asked for a regression test. 5 runs each way per session for Sonnet and
for Haiku (120 runs), over two days.

| Repo | Work | Sonnet, without → with | Change | Checks passed (without → with) |
|---|---|---|---|---|
| A Next.js + FastAPI app | features | $0.644 → $0.134 | **−79%** | 99.1% → 100% |
| A Rust + SvelteKit app | features | $0.460 → $0.110 | **−76%** | 100% → 100% |
| healthchecks (Django) | features | $0.241 → $0.114 | **−53%** | 100% → 100% |
| A FastAPI + React app | features | $0.311 → $0.228 | **−27%** | 100% → 100% |
| healthchecks, with planted bugs | bug fixes | $0.123 → $0.099 | **−20%** | 100% → 96.0% |
| The FastAPI + React app, with a bug | bug fixes | $0.106 → $0.095 | **−11%** | 100% → 100% |

- Wall time with Caldec was about 2–2.5× longer on the healthchecks and Rust
  features, 1.4× on the other two feature sessions, and about the same on the
  bug sessions.
- On the FastAPI + React features, Sonnet handed the work to the subagent in
  2 of 5 runs ($0.10 and $0.09) and did it itself in the other 3 (about
  $0.32, close to without Caldec).
- The missed checks with Caldec were one run's two daylight-saving checks in
  the planted-bugs session, the same bug missed on December 17.

Haiku, doing the work itself with Caldec:

| Repo | Work | Haiku, without → with | Change | Checks passed (without → with) |
|---|---|---|---|---|
| A Next.js + FastAPI app | features | $0.389 → $0.216 | **−45%** | 96.5% → 97.4% |
| A Rust + SvelteKit app | features | $0.053 → $0.096 | +81% | 100% → 100% |
| healthchecks (Django) | features | $0.068 → $0.046 | **−32%** | 100% → 100% |
| A FastAPI + React app | features | $0.049 → $0.049 | +2% | 100% → 100% |
| healthchecks, with planted bugs | bug fixes | $0.025 → $0.027 | +8% | 92.0% → 96.0% |
| The FastAPI + React app, with a bug | bug fixes | $0.017 → $0.021 | +26% | 95.6% → 91.1% |

- Haiku's costs vary a lot from run to run. On December 17 the Rust app
  came out at −25%, but that rested on one run without Caldec that cost
  $0.12 against about $0.045 for the other four.
- The costly Haiku runs with Caldec are the ones that make dozens of small
  edits (up to 50) instead of writing whole files from the shell, which is
  what Haiku without Caldec does on the Rust app.

## December 17, 2026: Haiku subagents

Claude Code 2.1.346. In this version, `caldec init` also sets up Haiku
subagents that Sonnet hands changes and questions to.

**Code changes.** Each run is a working session in one conversation: three
features one after another, or three bug reports described only by their
symptoms. Hidden tests check the final code. With Caldec, Sonnet hands each
change to a Haiku subagent that `caldec init` sets up (`caldec-worker`), then
runs the checks and reviews the diff; Haiku does the work itself. 5 runs each
way per feature session, 3 per bug session (112 runs).

| Repo | Language | Work | Sonnet | Haiku | Checks passed, Sonnet (without → with) |
|---|---|---|---|---|---|
| [healthchecks/healthchecks](https://github.com/healthchecks/healthchecks) (Django) | Python | features | **−58%** | +6% | 100% → 100% |
| A Next.js + FastAPI app | Python | features | **−57%** | **−55%** | 99.1% → 100% |
| A Rust + SvelteKit app | Rust | features | **−54%** | **−25%** | 100% → 100% |
| A FastAPI + React app | Python | features | **−35%** | **−29%** | 100% → 100% |
| healthchecks, with planted bugs | Python | bug fixes | **−21%** | +9% | 100% → 93.3% |
| The FastAPI + React app, with a bug | TypeScript, Python | a front-end change, bug fixes | **−18%** | +18% | 100% → 100% |
| **Features (average)** | | | **−51%** | **−26%** | 99.8% → 100% |
| **All 6 (average)** | | | **−41%** | **−13%** | 99.9% → 98.9% |

- The saving is largest on feature work, where Haiku does most of the
  reading and writing. On short bug fixes, Sonnet's own start-up and review
  are most of the cost.
- Sessions with the subagent took about 2.3× as long, because it works one
  step at a time.
- The one check the Sonnet sessions missed with Caldec is a hard bug (two
  overlapping runs of a job). It was missed in 1 of 3 runs here, and in 1 of
  5 runs either way across this benchmark and an earlier probe.
- Haiku checks passed: 98.0% → 99.3%. Haiku's saving comes from long
  sessions, where without Caldec it sometimes goes round in circles. On
  short bug fixes, Caldec's instructions cost it a little.

## December 13, 2026: task maps and working sessions

Claude Code 2.1.346. In this version, a task given to `caldec query` returns a
map of the code it touches, and `caldec apply` edits by line number.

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

## December 5, 2026: questions only

Code-exploration questions, 5 runs each way per question (900 runs in all).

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
