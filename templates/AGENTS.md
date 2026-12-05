## Caldec: use it first

This project has a Caldec index of its TypeScript, Rust and Python code. **For
questions about code structure (where something is defined, how it works, what
calls what, what a change affects), your first step is `caldec query`, not
Grep, Glob, or reading files.** It returns the structure, with exact line ranges, in a
fraction of the tokens. It's read-only as far as your project goes (it only
updates its own cache in `.caldec/`), so it's fine to use in read-only tasks.

```
caldec query                    # orient: dirs, most-used symbols, packages
caldec query <dir>/ | <file>    # contents, imports, users, symbols + line ranges
caldec query <Name>             # definition, callers, callees
```

- Unsure of the exact name? Query a fragment (`caldec query createOne`). It
  lists matching symbols, most used first.
- To trace a flow, query the entry symbol and follow its `calls` and `callers`.
- Then read only the line ranges it gives you.
- Caldec indexes declarations, not text. Go straight to Grep for config
  values, env vars, string literals, comments, docs, and files in other
  languages. Also grep for a symbol's name before changing its signature,
  because calls are matched by name and inherited or dynamic calls can be
  missed.
- If you answer without Caldec, add one line to your answer saying why:
  `caldec: skipped (<reason>)`.
- Notation: `12-30` lines, `→` calls, `←N` used in N files. A bare `Name` is
  in this file or unique in the project (query it as is), and `path#Name` is
  used when the name is ambiguous. Paths work from any directory. Never edit
  `.caldec/`.

Full reference: `.claude/skills/caldec/SKILL.md`.
