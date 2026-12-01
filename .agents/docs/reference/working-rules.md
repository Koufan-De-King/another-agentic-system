# Working rules, commands and related repositories

For agents. The index is [`CLAUDE.md`](../../../CLAUDE.md), which moved the full text of its *Writing docs*, *Code*,
*Commands*, *Commits*, *Pull requests* and *Related repositories* sections here. It keeps the commit types, because
`tools/commit-lint.sh` and the commit-lint workflow cite its *Commits* section. This page is not published: the site
builds from `docs/` only.

## Writing docs

`docs/` is for people and is what the site publishes: the answer first, tables, Mermaid pairs, file names but no `path:line`.
`.agents/docs/` is for agents (procedures, evidence, the gates), at the same relative path, and the two link both ways (ADR 0113).
This file is the agents' index.

- **Decisions are ADRs.** New file `docs/decisions/NNNN-kebab-title.md` (next number), added to the README's Decisions table. Change a
  past decision by amending it with a dated status note, or superseding it with a new ADR — never silently rewriting it. Skill: `write-adr`.
- **Mark facts** as *verified* (with date and source) or *unverified*.
- **Screenshots are the web's own.** `pnpm screens` (in `web/`) writes `web/e2e/__screens__/<device>-<scheme>-<state>.png`; docs link those
  files (never copies), as a `<picture>` of the `-light-` and `-dark-` file, with alt text that says what the screen shows and a caption
  that says it comes from the web's mock server. Renaming a screen breaks the docs that embed it: `tools/docs-check` fails on it (it reads
  `![]()` and the `src` and `srcset` of HTML tags).
- **Processes are diagrams.** A Mermaid pair — `sequenceDiagram` for the interaction, `stateDiagram-v2` for the lifecycle — then prose.
- **Open questions are never deleted**: they move between Open / Closed / Moved in `docs/open-questions.md`.

## Code (when it starts)

Every crate under `orchestrator/crates/` and `orchestrator/bin/` has a `README.md` next to its `Cargo.toml` (and `readme = "README.md"`
in the manifest); update it in the same PR as any change to the crate's public API, environment variables or tests. `tools/docs-check`
fails when a crate has no README and checks its relative links; it cannot check accuracy, so review does.

Rust: `thiserror` in library crates, `anyhow` in binaries, no `f64` for time or money, `jiff` for time, `tokio-postgres` (pools and
connections through `orch-pg-connect`, migrations through `orch-pg-migrate`; no `sqlx`, which `tools/sqlx-out-check.sh` keeps out of the
lockfile) + `axum`. The `core` crate stays free of async and I/O so the compiler enforces purity.

## Commands

```sh
npm --prefix tools/docs-check ci          # once per clone
node tools/docs-check/check-docs.mjs      # every diagram parses, every relative link and image resolves, no conflict marker
npm --prefix tools/agui-conformance ci    # once per clone, for the next line
node tools/agui-conformance/check.mjs     # every AG-UI golden reads cleanly through the reference client
node tools/agents/sync.mjs                # after editing .agents/agents: writes the links and adapters
node tools/agents/sync.mjs --check        # (also in CI) every agent link and adapter matches .agents/agents
sh tools/check-private-names.sh           # (also in CI) no tracked file names a private repository or its org
sh deploy/chart/tests/render-check.sh     # needs helm: the chart's guarantees on its render and its refusals (also in CI, deploy.yml)
cargo deny --manifest-path orchestrator/Cargo.toml check   # licences, advisories, bans, sources (orchestrator/deny.toml; also in CI)
git config core.hooksPath .githooks       # once per clone: local Conventional Commits hook
```

## Commits

- Conventional Commits, enforced by `tools/commit-lint.sh` (local hook and CI): `<type>[(scope)][!]: <description>`, types `feat fix docs style refactor perf test build ci chore revert`; the PR title is validated too.

## Pull requests

- Work on a branch; open a PR against `main`. `gh` and `git push` need the interactive zsh profile for credentials: `zsh -i -c 'git push …'`.
- The body must follow `.github/PULL_REQUEST_TEMPLATE.md` (AI governance): Summary with a source-of-truth link, Intent, Scope, Verification
  with evidence, Risk, AI Usage Declaration, Reviewer Focus. The `AI Governance` check fails otherwise.
  Source: https://adorsys-gis.github.io/ai-governance/
- Checks: `AI Governance`, `Commit Lint`, `Docs`.

## Related repositories

- `vymalo/another-agentic-platform` — the agent platform (first-class, optional agent host).
- `vymalo/another-agentic-images` — toolchain images.
- `vymalo/another-adam-rs` — adam-coder, the default A2A coding agent; also the adam-rs library (see the pending ADR 0015).
