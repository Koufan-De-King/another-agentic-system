#!/bin/sh
# Which areas of this repository a commit range changes (card ANR-1682).
#
# Every workflow that does heavy work starts with one cheap job, `changes`, that runs this script once. Every expensive
# job after it is gated on the area it reads (`if: needs.changes.outputs.<area> == 'true'`), and a final `gate` job makes
# the result safe to require. The rules live here, in one place, because a rule that is wrong is the only real risk of
# this design: a job that should have run and did not is a green that means nothing. So this script fails OPEN — an
# event with no commit range, an empty or all-zero base, a base that is not a commit in this clone, a failing `git diff`,
# or a change to the rules themselves (a workflow, an action, this directory, a lockfile, a toolchain pin) turns EVERY
# area on, with a `::warning::` naming why. The default is "run it".
#
#   sh tools/ci/changes.sh                        # EVENT, BASE and HEAD from the environment
#   EVENT=pull_request BASE=<sha> HEAD=<sha> sh tools/ci/changes.sh
#   sh tools/ci/changes-test.sh                   # the rules proved against throwaway repositories, no GitHub needed
#
# Inputs (environment):
#   EVENT  github.event_name. Only `pull_request` and `push` carry a range; anything else (workflow_dispatch, schedule)
#          turns every area on, because there is nothing to compare.
#   BASE   the range's left side: `github.event.pull_request.base.sha`, or `github.event.before` on a push (all zeros on
#          a new branch or a force push, which fails open).
#   HEAD   the range's right side: `github.event.pull_request.head.sha`, or `github.sha` on a push.
#
# Outputs: one `<area>=true|false` line per area, appended to $GITHUB_OUTPUT when it is set (GitHub's step output file)
# and printed either way, so the decision is in the job's log; the same table goes to $GITHUB_STEP_SUMMARY.
#
# The diff is `git diff --name-only --no-renames "$BASE...$HEAD"`: three dots, so the comparison starts at the MERGE BASE
# and a branch that is behind main is judged by what it changes, not by what main gained since it forked; --no-renames
# so that a rename shows both of its paths (the old one leaving an area matters as much as the new one entering it).
#
# The areas. A job is gated on the area that covers EVERY input its own `run:` commands read — not on the workflow's
# `on.<event>.paths`, which are a superset (a docs change and a Rust change can both start the same workflow). When an
# input cannot be bounded, the job is left ungated and the workflow says so.
#
#   area      true for these paths                                                     gates
#   ----      ----------------------------------------------------------------------   ------------------------------------------
#   rust      orchestrator/** (the workspace, its lockfile, its toolchain file,          orchestrator.yml: store-floor, embed,
#             deny.toml, the Dockerfile and the whole build context), the API           pooler, image (pull requests)
#             contract and the documents it is tested against (docs/api/chat-api.yaml,
#             docs/api/config.md, docs/api/config.schema.json, docs/api/examples/**),
#             the AG-UI schema, and web/src/features/chat/lib/a2ui/catalog/**
#   web       web/** (the chat surface, its lockfile, its Dockerfile and its build      nothing today: every path web.yml
#             context), the API contract and the documents the web is generated or     triggers on is an input of every one
#             tested from (docs/api/chat-api.yaml, docs/api/examples/**,               of its jobs, so a gate there would
#             docs/api/config.md, docs/api/config.schema.json), the AG-UI schema        always be true
#   contract  docs/api/chat-api.yaml, tools/api-breaking-check/**                      docs.yml: api-breaking
#   agui      docs/api/examples/**, tools/agui-conformance/**,                          docs.yml: agui-goldens
#             orchestrator/crates/agui-proto/schema/**
#   deploy    deploy/**                                                                deploy.yml: scripts, files-host
#   keycloak  deploy/keycloak/**                                                       deploy.yml: keycloak-import
#   dev       dev/**                                                                   compose.yml: scripts
#   compose   compose.yaml, compose.live.yaml, .env.example                            nothing today: named so the log says
#                                                                                      what changed
#
# There is no `docs` area, and that is deliberate: a change to docs prose (docs/** outside docs/api/**) turns nothing on.
# The API documents under docs/api/ are not docs in this sense — the orchestrator's contract and configuration tests read
# them and the web generates its client from them — so they are `rust` and `web` as listed above. docs.yml's `check` job
# (27 s: every link, every diagram, every crate README, the screen stills) is ungated and runs on every pull request
# whatever this script says.
#
# The Rust jobs are gated on `rust` — ANY path under orchestrator/, plus the documents above — and not on the crates each
# one names. `pooler`, for instance, runs orch-store-postgres, orch-secrets-pg, orch-secrets-openbao, orch-agent-adam,
# orch-e2e and the binary, but those compile orch-core, orch-ports, orch-config and more, so a crate-list rule would skip
# the job on a change to a crate it depends on. A dependency closure is not a path prefix. The coarse rule costs a run
# when the range touches the Rust side anyway, and skips these jobs only when nothing they compile can have moved.
set -eu

event=${EVENT:-}
base=${BASE:-}
head=${HEAD:-}

all=0
reason=""

