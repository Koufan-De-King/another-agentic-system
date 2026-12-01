---
sidebarTitle: "0116 · The agent guide is an index"
---

# ADR 0116 — The agent guide is an index and its detail lives on reference pages

- **Status:** accepted (2026-11-29), decided by the owner, stephane-segning

## Decision

`CLAUDE.md` keeps the rules that override a skill, the eight invariants as one line each, and the commit types. It stays under 400 words, held by `context-budget --strict` in the docs CI. Its layout table, skills, development agents, working rules and status move, unchanged, to reference pages.

It builds on [ADR 0113](0113-docs-for-people-and-docs-for-agents-live-apart.md), which keeps the two trees. This ADR adds `reference/` to each: `docs/reference/` for people, `.agents/docs/reference/` for agents.

## Options

| Option | Why not / good | Bad |
|---|---|---|
| Leave the guide at 3,400 words | Nothing moves | Over budget; agents load it every turn |
| Delete the detail | Short | Facts lost |
| Move it to reference pages (chosen) | Nothing lost; the guide stays an index | Four agent pages have no page for people |

## Consequences

| Change | Effect |
|---|---|
| Four pages in `.agents/docs/reference/` | Named in `AGENT_ONLY` of `tools/docs-check`: they hold evidence, with no answer to pair |
| `docs/reference/status.md` | Status stays readable on the site, under Overview |
| Docs CI | Adds `context-budget --strict` and `prose-check --strict --diff` |
| Deferred | Every other page: the largest are `dev/README.md`, `docs/orchestrator.md`, `deploy/chart/README.md` and `docs/api/agui.md`. Moving them costs more than it returns now; the next pass takes them |
