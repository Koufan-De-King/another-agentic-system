#!/bin/sh
# The area rules of tools/ci/changes.sh, proved without GitHub (card ANR-1682).
#
# Builds throwaway repositories in a temporary directory and asserts, for each shape of change, which areas come out on:
# a docs-only range runs nothing expensive, a Rust range runs the Rust jobs and only those, a change to the rules (a
# workflow, this directory, a lockfile) turns everything on, and every way the range can be unreadable (an empty or
# all-zero base, a base that is not a commit, an event with no range) fails OPEN with a warning. It also proves the two
# properties of the diff itself: three dots (a branch behind main is judged by what IT changes) and --no-renames (both
# sides of a rename count).
#
#   sh tools/ci/changes-test.sh        (from anywhere; needs sh and git, no network, no Rust, no Node)
#
# Run by docs.yml's `check` job, beside the other repository-tooling checks, so a change to the rules is tested on the
# pull request that makes it.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
script=$here/changes.sh
areas="rust web contract agui deploy keycloak dev compose"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT INT TERM

fail=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }

repo=""
outputs=$work/outputs
out=""
rc=0

repo_new() { # repo_new <name>: an empty repository in $work/<name>, on main, with one root commit
  repo=$work/$1
  mkdir -p "$repo"
  git -C "$repo" init -q -b main
  git -C "$repo" config user.email "ci@example.test"
  git -C "$repo" config user.name "CI"
  git -C "$repo" commit -q --allow-empty -m "the root"
}

commit_file() { # commit_file <path> [<content>]: writes a file, commits it, prints the commit's sha
  mkdir -p "$repo/$(dirname "$1")"
  printf '%s\n' "${2:-$1}" > "$repo/$1"
  git -C "$repo" add -A
  git -C "$repo" commit -q -m "change $1"
  git -C "$repo" rev-parse HEAD
}

run_changes() { # run_changes <event> <base> <head>: runs the script in $repo; sets $rc, $out and $outputs
  : > "$outputs"
  rc=0
  (
    cd "$repo" || exit 1
    EVENT=$1 BASE=$2 HEAD=$3 GITHUB_OUTPUT=$outputs GITHUB_STEP_SUMMARY='' sh "$script"
  ) > "$work/log" 2>&1 || rc=$?
  out=$(cat "$work/log")
}

is() { # is <area> <true|false>: the area's output line
  got=$(sed -n "s/^$1=//p" "$outputs" | tail -n 1)
  if [ "$got" = "$2" ]; then
    ok "$name: $1=$2"
  else
    bad "$name: $1 is '${got:-<no output>}', wanted $2"
  fi
}

exits_clean() {
  if [ "$rc" -eq 0 ]; then ok "$name: exits 0"; else bad "$name: exits $rc"; fi
}

all_on() {
  for a in $areas; do is "$a" true; done
}

all_off() {
  for a in $areas; do is "$a" false; done
}

warns() { # warns: the fail-open warning is in the job's log
  case "$out" in
    *"::warning::every area is on:"*) ok "$name: warns that every area is on" ;;
    *) bad "$name: no ::warning:: in the output" ;;
  esac
}

no_warning() {
  case "$out" in
    *"::warning::"*) bad "$name: warns when the range is readable" ;;
    *) ok "$name: no warning" ;;
  esac
}

echoed() { # echoed <text>: the decision is in the log, not only in the output file
  case "$out" in
    *"$1"*) ok "$name: the log says '$1'" ;;
    *) bad "$name: the log does not say '$1'" ;;
  esac
}

one_per_area() {
  n=$(wc -l < "$outputs" | tr -d ' ')
  if [ "$n" = 8 ]; then ok "$name: 8 output lines"; else bad "$name: $n output lines, wanted 8"; fi
}

# --- one shape of change per repository ------------------------------------------------------------------------------

name="docs-only"
repo_new docs-only
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file docs/vision.md "prose")
run_changes pull_request "$base" "$head"
exits_clean
all_off
one_per_area
no_warning
echoed "rust=false"

