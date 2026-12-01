#!/usr/bin/env sh
# The S9 spike's cluster (sys#334 S9): Envoy Gateway v1.10.0 with Agent Router's values, Agent
# Router v1.3.0, WireMock as the model gateway, a mock of the broker's run-lease route, and the
# real Authorino over gRPC. Safe to run again: every step is an upgrade or an apply.
#
#   sh dev/agent-router-spike/up.sh     # about 5 minutes the first time (the images are ~1.5 GB)
#   sh dev/agent-router-spike/spike.sh  # the proof
#   sh dev/agent-router-spike/down.sh   # deletes the cluster
#
# Every chart is pulled by version and its digest compared with UPSTREAM first; a different digest
# stops the script. The images are pinned by digest in UPSTREAM and the manifests.
set -eu

dir=$(cd "$(dirname "$0")" && pwd)
# UPSTREAM_FILE names another pin file (UPSTREAM.cluster: the versions the cluster runs). BRIDGE=1 builds only what
# bridge.sh needs: the controllers at those pins, the mock model gateway and the mock broker. The chart's own injector
# objects come from bridge.sh, and the spike's own Gateway, Authorino and AuthConfig are left out so that they cannot
# answer the chart's.
# shellcheck source=dev/agent-router-spike/UPSTREAM
# shellcheck source=UPSTREAM
# shellcheck disable=SC1091
. "${UPSTREAM_FILE:-$dir/UPSTREAM}"
bridge="${BRIDGE:-}"
cluster=agent-router-spike
ctx=kind-$cluster

for tool in docker kind kubectl helm curl jq; do
  command -v "$tool" >/dev/null 2>&1 || { echo "up.sh: $tool is required and was not found on the PATH" >&2; exit 2; }
done

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

pull() { # pull CHART VERSION EXPECTED_DIGEST
  out=$(helm pull "$1" --version "$2" -d "$tmp" 2>&1)
  if ! printf '%s\n' "$out" | grep -q "Digest: $3"; then
    echo "up.sh: $1@$2 does not have digest $3:" >&2
    printf '%s\n' "$out" >&2
    exit 1
  fi
}

pull "$ENVOY_GATEWAY_CHART" "$ENVOY_GATEWAY_VERSION" "$ENVOY_GATEWAY_DIGEST"
pull "$AI_GATEWAY_CRDS_CHART" "$AI_GATEWAY_VERSION" "$AI_GATEWAY_CRDS_DIGEST"
pull "$AI_GATEWAY_CHART" "$AI_GATEWAY_VERSION" "$AI_GATEWAY_DIGEST"

if ! kind get clusters 2>/dev/null | grep -qx "$cluster"; then
  kind create cluster --name "$cluster" --config "$dir/kind-config.yaml"
fi
kc() { kubectl --context "$ctx" "$@"; }
hc() { helm --kube-context "$ctx" "$@"; }

if [ -n "$bridge" ]; then
  hc upgrade -i eg "$ENVOY_GATEWAY_CHART" --version "$ENVOY_GATEWAY_VERSION" \
    --namespace envoy-gateway-system --create-namespace \
    -f "$dir/envoy-gateway-values.yaml"
else
  hc upgrade -i eg "$ENVOY_GATEWAY_CHART" --version "$ENVOY_GATEWAY_VERSION" \
    --namespace envoy-gateway-system --create-namespace \
    -f "$dir/envoy-gateway-values.yaml" -f "$dir/envoy-gateway-lua.yaml"
fi
kc wait -n envoy-gateway-system deployment/envoy-gateway --for=condition=Available --timeout=5m

hc upgrade -i aieg-crd "$AI_GATEWAY_CRDS_CHART" --version "$AI_GATEWAY_VERSION" \
  --namespace envoy-ai-gateway-system --create-namespace
hc upgrade -i aieg "$AI_GATEWAY_CHART" --version "$AI_GATEWAY_VERSION" \
  --namespace envoy-ai-gateway-system
kc wait -n envoy-ai-gateway-system deployment/ai-gateway-controller --for=condition=Available --timeout=5m

# The real external authorizer: the Authorino operator (its CRDs and the operator), pinned by the tarball's SHA-256.
# Its chart's RELATED_IMAGE_AUTHORINO is Authorino v0.26.4, the version this spike verified.
curl -fsSL -o "$tmp/authorino-operator.tgz" "$AUTHORINO_OPERATOR_URL"
printf '%s  %s\n' "$AUTHORINO_OPERATOR_SHA256" "$tmp/authorino-operator.tgz" | sha256sum -c -
hc upgrade -i authorino-operator "$tmp/authorino-operator.tgz" \
  --namespace authorino-operator --create-namespace
kc wait -n authorino-operator deployment/authorino-operator --for=condition=Available --timeout=5m

if [ -n "$bridge" ]; then
  kc apply -f "$dir/manifests/10-gateway.yaml" -f "$dir/manifests/15-broker.yaml"
  kc wait -n default pods -l app=spike-gateway --for=condition=Ready --timeout=3m
  kc wait -n default pods -l app=spike-broker --for=condition=Ready --timeout=3m
  echo "up.sh: ready for bridge.sh (the controllers at $ENVOY_GATEWAY_VERSION and Authorino operator $AUTHORINO_OPERATOR_VERSION)"
  exit 0
fi
kc apply -f "$dir/manifests/"
kc wait -n default pods -l app=spike-gateway --for=condition=Ready --timeout=3m
kc wait -n default pods -l app=spike-broker --for=condition=Ready --timeout=3m
kc wait -n default pods -l app=spike-ledger --for=condition=Ready --timeout=3m
kc wait -n default deployment/authorino --for=condition=Available --timeout=5m
# The Gateway's Deployment, not its pods: a rolling update leaves the old pod Terminating for a while, and waiting on
# pods with this label times out on it (the spike hit exactly that on 2026-11-24).
for _ in $(seq 1 60); do
  [ -n "$(kc -n envoy-gateway-system get deploy -l gateway.envoyproxy.io/owning-gateway-name=spike -o name)" ] && break
  sleep 2
done
kc wait -n envoy-gateway-system deployment -l gateway.envoyproxy.io/owning-gateway-name=spike \
  --for=condition=Available --timeout=10m

# What the controller made of the AIGatewayRoute: the spike's finding starts here.
echo "up.sh: HTTPRoutes in the cluster:"
kc get httproute -A || true
echo "up.sh: ready. Next: sh dev/agent-router-spike/spike.sh"
