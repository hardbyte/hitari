#!/usr/bin/env bash
# Breaks one part at a time while traces and logs flow, and counts what arrives. It needs the
# kind cluster and the images of tests/cluster.sh, and stops the cluster's API server and
# DNS for a while. ENGINE is Small or Arrow.
#
# TAG, CHART and ALLOY choose an earlier build to compare with. REPORT=1 only shows what
# was lost, instead of failing.
set -uo pipefail
cd "$(dirname "$0")/.."

ENGINE=${ENGINE:-Small} TAG=${TAG:-test} CHART=${CHART:-chart} ALLOY=${ALLOY:-config/alloy.alloy}
node=$(kubectl config current-context) && node=${node#kind-}-control-plane
docker inspect "$node" >/dev/null || exit 1
run=chaos-$RANDOM
out=$(mktemp -d)

k() { kubectl -n "$run-$name" "$@"; }
say() { printf '%-22s %s\n' "$name" "$*"; }
bad() {
    say "FAILED: $*"
    touch "$out/failed"
}
# eventually <seconds> <expected pattern> <command...>
eventually() {
    local seconds=$1 pattern=$2 got='' end
    shift 2
    end=$((SECONDS + seconds))
    while [ $SECONDS -lt $end ]; do
        got=$("$@" 2>/dev/null) || true
        # shellcheck disable=SC2053
        [[ $got == $pattern ]] && return
        sleep 0.5
    done
    bad "$* gave '$got', not $pattern"
}
engine() { k get pods -l app.kubernetes.io/name=hitari-engine -o name | sed -n "${1}p"; }
# signal <signal> <pod>
signal() {
    # A forced deletion would still let the engine finish.
    local container
    container=$(k get "$2" -o jsonpath='{.status.containerStatuses[0].containerID}')
    docker exec "$node" sh -c "kill -$1 \$(crictl inspect -o go-template \
        --template '{{.info.pid}}' ${container#containerd://})"
}
# setup <traces per second> <seconds> <seconds of the outage> <MiB for each engine>
setup() {
    kubectl create namespace "$run-$name" >/dev/null
    k create configmap alloy --from-literal=config.alloy="$(
        sed 's/hostname = "engine"/hostname = "main-engines"/' "$ALLOY")" >/dev/null
    k apply -f - >/dev/null <<EOF
{"apiVersion": "hitari.dev/v1alpha1", "kind": "SamplingGateway", "metadata": {"name": "main"},
 "spec": {"engine": "$ENGINE", "forwardTo": "http://backend:4317", "trial": "8s",
          "baseline": {"traces": 100, "logs": 100}, "maxShare": 1, "memoryMib": ${4:-256}}}
EOF
    eventually 90 2 k get samplinggateway main -o jsonpath='{.status.readyEngines}'
    sed '/^kind: RoleBinding/,$d; s/value: "36000"/value: "'"$2"'"/; s/value: "100"/value: "'"$1"'"/
        s/^          value: "'"$1"'"/&\n        - { name: SINK_DOWN, value: "'"$3"'" }\n        - { name: SETTLE_SECONDS, value: "45" }/
        s/^  terminationGracePeriodSeconds: 0/&\n  restartPolicy: Never/' tests/cluster/load.yaml |
        sed '$d' | k apply -f - >/dev/null
    eventually 40 Running k get pod load -o jsonpath='{.status.phase}'
    sleep 10
}
# count <the most that may be lost>
count() {
    local result restarts
    k wait pod load --for=jsonpath='{.status.phase}'=Succeeded --timeout=200s >/dev/null
    result=$(k logs load --tail=1 | jq -c '(.arrived | .plain + .errors + .customer) as $whole
        | {sent: .sent.traces, whole: $whole, lost: (.sent.traces - $whole - .arrived.incomplete),
           incomplete: .arrived.incomplete, repeated: .arrived.repeated}')
    restarts=$(k get pods -l app.kubernetes.io/name=hitari-engine \
        -o jsonpath='{.items[*].status.containerStatuses[0].restartCount}')
    say "$result, engine restarts: $restarts"
    [ "$(jq '.lost + .incomplete' <<<"$result")" -le "$1" ] || bad "at most $1 may be lost"
}
policy() {
    k apply -f - >/dev/null <<EOF
{"apiVersion": "hitari.dev/v1alpha1", "kind": "SamplingPolicy", "metadata": {"name": "$1"},
 "spec": {"gatewayRef": {"name": "main"}, "match": {"service": "$1"}, "samplingPercentage": 50}}
EOF
}
applied() {
    k get samplingpolicy "$1" -o jsonpath='{.status.conditions[?(@.type=="Applied")].reason}'
}

# Each engine holds up to five seconds of traces that it hasn't decided on, and what comes
# later for them. With two engines and 50 traces a second that is 125, and a few more until
# the collector notices.
HELD=250

nothing-breaks() { setup 50 40 '' && count 0; }
engine-deleted() {
    setup 50 40 ''
    k delete "$(engine 1)" --wait=false >/dev/null
    count 0
}
engine-killed() {
    setup 50 40 ''
    signal KILL "$(engine 1)"
    count $HELD
}
engine-frozen() {
    setup 50 40 ''
    local frozen thaw=$((SECONDS + 25))
    frozen=$(engine 1)
    signal STOP "$frozen"
    # Changes go on without it.
    policy other
    eventually 25 Applied applied other
    sleep $((thaw > SECONDS ? thaw - SECONDS : 0))
    signal CONT "$frozen"
    count $HELD
}
backend-down() { setup 50 40 5-45 && count 0; }
backend-down-and-busy() { setup 700 40 5-45 && count 0; }
canary-killed() {
    setup 50 40 ''
    policy other
    eventually 15 Trial applied other
    # Whichever has it, one of them is the canary.
    signal KILL "$(engine 1)"
    signal KILL "$(engine 2)"
    eventually 60 Applied applied other
    count $((HELD * 2))
}
# The parts that all gateways share, one after the other.
control-plane() {
    setup 50 220 ''
    local system='kubectl -n hitari-system' manifests=/etc/kubernetes/manifests

    policy operator-killed
    eventually 15 Trial applied operator-killed
    $system delete pod -l app.kubernetes.io/name=hitari-operator --force --grace-period=0 \
        >/dev/null 2>&1
    eventually 60 Applied applied operator-killed
    say "a trial goes on after its operator was killed"

    k patch configmap main-engines --type=merge -p '{"data": {"policies.json": "{"}}' >/dev/null
    eventually 30 '*operator-killed*' k get configmap main-engines -o jsonpath='{.data}'
    k delete configmap main-engines >/dev/null
    eventually 30 '*operator-killed*' k get configmap main-engines -o jsonpath='{.data}'
    say "a broken and a deleted ConfigMap are restored"
    $system scale deploy/hitari-gateway-operator --replicas=0 >/dev/null
    $system wait --for=delete pod -l app.kubernetes.io/name=hitari-operator --timeout=60s >/dev/null
    k delete configmap main-engines >/dev/null
    $system scale deploy/hitari-gateway-operator --replicas=1 >/dev/null
    eventually 40 '*operator-killed*' k get configmap main-engines -o jsonpath='{.data}'
    say "and also when the operator was away"

    kubectl -n kube-system scale deploy/coredns --replicas=0 >/dev/null
    sleep 25
    kubectl -n kube-system scale deploy/coredns --replicas=2 >/dev/null
    policy dns-back
    eventually 60 Applied applied dns-back
    say "changes go on after an outage of DNS"

    docker exec "$node" mv $manifests/kube-apiserver.yaml /etc/kubernetes/
    sleep 25
    docker exec "$node" mv /etc/kubernetes/kube-apiserver.yaml $manifests/
    eventually 90 ok kubectl get --raw /readyz
    policy api-back
    eventually 90 Applied applied api-back
    say "changes go on after an outage of the API server"
    count 0
}

scenario() {
    name=$1
    "$name" 2>&1
    kubectl delete namespace "$run-$name" --wait=false >/dev/null
}

kubectl apply --server-side --force-conflicts -f "$CHART/crds" >/dev/null
helm upgrade --install hitari-gateway "$CHART" -n hitari-system --create-namespace --wait \
    --set images.operator="hitari:$TAG,images.engine=hitari:$TAG" \
    --set images.arrowEngine="hitari-arrow:$TAG" >/dev/null || exit 1
all=(nothing-breaks engine-deleted engine-killed engine-frozen
    backend-down backend-down-and-busy canary-killed)
if [ $# -gt 0 ]; then all=("$@"); fi
for one in "${all[@]}"; do scenario "$one" & done
wait
if [ $# -eq 0 ]; then scenario control-plane; fi
if [ -e "$out/failed" ] && [ -z "${REPORT:-}" ]; then exit 1; fi