rust=0
web=0
contract=0
agui=0
deploy=0
keycloak=0
dev=0
compose=0

all_on() { # all_on <why>: every area is on, and the first reason is the one reported
  all=1
  [ -n "$reason" ] || reason=$1
}

case "$event" in
  pull_request | push) ;;
  *) all_on "the event '$event' carries no commit range (only pull_request and push do)" ;;
esac

if [ "$all" -eq 0 ] && { [ -z "$base" ] || [ -z "$head" ]; }; then
  all_on "the range is empty (base='$base', head='$head')"
fi

if [ "$all" -eq 0 ]; then
  case "$base" in
    *[!0]*) ;;
    *) all_on "the base '$base' is all zeros (a new branch, or a force push)" ;;
  esac
fi

if [ "$all" -eq 0 ] && ! git cat-file -e "${base}^{commit}" 2> /dev/null; then
  all_on "the base '$base' is not a commit in this clone (a shallow fetch, or a range that starts elsewhere)"
fi

if [ "$all" -eq 0 ] && ! git cat-file -e "${head}^{commit}" 2> /dev/null; then
  all_on "the head '$head' is not a commit in this clone"
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT INT TERM
list=$work/changed
count=0

if [ "$all" -eq 0 ]; then
  if git diff --name-only --no-renames "$base...$head" > "$list" 2> "$work/err"; then
    count=$(wc -l < "$list" | tr -d ' ')
    while IFS= read -r path; do
      [ -n "$path" ] || continue
      case "$path" in
        # The rules themselves, and the shared configuration of a build: the table above may be stale, and the lockfile or
        # the toolchain a job installs is what every area is compiled with. Everything on.
        .github/workflows/* | .github/actions/* | tools/ci/*)
          all_on "a change to the rules themselves ($path)" ;;
        orchestrator/Cargo.lock | orchestrator/Cargo.toml | orchestrator/rust-toolchain.toml)
          all_on "a change to the workspace's shared configuration ($path)" ;;
        web/package.json | web/pnpm-lock.yaml | web/pnpm-workspace.yaml)
          all_on "a change to the web's shared configuration ($path)" ;;
        # The API contract and the documents both sides are generated, compiled or tested from. Never "docs": the
        # orchestrator's contract and configuration tests read them, and the web's client is generated from the contract.
        docs/api/chat-api.yaml)
          contract=1; rust=1; web=1 ;;
        docs/api/examples/*)
          agui=1; rust=1; web=1 ;;
        docs/api/config.md | docs/api/config.schema.json)
          rust=1; web=1 ;;
        orchestrator/crates/agui-proto/schema/*)
          agui=1; rust=1; web=1 ;;
        # The web's UI catalog is compiled into the orchestrator: crates/core/src/prompt/tests.rs include_str!s its
        # catalog.json, and crates/app/tests/forms_catalog.rs and crates/e2e/tests/ui_catalog.rs read it. Both areas.
        web/src/features/chat/lib/a2ui/catalog/*)
          rust=1; web=1 ;;
        # Areas by prefix, after the paths above that are narrower than the prefix they sit under.
        orchestrator/*)
          rust=1 ;;
        web/*)
          web=1 ;;
        tools/api-breaking-check/*)
          contract=1 ;;
        tools/agui-conformance/*)
          agui=1 ;;
        deploy/keycloak/*)
          deploy=1; keycloak=1 ;;
        deploy/*)
          deploy=1 ;;
        dev/*)
          dev=1 ;;
        compose.yaml | compose.live.yaml | .env.example)
          compose=1 ;;
      esac
    done < "$list"
  else
    all_on "git diff $base...$head failed: $(tr '\n' ' ' < "$work/err")"
  fi
fi

if [ "$all" -eq 1 ]; then
  rust=1 web=1 contract=1 agui=1 deploy=1 keycloak=1 dev=1 compose=1
  # A warning, not a failure: a range this script cannot read is not the pull request's fault, and refusing to run the
  # jobs it could not judge is the safe side of the trade.
  echo "::warning::every area is on: $reason"
fi

echo "changes: $count file(s) in ${base:-<none>}...${head:-<none>} (from the merge base)"

summary='| area | on |
| --- | --- |'

emit() { # emit <area> <0|1>
  if [ "$2" = 1 ]; then value=true; else value=false; fi
  printf '%s=%s\n' "$1" "$value"
  if [ -n "${GITHUB_OUTPUT:-}" ]; then
    printf '%s=%s\n' "$1" "$value" >> "$GITHUB_OUTPUT"
  fi
  summary="$summary
| \`$1\` | $value |"
}

emit rust "$rust"
emit web "$web"
emit contract "$contract"
emit agui "$agui"
emit deploy "$deploy"
emit keycloak "$keycloak"
emit dev "$dev"
emit compose "$compose"

if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  {
    echo "### Which areas changed"
    echo
    echo "$summary"
    echo
    if [ "$all" -eq 1 ]; then
      echo "Every area is on: $reason."
    else
      echo "$count file(s) in \`${base:-<none>}\`...\`${head:-<none>}\`, from the merge base."
    fi
  } >> "$GITHUB_STEP_SUMMARY"
fi