name="rust-only"
repo_new rust-only
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file orchestrator/crates/core/src/lib.rs "// a crate")
run_changes pull_request "$base" "$head"
exits_clean
is rust true
for a in web contract agui deploy keycloak dev compose; do is "$a" false; done

name="web-only"
repo_new web-only
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file web/src/app.tsx "// a component")
run_changes pull_request "$base" "$head"
exits_clean
is web true
for a in rust contract agui deploy keycloak dev compose; do is "$a" false; done

# The API contract is never "docs": the orchestrator's contract tests read it, and the web generates its client from it.
name="contract-only"
repo_new contract-only
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file docs/api/chat-api.yaml "openapi: 3.1.0")
run_changes pull_request "$base" "$head"
exits_clean
is contract true
is rust true
is web true
for a in agui deploy keycloak dev compose; do is "$a" false; done

name="goldens-only"
repo_new goldens-only
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file docs/api/examples/agui/run.agui.json '{"events":[]}')
run_changes pull_request "$base" "$head"
exits_clean
is agui true
is rust true
is web true
for a in contract deploy keycloak dev compose; do is "$a" false; done

# The configuration document the orchestrator's own tests read, and the web's build reads too.
name="config-schema-only"
repo_new config-schema-only
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file docs/api/config.schema.json '{"title":"config"}')
run_changes pull_request "$base" "$head"
exits_clean
is rust true
is web true
for a in contract agui deploy keycloak dev compose; do is "$a" false; done

# The AG-UI schema lives under orchestrator/, so it is a Rust change too: the web image copies it, and the orchestrator's
# own tests read it. Both areas, on purpose.
name="agui-schema-only"
repo_new agui-schema-only
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file orchestrator/crates/agui-proto/schema/ag-ui-1.0.schema.json '{"title":"ag-ui"}')
run_changes pull_request "$base" "$head"
exits_clean
is agui true
is rust true
is web true
for a in contract deploy keycloak dev compose; do is "$a" false; done

# The web's UI catalog is compiled into the orchestrator (crates/core/src/prompt/tests.rs include_str!s its catalog.json),
# so a catalog-only change is a Rust change as well as a web one.
name="web-catalog-only"
repo_new web-catalog-only
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file web/src/features/chat/lib/a2ui/catalog/catalog.json '{"version":"1"}')
run_changes pull_request "$base" "$head"
exits_clean
is rust true
is web true
for a in contract agui deploy keycloak dev compose; do is "$a" false; done

name="deploy-only"
repo_new deploy-only
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file deploy/chart/values.yaml "host: example.test")
run_changes pull_request "$base" "$head"
exits_clean
is deploy true
is keycloak false
for a in rust web contract agui dev compose; do is "$a" false; done

# deploy/keycloak/** is inside deploy/**, so both are on: deploy's `scripts` job shellchecks and JSON-checks the exports,
# and `keycloak-import` imports them.
name="keycloak-only"
repo_new keycloak-only
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file deploy/keycloak/realm.json '{"realm":"another-agentic"}')
run_changes pull_request "$base" "$head"
exits_clean
is keycloak true
is deploy true
for a in rust web contract agui dev compose; do is "$a" false; done

name="dev-only"
repo_new dev-only
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file dev/README.md "the stack")
run_changes pull_request "$base" "$head"
exits_clean
is dev true
for a in rust web contract agui deploy keycloak compose; do is "$a" false; done

name="compose-only"
repo_new compose-only
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file compose.yaml "services: {}")
run_changes pull_request "$base" "$head"
exits_clean
is compose true
for a in rust web contract agui deploy keycloak dev; do is "$a" false; done

# A path orchestrator.yml triggers on (its `check` job runs the script) that is under no area: only `check` runs, which is
# the whole saving of that workflow — store-floor (8), embed (2), pooler (25) and image (9) runner-minutes.
name="tools-script-only"
repo_new tools-script-only
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file tools/sqlx-out-check.sh "#!/bin/sh")
run_changes pull_request "$base" "$head"
exits_clean
all_off
no_warning

