# Skills

For agents. The index is [`CLAUDE.md`](../../../CLAUDE.md), which moved its *Skills* section here.
This page is not published: the site builds from `docs/` only.

Skills live in `.agents/skills/` (symlinked into `.claude/skills/`, `.goose/skills/` and `.kiro/skills/`). Most are vendored from
`addyosmani/agent-skills`, `actionbook/rust-skills`, `leonardomso/rust-skills`, `docker/skills` and `vymalo/another-adam-rs` (the
skills its maintainers wrote for consumers: `adam-*`) and pinned in `skills-lock.json` — update them with the skills CLI, never by
hand-editing their files. Install with `-a claude-code -a goose -a kiro-cli` (a bare `-a claude-code` copies the files into
`.claude/skills/` instead of symlinking `.agents/skills/`); `skills update -p -y` may report success and change nothing, then diff
against a fresh clone and re-`add` the skills that differ.

**Precedence when they disagree:** this file's *Invariants* → the repo's own skills (`write-adr`, `bump-adam`) → `aa-*` → vendored
skills, adam-rs's `adam-*` first for anything about adam (e.g. `documentation-and-adrs` carries its own ADR template; ADRs
here use `write-adr`'s format and numbering). Start with `using-agent-skills` if unsure which applies.

| When you are… | Use |
|---|---|
| Starting any change; the gates, risk tiers and change records | **`aa-ssdlc`** (it routes to the other `aa-*` skills) |
| Recording, amending or superseding a decision | **`write-adr`** (repo skill); `documentation-and-adrs` only for the reasoning style |
| Bumping adam-rs / the coder pin | **`bump-adam`** (repo skill), starting from `adam-upgrade` |
| A folder agent; what an adam agent supports; hosting adam in-process; the coder image; an adam `Store` or `Notifier` | `dev/README.md` "Add a fourth agent by writing a folder", `adam-agent-folder`, `adam-a2a-extensions`, `adam-embed`, `adam-coder-deploy`, `adam-store-adapter` |
| A vague request; a spec; a decision hard to reverse; a claim about a library or product | `idea-refine`, `interview-me` (one question at a time), `spec-driven-development`, `planning-and-task-breakdown`, `doubt-driven-development`, `source-driven-development` (mark it *verified* with date + source) |
| A port, trait, protocol adapter or public API | `api-and-interface-design`; Rust side: `m04-zero-cost`, `m05-type-driven` |
| Implementing anything | `incremental-implementation` + `test-driven-development` |
| Rust: first stop for any question | `rust-router`, which dispatches to the `m01`…`m15` skills |
| Rust: borrow-checker, ownership, smart pointers, mutability, errors | `m01-ownership`, `m02-resource`, `m03-mutability`, `m06-error-handling`, `m13-domain-error` (house rule: `thiserror` in libraries, `anyhow` in binaries) |
| Rust: async, Postgres claims, dispatcher loops, the event model, crates and features | `m07-concurrency`, `m12-lifecycle`, `m09-domain`, `m11-ecosystem`, `rust-learner` (versions), `rust-deps-visualizer` |
| Rust: navigating or refactoring code; rules and anti-patterns; `unsafe` | `rust-code-navigator`, `rust-symbol-analyzer`, `rust-trait-explorer`, `rust-call-graph`, `rust-refactor-helper`, `rust-skills`, `coding-guidelines`, `m15-anti-pattern`, `unsafe-checker` |
| HTTP/SSE/A2A/MCP adapters (axum, reqwest) | `domain-web`, `security-and-hardening` (inbound auth is fail-closed) |
| Deploying; the chat surface; logs, metrics and throughput | `domain-cloud-native`, `shipping-and-launch`, `frontend-ui-engineering`, `browser-testing-with-devtools`, `observability-and-instrumentation`, `performance-optimization`, `m10-performance` |
| Something broke; the quality bar; CI; retiring an API | `debugging-and-error-recovery`, `constraint-driven-development`, `ci-cd-and-automation`, `deprecation-and-migration` |
| Before opening or merging a PR | `code-review-and-quality`, `code-simplification`, `git-workflow-and-versioning` |
| Editing this file or other agent context | `context-engineering` |

Not for direct use: `core-actionbook`, `core-agent-browser`, `core-dynamic-skills`, `core-fix-skill-docs` (internal helpers invoked
by other rust-skills workflows), `meta-cognition-parallel` (experimental), `rust-skill-creator`, `rust-daily`, `m14-mental-model`
(learning aids). Off-domain here: `domain-cli`, `domain-embedded`, `domain-fintech`, `domain-iot`, `domain-ml`.

