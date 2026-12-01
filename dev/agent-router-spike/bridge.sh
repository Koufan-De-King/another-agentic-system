#!/usr/bin/env sh
# The bridge's proof (ADR 0101, amended 2026-11-30): the chart's own injector objects in the bridge mode, on the
# controllers the cluster runs (UPSTREAM.cluster: Envoy Gateway v1.8.2, Authorino operator 0.24.0), with an adam-shaped
# call: `X-Run-Id` and NO `Authorization` (`MODEL_AUTH=injector`, adam-rs crates/adam-model/src/credentials.rs).
#
#   UPSTREAM_FILE=dev/agent-router-spike/UPSTREAM.cluster BRIDGE=1 sh dev/agent-router-spike/up.sh
#   sh dev/agent-router-spike/bridge.sh
#   sh dev/agent-router-spike/down.sh
#
# What it asserts, with the model gateway's request journal (WireMock) as the witness:
#   1. a pod of the agents' namespace and labels, with no bearer, reaches the gateway; the gateway sees exactly one
#      `Authorization`, the lease's, and the configured account header, the lease's; no `x-account-id`, no balance header;
#   2. a client's own `Authorization` and account header are replaced, never merged;
#   3. no run id, and a lease the broker refuses (410, 404), reach no gateway;
#   4. the NetworkPolicy is the identity: a pod of the right labels in another namespace, and a pod of the right namespace
#      with other labels, reach nothing (their calls fail) and the journal does not move;
#   5. the broker was asked with the injector's own token.
set -eu

dir=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$dir/../.." && pwd)
ctx=kind-agent-router-spike
kc() { kubectl --context "$ctx" "$@"; }
for tool in kubectl helm jq curl; do
  command -v "$tool" >/dev/null 2>&1 || { echo "bridge.sh: $tool is required and was not found on the PATH" >&2; exit 2; }
done
# shellcheck source=UPSTREAM.cluster
# shellcheck disable=SC1091
. "$dir/UPSTREAM.cluster"
chart="$repo/deploy/chart"
fail() { echo "FAIL: $1" >&2; exit 1; }

echo "--- the chart's injector objects, rendered in the bridge mode"
kc apply -f - <<'YAML'
apiVersion: gateway.networking.k8s.io/v1
kind: GatewayClass
metadata:
  name: eg
spec:
  controllerName: gateway.envoyproxy.io/gatewayclass-controller
YAML
kc create namespace agents --dry-run=client -o yaml | kc apply -f -
# The injector's token at the mock broker: a throwaway fixture (see manifests/15-broker.yaml).
kc -n default create secret generic bridge-injector-broker \
  --from-literal=token=spike-injector-token-NOT-A-DEPLOYMENT --dry-run=client -o yaml | kc apply -f -

objects=$(mktemp)
pf2=""
trap '[ -z "$pf2" ] || kill "$pf2" 2>/dev/null || true; rm -f "$objects"' EXIT
helm template bridge "$chart" --namespace default \
  -f "$chart/examples/netcup.values.yaml" -f "$chart/tests/injector-bridge.values.yaml" \
  --set fullnameOverride=bridge --set externalSecrets.enabled=false \
  --set injector.upstream.url=http://spike-gateway.default.svc.cluster.local:80/v1 \
  --set injector.broker.url=http://spike-broker.default.svc.cluster.local:80 \
  | sh "$chart/tests/golden/injector-objects.sh" > "$objects"
grep -q '^kind: NetworkPolicy$' "$objects" || fail "the render has no NetworkPolicy: the bridge mode did not render"
grep -q '^kind: AuthConfig$' "$objects" || fail "the render has no AuthConfig"
kc apply -f "$objects"

# The operator makes the Deployment a moment after the Authorino object lands: wait for it to exist, then to be available.
for _ in $(seq 1 60); do
  kc -n default get deployment/bridge-authorino >/dev/null 2>&1 && break
  sleep 2
