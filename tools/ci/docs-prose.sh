#!/bin/sh
# The two AA-SSDLC guardrails on the docs (ADR 0116), run by the `check` job of docs.yml and by hand:
#   1. the agent guide is within its word budget (aa-context-budget);
#   2. the paragraphs a change touched pass the plain-language check (aa-plain-language), read against the base.
#
#   sh tools/ci/docs-prose.sh [BASE]     # BASE is a commit or a ref; default origin/main
#
# `--diff` reads the base, so the clone needs its history (`fetch-depth: 0`). A page nobody touched is never checked.
set -eu

base="${1:-${BASE:-origin/main}}"
skills=.agents/skills

node "$skills/aa-context-budget/scripts/context-budget.mjs" --strict

# The Markdown pages a change adds, changes or renames. Vendored skills, the agents' adapters and the changelog are not ours.
files=$(git diff --name-only --diff-filter=AMR "$base"...HEAD -- '*.md' \
  ':!.agents/skills' ':!.claude' ':!.goose' ':!.kiro' ':!.opencode' ':!.gemini' ':!CHANGELOG.md' ':!third-party-notices.md')

if [ -z "$files" ]; then
  echo "prose-check: no Markdown page changed against $base"
  exit 0
fi

# shellcheck disable=SC2086 # one path per word: no path of this repository holds a space
node "$skills/aa-plain-language/scripts/prose-check.mjs" --strict --diff "$base" $files
