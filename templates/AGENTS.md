## Caldec: start with `caldec query`

Caldec indexes this project's code: one query replaces a grep and the file
reads after it.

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
  fixes too, goes to `caldec-worker` as given, before any query or read,
  unless the task names the file and the change, or the user wants speed or
  you to do it: then do it yourself. Renames: `caldec rename`. Then run the
  checks and read only the `git diff` hunks in doubt. Questions go to
  `caldec-scout`. Haiku or no subagents: use the map.
- Answers are complete (no `| head`) and their source is exact: edit from it
  without re-reading. `--code` adds a symbol's source.
- **Query, then read**: run queries on their own, then read only the line
  ranges they give (`sed -n 120,160p file`), never whole files.
- Several at once: `caldec query A B src/c.ts`. To trace a flow, follow `calls`.
- Adding a field like an existing one: `--sites Class.field` lists its every use.
- Grep for config, comments and docs: it answers from code.
- `12-30` lines, `→` calls, `←N` used in N files; `path#Name` when a name is
  ambiguous. Never edit `.caldec/`.

More: `.claude/skills/caldec/SKILL.md`.