done
kc wait -n default deployment/bridge-authorino --for=condition=Available --timeout=5m
for _ in $(seq 1 60); do
  [ -n "$(kc -n envoy-gateway-system get deploy -l gateway.envoyproxy.io/owning-gateway-name=bridge-injector -o name)" ] && break
  sleep 2
done
kc wait -n envoy-gateway-system deployment -l gateway.envoyproxy.io/owning-gateway-name=bridge-injector \
  --for=condition=Available --timeout=10m
echo "bridge.sh: the injector is up; the policy:"
kc -n envoy-gateway-system get networkpolicy bridge-injector-agents -o yaml | sed -n '/^spec:/,$p'

kc -n default port-forward svc/spike-gateway 18081:80 >/dev/null 2>&1 &
pf2=$!
admin() { curl -sS http://127.0.0.1:18081/__admin/requests; }
for _ in $(seq 1 30); do curl -fsS http://127.0.0.1:18081/__admin/health >/dev/null 2>&1 && break; sleep 1; done

entry() { # entry RUN: the newest journal entry for the run ({} if none)
  admin | jq -c --arg r "$1" '
    [ .requests[] | select((.request.headers | to_entries
        | map(select(.key | ascii_downcase == "x-run-id")) | (.[0].value // "")) == $r) ][0].request // {}'
}
count_for() {
  admin | jq -r --arg r "$1" '
    [ .requests[] | select((.request.headers | to_entries
        | map(select(.key | ascii_downcase == "x-run-id")) | (.[0].value // "")) == $r) ] | length'
}
hval() { entry "$1" | jq -r --arg k "$2" \
  '(.headers // {}) | to_entries | map(select(.key | ascii_downcase == ($k | ascii_downcase))) | (.[0].value // "")'; }
hcount() { entry "$1" | jq -r --arg k "$2" \
  '(.headers // {}) | to_entries | map(select(.key | ascii_downcase == ($k | ascii_downcase))) | length'; }

url=http://bridge-injector-envoy.envoy-gateway-system.svc/v1/chat/completions
# call NAMESPACE LABELS RUN [HEADER=VALUE...]: one POST from a throwaway pod, printing the status or ERR. adam's call:
# the run id and the model header, and no Authorization unless a HEADER=VALUE says so.
n=0
call() {
  ns=$1; labels=$2; run=$3; shift 3
  n=$((n + 1))
  extra=""
  for h in "$@"; do extra="$extra,$h"; done
  kc -n "$ns" run "caller-$n" -q --rm -i --restart=Never --labels="$labels" --image="$PYTHON_IMAGE" \
    --command -- python -c "
import sys, urllib.request, urllib.error
h = {'content-type': 'application/json', 'x-ai-eg-model': 'injector-model', 'X-Run-Id': '$run'}
for kv in '${extra#,}'.split(','):
    if '=' in kv:
        k, v = kv.split('=', 1); h[k] = v
r = urllib.request.Request('$url', data=b'{\"model\":\"injector-model\",\"messages\":[]}', headers=h, method='POST')
try:
    print('CODE=%d' % urllib.request.urlopen(r, timeout=10).status)
except urllib.error.HTTPError as e:
    print('CODE=%d' % e.code)
except Exception:
    print('CODE=ERR')
" 2>/dev/null | sed -n 's/^CODE=//p' | tail -1
}
admitted=app.kubernetes.io/part-of=adam

echo "--- adam's call: the run id and no Authorization, from the agents' namespace"
code=""
for _ in $(seq 1 30); do
  code=$(call agents "$admitted" run-1 || true)
  case "$code" in 200) break ;; esac
  sleep 4
done
echo "run-1: HTTP $code"
[ "$code" = 200 ] || fail "adam's call (X-Run-Id, no bearer) did not reach the model: $code"
auth=$(hval run-1 authorization)
acct=$(hval run-1 x-injected-account)
echo "gateway saw: Authorization=[$auth] x-injected-account=[$acct]"
[ "$auth" = "Bearer anr250-lease-marker-7f3c-run-1" ] || fail "the gateway did not receive the lease's key"
[ "$acct" = "acct-run-1" ] || fail "the gateway did not receive the lease's account in the configured header"
[ "$(hcount run-1 authorization)" -eq 1 ] || fail "the gateway received more than one Authorization"
[ "$(hcount run-1 x-account-id)" -eq 0 ] || fail "x-account-id is stamped though the header is configured"
[ "$(hcount run-1 x-budget-remaining)" -eq 0 ] || fail "a balance header reached the gateway though no budget is read"
echo "PASS: the lease's key and account arrive upstream, once, in the configured header"

echo "--- the broker was asked with the injector's own token"
last=$(kc exec -n default deploy/spike-broker -- python -c \
  'import urllib.request;print(urllib.request.urlopen("http://127.0.0.1:8080/__last").read().decode())')
echo "broker: $last"
printf '%s' "$last" | jq -e '.injectorToken == true' >/dev/null || fail "the broker was not asked with the injector's token"
echo "PASS: the lookup carried the injector's token"

echo "--- a client's own Authorization and account header are replaced, never merged"
code=$(call agents "$admitted" run-2 "Authorization=Bearer client-sent-DO-NOT-PASS" "x-injected-account=acct-client-DO-NOT-PASS")
echo "run-2: HTTP $code"
[ "$code" = 200 ] || fail "run-2 did not reach the model: $code"
[ "$(hval run-2 authorization)" = "Bearer anr250-lease-marker-7f3c-run-2" ] || fail "the client's Authorization survived"
[ "$(hval run-2 x-injected-account)" = "acct-run-2" ] || fail "the client's account header survived"
[ "$(hcount run-2 authorization)" -eq 1 ] || fail "two Authorization headers at the gateway"
echo "PASS: the client cannot choose its key or its account"

echo "--- a run the broker refuses reaches no gateway"
for run in expired-run absent-run; do
  before=$(count_for "$run")
  code=$(call agents "$admitted" "$run")
  after=$(count_for "$run")
  echo "$run: HTTP $code, gateway requests $before -> $after"
  case "$code" in 401|403) ;; *) fail "$run was not refused (got $code)" ;; esac
  [ "$before" -eq "$after" ] || fail "$run reached the gateway"
done
echo "PASS: a refused lease is refused at the injector"

echo "--- no run id reaches no gateway"
before=$(admin | jq '.requests | length')
code=$(call agents "$admitted" "")
after=$(admin | jq '.requests | length')
echo "no run id: HTTP $code, gateway requests $before -> $after"
case "$code" in 401|403) ;; *) fail "a call with no run id was not refused (got $code)" ;; esac
[ "$before" -eq "$after" ] || fail "a call with no run id reached the gateway"
echo "PASS: no run id, no call"

echo "--- the NetworkPolicy is the identity (negative controls: the check can fail)"
before=$(admin | jq '.requests | length')
code=$(call default "$admitted" run-other-ns)
echo "right labels, another namespace: $code"
[ "$code" = ERR ] || fail "a pod outside the agents' namespace reached the injector (got $code); does the CNI enforce NetworkPolicy?"
code=$(call agents app=stranger run-other-pod)
echo "right namespace, other labels: $code"
[ "$code" = ERR ] || fail "a pod of the agents' namespace with other labels reached the injector (got $code)"
after=$(admin | jq '.requests | length')
[ "$before" -eq "$after" ] || fail "a refused pod's call reached the gateway"
echo "PASS: only the agents' pods reach the injector"

echo "bridge.sh: all checks passed (Envoy Gateway $ENVOY_GATEWAY_VERSION, Authorino operator $AUTHORINO_OPERATOR_VERSION)"
