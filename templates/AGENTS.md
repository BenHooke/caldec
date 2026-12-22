## Caldec: start with `caldec query`

This project has a Caldec index of its TypeScript, Rust and Python code. One
query replaces a grep and the file reads that follow it.

```
caldec query <<'TASK'           # a new task: paste it whole, as given. One map of
<the task, as given>            # the code it touches, with line ranges to read
TASK
caldec query <word> [<dir>/]    # any name or topic word: its definition and users,
                                # or the source that mentions it
caldec query <file> | <dir>/    # contents, imports, users, line ranges
caldec query                    # orient: dirs, most-used symbols, packages
caldec query --sites <Name>     # every line a change to it touches
caldec rename <Name> <NewName>  # rename it everywhere, in one call
caldec apply <<'CAL'            # edit lines by the numbers an answer showed, many
<path:N text, path:N+ text>     # files at once; prints the result, no need to re-read
CAL
```

- **Sonnet or Opus: your first call is a subagent.** Every code change, bug
  fixes too, goes to `caldec-worker` as given, before any query or read.
  Then run the checks and read only the `git diff` hunks in doubt.
  Questions go to `caldec-scout`. Haiku or no subagents: use the map.
- Answers are short and complete: don't pipe them to `head`. Source in them is
  exact: edit from it, don't read those files again. `--code` adds a symbol's source.
- **Query, then read.** Run queries on their own (no `cat` or `sed` in the
  same command) and read the answer first. Then read only the line ranges it
  gives (`sed -n 120,160p file`), never whole files.
- Several at once: `caldec query A B src/c.ts`. To trace a flow, follow `calls`.
- Adding a field like an existing one: `--sites Class.field` lists its every use.
- Grep for config, comments and docs: it answers from code.
- `12-30` lines, `→` calls, `←N` used in N files; `path#Name` when a name is
  ambiguous. Never edit `.caldec/`.

More: `.claude/skills/caldec/SKILL.md`.
