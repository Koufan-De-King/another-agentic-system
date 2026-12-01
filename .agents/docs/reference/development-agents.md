# Development agents

For agents. The index is [`CLAUDE.md`](../../../CLAUDE.md), which moved its *Agents* section here.
This page is not published: the site builds from `docs/` only.

Development agents live in `.agents/agents/<name>.md`, one file each (ADR 0038); the body is the prompt. The frontmatter uses only
`name` (= the file name), `description`, `mode` (`primary`, `subagent` or `all`), `skills` (preloaded; name the rest in the body's
`## Skills`), and, for a restricted agent, `readonly`, `disallowedTools` and `permission`. Never use `tools`, `model` or `color`:
they break other tools. `node tools/agents/sync.mjs` writes everything below; never edit those by hand.

| Tool | Reads | How |
|---|---|---|
| Claude Code (also Cursor) | `.claude/agents/<name>.md` | symlink; main agent: `claude --agent lead` |
| OpenCode | `.opencode/agents/<name>.md` | symlink; `@reviewer`, Tab for primaries |
| Goose 1.34 or later | `.agents/agents/` itself | nothing to generate; `delegate` |
| Kiro CLI | `.kiro/agents/<name>.json` | generated; `prompt` is `file://` to the canonical file |
| Codex | `.codex/agents/<name>.toml` | generated pointer (not `lead`); the project must be trusted |
| Gemini CLI | `.gemini/agents/<name>.md` | generated pointer (not `lead`); acknowledge once |

Roster: `lead` (primary); `rust-implementer`, `web-implementer`, `stack-implementer`, `adam-integrator` and `docs-writer` (primary or delegated); `reviewer`, `verifier` and `researcher` (subagents).