# The same shape: a dev file orchestrator.yml reads in `check` (`--check` on dev/orchestrator.yaml). It is a `dev` change,
# so compose.yml's scripts run, and it is not a Rust change, so the orchestrator's heavy jobs do not.
name="dev-config-only"
repo_new dev-config-only
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file dev/orchestrator.yaml "server: {}")
run_changes pull_request "$base" "$head"
exits_clean
is dev true
for a in rust web contract agui deploy keycloak compose; do is "$a" false; done

# --- the rules themselves: everything on -----------------------------------------------------------------------------

name="workflow-change"
repo_new workflow-change
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file .github/workflows/orchestrator.yml "name: Orchestrator")
run_changes pull_request "$base" "$head"
exits_clean
all_on
warns

name="rules-change"
repo_new rules-change
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file tools/ci/changes.sh "#!/bin/sh")
run_changes pull_request "$base" "$head"
exits_clean
all_on
warns

name="rust-lockfile"
repo_new rust-lockfile
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file orchestrator/Cargo.lock "# a lockfile")
run_changes pull_request "$base" "$head"
exits_clean
all_on
warns

name="web-lockfile"
repo_new web-lockfile
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file web/pnpm-lock.yaml "lockfileVersion: 9")
run_changes pull_request "$base" "$head"
exits_clean
all_on
warns

# --- a range the script cannot read: everything on, with a warning ---------------------------------------------------

name="unresolvable-base"
repo_new unresolvable-base
head=$(commit_file docs/vision.md "prose")
run_changes pull_request "0123456789abcdef0123456789abcdef01234567" "$head"
exits_clean
all_on
warns

name="all-zero-base"
repo_new all-zero-base
head=$(commit_file docs/vision.md "prose")
run_changes push "0000000000000000000000000000000000000000" "$head"
exits_clean
all_on
warns

name="empty-base"
repo_new empty-base
head=$(commit_file docs/vision.md "prose")
run_changes pull_request "" "$head"
exits_clean
all_on
warns

name="no-range-event"
repo_new no-range-event
base=$(git -C "$repo" rev-parse HEAD)
head=$(commit_file docs/vision.md "prose")
run_changes workflow_dispatch "$base" "$head"
exits_clean
all_on
warns

# --- the diff's own two properties ------------------------------------------------------------------------------------

# Three dots: the comparison starts at the merge base, so a branch that forked before main's contract change is judged by
# what it changes, not by what main gained since.
name="behind-main"
repo_new behind-main
root=$(git -C "$repo" rev-parse HEAD)
base=$(commit_file docs/api/chat-api.yaml "openapi: 3.1.0")
git -C "$repo" checkout -q -b topic "$root"
head=$(commit_file web/src/app.tsx "// a component")
run_changes pull_request "$base" "$head"
exits_clean
is web true
is contract false
for a in rust agui deploy keycloak dev compose; do is "$a" false; done

# --no-renames: a file that leaves an area and enters another sets both, because the old side matters as much as the new.
name="rename-across-areas"
repo_new rename-across-areas
base=$(commit_file orchestrator/notes.md "a note")
mkdir -p "$repo/web"
git -C "$repo" mv orchestrator/notes.md web/notes.md
git -C "$repo" commit -q -m "move the note"
head=$(git -C "$repo" rev-parse HEAD)
run_changes pull_request "$base" "$head"
exits_clean
is rust true
is web true
for a in contract agui deploy keycloak dev compose; do is "$a" false; done

# --- the verdict -----------------------------------------------------------------------------------------------------

if [ "$fail" -ne 0 ]; then
  echo
  echo "FAIL: the area rules of tools/ci/changes.sh are not the ones asserted here"
  exit 1
fi
echo
echo "every case passed"
