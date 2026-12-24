# Benchmarking Caldec on your own project

These steps measure whether Caldec saves tokens on your code, in the same way
as the results in the README and [past_benchmarks.md](past_benchmarks.md), so results from different people can be
compared. A benchmark spends real tokens: start small (step 5).

## What you need

- Caldec built and on your `PATH` (see the README).
- [Claude Code](https://docs.claude.com/en/docs/claude-code) and `jq`.
- A project in a supported language (TypeScript, JavaScript, Python, Rust, Java, C#, C, C++ or shell), in git.

## 1. Make two copies of your project

Agents run in copies, never in your working tree.

```sh
git clone ~/code/myproject ~/bench/without
git clone ~/code/myproject ~/bench/with
cd ~/bench/with && caldec init && caldec index
```

- `with` has Caldec's index, its `AGENTS.md` section and its skill.
- `without` has none of them. Check that it has no `.caldec/` folder and no
  Caldec section in `AGENTS.md` or `CLAUDE.md`.
- If the project has a `CLAUDE.md`, Claude Code may read it instead of
  `AGENTS.md`, where `caldec init` writes its section, so the `with` agents may
  only find Caldec through its skill. Keep that as it is (it's what you'd get
  in real use), but check in step 5 that they do use Caldec, and say so in
  your report.

Don't tell the agents about Caldec in the prompt. They should find it through
what `caldec init` set up, as a real user's agent would.

## 2. Write the tasks before you run anything

Write them in a file, one per line (`tasks.txt`), and don't change them once
you've seen a result.

- **Questions** (a good start, and cheap): "Where is X defined and what calls
  it?", "Trace what happens when Y", "What would changing Z affect?". For each,
  write down beforehand the file paths and names a correct answer must include.
- **Code changes** (costlier, closer to real work): a feature or fix your own
  tests can check. Best: three related changes in one prompt, done one after
  another, like a working session. That's where Caldec saves the most.
- Write tasks from the code and your own knowledge, without running Caldec on
  them first. A task chosen because Caldec handles it well skews the result.
- Mix sizes and parts of the codebase. Avoid tasks about config files, env
  vars or docs: Caldec doesn't index those.

## 3. Run each task in both copies, alternating

Every run is a fresh agent. Alternate `without` and `with`, so changes over
time (load, model updates) hit both sides equally.

```sh
#!/bin/sh
# bench.sh MODEL REPS: runs every line of tasks.txt in both copies, alternating.
model=${1:-sonnet}; reps=${2:-3}
mkdir -p results
for rep in $(seq "$reps"); do
  n=0
  while IFS= read -r task; do
    n=$((n + 1))
    for cond in without with; do
      (cd ~/bench/$cond && git checkout -q . && git clean -fdq -e .caldec &&
        claude -p "$task" --model "$model" --output-format json \
          --allowedTools "Read,Grep,Glob,Bash") \
        > "results/$n-$cond-$rep.json"
    done
  done < tasks.txt
done
```

- `git checkout` and `git clean` reset each copy between runs, keeping
  Caldec's index. For code changes, run your tests on the copy before resetting
  it, and save the result next to the run's JSON.
- `--allowedTools "...,Bash"` lets agents run any shell command without asking,
  `caldec` included. Run only in throwaway copies, or narrow it to the commands
  your tasks need.
- Use the same Claude Code version and model for the whole benchmark.

## 4. Grade, then compare

- Grade every run before looking at costs: an answer counts only if it names
  what you wrote down in step 2, a change only if your tests pass. A cheap
  wrong run isn't a saving.
- Cost per run is `total_cost_usd` in each JSON file:

```sh
for cond in without with; do
  printf '%s: ' "$cond"
  jq -s 'map(.total_cost_usd) | add / length' results/*-"$cond"-*.json
done
```

- Report the mean cost per run for each side, the change in percent, the
  number of runs, and correctness for each side. Compare task by task first:
  one expensive task can dominate the average.

## 5. Spend in small steps

1. **Probe:** 3–5 tasks, 1–2 runs each way. Read a few transcripts and check
   that the agents behave sensibly, and that the `with` agents find Caldec.
2. **Checkpoint:** about 40 runs in all. If there's no sign of a difference,
   stop here.
3. **Full run:** about 80 runs, only if the checkpoint's result holds up.

As a guide, a question costs a few cents with Sonnet, and a three-change
session $0.20–0.60. Haiku costs about a tenth of that.

## 6. Report honestly

- Report every task you ran. If you leave some out of an average (too few
  runs, a broken task), use one rule for all of them, say so, and still list
  them.
- Say what you measured: language, project size, number of tasks and runs,
  model, Claude Code version and Caldec commit.
- Results vary from run to run, so a few percent either way isn't a result.

Sharing your results, good or bad, helps: open an issue with your table and
setup.
