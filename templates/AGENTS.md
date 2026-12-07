## Caldec: use it first

This project has a Caldec index of its TypeScript, Rust and Python code. **For
questions about code structure (where something is defined, how it works, what
calls what, what a change affects), your first step is `caldec query`, not
Grep, Glob, or reading files.** It returns the structure, with exact line ranges, in a
fraction of the tokens. `caldec query` only writes its own cache in
`.caldec/`, so it's fine to use in read-only tasks.

```
caldec query                    # orient: dirs, most-used symbols, packages
caldec query <dir>/ | <file>    # contents, imports, users, symbols + line ranges
caldec query <Name>             # definition, callers, callees
caldec query --sites <Name>     # before editing it: every line to change, with its text
caldec rename <Name> <NewName>  # rename it everywhere it's defined, imported and used
```

- Unsure of the exact name? Query a fragment (`caldec query createOne`). It
  lists matching symbols, most used first.
- To trace a flow, query the entry symbol and follow its `calls` and `callers`.
- Then read only the line ranges it gives you.
- To rename, use `caldec rename` (one call; other symbols with the same
  name are left alone). To change a signature, edit from `--sites` instead
  of grepping and reading files.
- Caldec indexes declarations, not text. Go straight to Grep for config
  values, env vars, string literals, comments, docs, and files in other
  languages.
- If you answer without Caldec, add one line to your answer saying why:
  `caldec: skipped (<reason>)`.
- Notation: `12-30` lines, `→` calls, `←N` used in N files. A bare `Name` is
  in this file or unique in the project (query it as is), and `path#Name` is
  used when the name is ambiguous. Paths work from any directory. Never edit
  `.caldec/`.

Full reference: `.claude/skills/caldec/SKILL.md`.
