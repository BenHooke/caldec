## Caldec: start with `caldec query`

This project has a Caldec index of its TypeScript, Rust and Python code. One
query replaces a grep and the file reads that follow it.

```
caldec query <word> [<dir>/]    # any name or topic word: its definition and users,
                                # or the source that mentions it
caldec query <file> | <dir>/    # contents, imports, users, line ranges
caldec query                    # orient: dirs, most-used symbols, packages
caldec query --sites <Name>     # every line a change to it touches
caldec rename <Name> <NewName>  # rename it everywhere, in one call
```

- **Start with it** to find code, trace a flow, or add or change a feature.
  Skip it when the task names the exact file and spot: just edit.
- Answers are short and complete: don't pipe them to `head`. Source in them is
  exact: edit from it, don't read those files again.
  Otherwise read only the line ranges it gives. `--code` adds a symbol's source.
- Several at once: `caldec query A B src/c.ts`. To trace a flow, follow `calls`.
- To add a field like an existing one, `--sites Class.field` lists every line using that field.
- Grep for config, comments and docs: it answers from code.
- `12-30` lines, `→` calls, `←N` used in N files; `path#Name` when a name is
  ambiguous. Never edit `.caldec/`.

More: `.claude/skills/caldec/SKILL.md`.
