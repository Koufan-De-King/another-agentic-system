# Agent guide — another-agentic-system

`AGENTS.md` is a symlink to this file. Edit `CLAUDE.md` only.

## What this is

A protocol-agnostic **orchestration layer** for multi-agent work: a chat surface (Next.js + assistant-ui) and a stateless
Rust orchestrator over one Postgres event log. It drives any A2A agent, uses tools over MCP, reacts to webhooks, and can be
driven the same way. Where the build stands: [status](docs/reference/status.md).

## How we work

This repository follows AA-SSDLC. Load the `aa-ssdlc` skill before any change. It holds the
gates, the risk tiers and the documentation rules. Install or update the skills with
`npx skills add vaam-apps/aa-ssdlc`, pinned in `skills-lock.json`.

Rules of this repository that override the skills:

- ADRs use `write-adr`'s format and numbering in `docs/decisions/`, indexed in the README's Decisions table: not `aa-madr`'s template or front matter.
- Architecture is `docs/architecture.md` and `docs/orchestrator.md`, not `aa-arc42`'s file set.
- Open questions are never deleted: they move in `docs/open-questions.md`.
- The *Invariants* below win over any skill.

## Where things are

All for agents, in `.agents/docs/reference/`: [layout](.agents/docs/reference/layout.md) (every folder, the scenario scripts), [skills](.agents/docs/reference/skills.md), [development agents](.agents/docs/reference/development-agents.md), [working rules](.agents/docs/reference/working-rules.md) (commands, code, docs, pull requests, related repositories).

## Invariants

Each one in full, with how to check it: [invariants](.agents/docs/invariants.md).

1. **Protocols only** (ADR 0007): no agent host, gateway or host SDK; an agent is an A2A card URL.
2. **Host conveniences are optional extensions** (ADR 0008): capability-detected, never cached, fail closed.
3. **Stateless processes, one event log** (ADR 0001): only Postgres persists.
4. **Verification over consensus** (ADR 0002); **git is the artifact** (ADR 0003).
5. **The core is pure**: no I/O in `transition`; protocols are closed enums (ADR 0004).
6. **Swappable implementations** (ADR 0009): every boundary is a `ports` trait with a testkit; no runtime plugins.
7. **Naming:** this is the *orchestration layer*; "harness" is the platform's word.
8. **Only `tokio::sync`** (ADR 0115): no `std::sync` lock or channel.

## Commits

Conventional Commits, enforced by `tools/commit-lint.sh`: `<type>[(scope)][!]: <description>`, types `feat fix docs style refactor perf test build ci chore revert`. The PR title is checked too.
