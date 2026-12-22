#!/usr/bin/env bash
# Tests the operator on the cluster of the current kubectl context, which must be a kind
# cluster with the images hitari:test and hitari-arrow:test. ENGINE is Small or Arrow.
set -euo pipefail
cd "$(dirname "$0")/.."

ENGINE=${ENGINE:-Small}
ns=hitari-test-$RANDOM
case $(kubectl config current-context) in
kind-*) ;;
*) echo "not a kind cluster" >&2 && exit 1 ;;
esac

k() { kubectl -n "$ns" "$@"; }
step() { printf '\n== %s\n' "$*"; }
fail() {
    echo "FAILED: $*" >&2
    k get samplinggateways,samplingpolicies,samplingboosts -o wide >&2
    kubectl -n hitari-system logs deploy/hitari-operator --tail=8 | cut -c1-400 >&2
    exit 1
}
# eventually <seconds> <expected pattern> <command...>
eventually() {
    local seconds=$1 pattern=$2 got='' end
    shift 2
    end=$((SECONDS + seconds))
    while [ $SECONDS -lt $end ]; do
        got=$("$@" 2>&1) || true
        # shellcheck disable=SC2053
        [[ $got == $pattern ]] && echo "ok: ${got:0:150}" && return
        sleep 0.5
    done
    fail "$* gave '$got', not $pattern"
}
# refused <expected text> <command...>
refused() {
    local text=$1 got
    shift
    if got=$("$@" 2>&1); then fail "$* was not refused"; fi
    [[ $got == *"$text"* ]] || fail "'$got' does not say '$text'"
    echo "ok: ${got:0:220}"
}
boost() { # boost <name> <user> <spec as JSON>
    k create --as="$2" -f - <<EOF
{"apiVersion": "hitari.dev/v1alpha1", "kind": "SamplingBoost", "metadata": {"name": "$1"},
 "spec": $(jq -c --arg by "$2" '{requestedBy: $by, reason: "a test"} + .' <<<"$3")}
EOF
}
phase() { k get samplingboost "$1" -o jsonpath='{.status.phase}: {.status.message}'; }
status() { k get samplingboost "$1" -o json | jq -r ".status.$2"; }
applied() {
    k get samplingpolicy "$1" \
        -o jsonpath='{.status.conditions[0].reason}: {.status.conditions[0].message}'
}
in_force() {
    k get configmap main-engines -o json | jq -c '.data["policies.json"] | fromjson
        | .set.policies | map_values(.samplingPercentage | floor)'
}
decide() { # decide <boost> <user> <approved>
    k patch samplingboost "$1" --as="$2" --subresource=status --type=merge \
        -p "{\"status\": {\"decision\": {\"approved\": $3, \"by\": \"$2\"}}}"
}
arrived() { k logs load --tail=1 | grep -o '{.*}'; }
customer='"match": {"service": "shop", "attributes": {"customer.id": "42"}}, "samplingPercentage": 100'
plain='"match": {"service": "shop", "spanName": "step-1"}'

step "Install"
helm upgrade --install hitari chart -n hitari-system --create-namespace --wait \
    --set images.operator=hitari:test,images.engine=hitari:test \
    --set images.arrowEngine=hitari-arrow:test >/dev/null
kubectl create namespace "$ns" >/dev/null
trap 'kubectl delete namespace "$ns" --wait=false >/dev/null' EXIT
k create configmap alloy --from-literal=config.alloy="$(
    sed -e 's/hostname = "engine"/hostname = "main-engines"/' \
        -e '0,/traces = \[/s//&\n\t\t\totelcol.exporter.otlp.look_back.input,/' config/alloy.alloy
    cat config/look-back.alloy)"
k apply -f tests/cluster/load.yaml -f tests/cluster/tempo.yaml -f examples/allowances.yaml
sed "s/engine: Small/engine: $ENGINE/; s/^  replicas: 2/  trial: 8s\n&/" examples/gateway.yaml |
    k apply -f -

step "The engines run and forward errors"
eventually 90 2 k get samplinggateway main -o jsonpath='{.status.readyEngines}'
eventually 60 'Applied: *' applied errors
eventually 60 '*"errors":[1-9]*' arrived

step "A boost goes through its trial, looks back and ends by itself"
boost look ana "{\"allowanceRef\": {\"name\": \"look-closer\"}, $customer,
    \"duration\": \"35s\", \"lookBack\": true}"
eventually 20 'Trial: runs*' phase look
eventually 30 'Active: *' phase look
eventually 15 '[1-9]*' status look recovered.traces
eventually 20 '[1-9]*' status look matched
eventually 40 'Ended: *' phase look
eventually 10 '{"policy/errors":100}' in_force

step "Limits hold"
for spec in '"decides": "traces", "match": {"service": "stock"}, "samplingPercentage": 50' \
    "$customer, \"duration\": \"3h\"" "$customer, \"skipTrial\": true"; do
    k delete samplingboost over --ignore-not-found >/dev/null
    boost over ana "{\"allowanceRef\": {\"name\": \"look-closer\"}, $spec}" >/dev/null
    eventually 10 'Denied: *' phase over
done
boost much ana "{\"allowanceRef\": {\"name\": \"look-closer\"}, $plain, \"samplingPercentage\": 100}"
eventually 20 'Failed: would keep *over the limit*' phase much

step "A boost raises the level of a service that runs"
shop() { kubectl get --raw "/api/v1/namespaces/$ns/services/shop:3000/proxy/orders/1" 2>/dev/null; }
extra() { shop >/dev/null; arrived | jq .extra_logs; }
eventually 30 'order 1 is ready' shop
sleep 8 # What it logged so far is decided, exported and counted.
eventually 1 0 extra
boost loud ana '{"allowanceRef": {"name": "look-closer"}, "decides": "logs",
    "match": {"service": "shop"}, "samplingPercentage": 100, "level": "trace", "targets": ["shop"],
    "duration": "40s"}'
eventually 40 '[1-9]*' extra
eventually 15 '1' status loud instances
eventually 60 'Ended: *' phase loud
sleep 12 # The same, and the service goes back within 5 seconds.
before=$(extra)
sleep 12
[ "$(extra)" = "$before" ] || fail "the shop still sends more than usual"
echo "ok: $before extra log records, and no more after its end"

step "Only the right people ask and approve"
allowance='"allowanceRef": {"name": "incident"}'
refused 'dan may not use' boost x dan "{$allowance, $customer}"
refused 'requestedBy must be ana' boost x ana "{$allowance, $customer, \"requestedBy\": \"ben\"}"
boost asked ana "{$allowance, $customer, \"skipTrial\": true}"
eventually 10 'PendingApproval: *' phase asked
eventually 10 '[1-9]*' status asked preview.wouldKeep
refused "can't be edited" k patch samplingboost asked --type=merge -p '{"spec": {"samplingPercentage": 1}}'
refused 'someone else' decide asked ana true
refused 'dan may not approve' decide asked dan true
refused 'only the operator' k patch samplingboost asked --as=ben --subresource=status \
    --type=merge -p '{"status": {"phase": "Active"}}'
refused 'decision.by must be ben' k patch samplingboost asked --as=ben --subresource=status \
    --type=merge -p '{"status": {"decision": {"approved": true, "by": "ana"}}}'
decide asked ben true
# It skips the trial.
eventually 6 'Active: *' phase asked
boost unwanted ana "{$allowance, $customer}"
eventually 10 'PendingApproval: *' phase unwanted
decide unwanted ben false
eventually 10 'Denied: denied by ben' phase unwanted

step "Deleting a boost ends it"
eventually 10 '*"boost/asked":100*' in_force
k delete samplingboost asked --as=ana
eventually 5 '{"policy/errors":100}' in_force

step "A lasting policy that keeps too much is not applied, and the last good one stays"
policy() {
    k apply -f - <<EOF
{"apiVersion": "hitari.dev/v1alpha1", "kind": "SamplingPolicy", "metadata": {"name": "books"},
 "spec": {"gatewayRef": {"name": "main"}, "match": {"spanName": "GET /books/{id}"}, "samplingPercentage": $1}}
EOF
}
policy 10
eventually 30 'Applied: *' applied books
policy 90
eventually 20 'Refused: would keep*' applied books
eventually 5 '{"policy/books":10,"policy/errors":100}' in_force
policy 12
eventually 30 'Applied: *' applied books
eventually 5 '{"policy/books":12,"policy/errors":100}' in_force

step "A boost ends while the operator is down"
boost unattended ana "{\"allowanceRef\": {\"name\": \"look-closer\"}, $customer, \"duration\": \"30s\"}"
eventually 25 'Active: *' phase unattended
kubectl -n hitari-system scale deploy/hitari-operator --replicas=0 >/dev/null
kubectl -n hitari-system wait --for=delete pod -l app.kubernetes.io/name=hitari-operator \
    --timeout=60s
sleep 28 # The boost ends, and the engines decide on what came before.
before=$(arrived | jq .customer)
sleep 11
after=$(arrived | jq .customer)
# One customer trace each second, of which the baseline keeps 5% and `books` 12%.
[ $((after - before)) -le 5 ] || fail "still kept $((after - before)) customer traces"
echo "ok: kept $((after - before)) of about 10 customer traces"
eventually 1 'Active: *' phase unattended
kubectl -n hitari-system scale deploy/hitari-operator --replicas=1 >/dev/null
eventually 40 'Ended: *' phase unattended
eventually 10 '{"policy/books":12,"policy/errors":100}' in_force

step "Nothing was cut in pieces"
eventually 1 '*"incomplete":0,*"repeated":0*' arrived

step "A boost looks back in Tempo, past what the engines remember"
k rollout restart deploy/main-engines
k rollout status deploy/main-engines --timeout=120s | tail -1
k patch samplinggateway main --type=merge -p \
    '{"spec": {"lookBack": {"tempo": {"url": "http://tempo:3200", "tenant": "recent"}}}}'
before=$(arrived | jq .customer)
boost older ana "{\"allowanceRef\": {\"name\": \"look-closer\"}, $customer, \"lookBack\": true}"
eventually 40 'Active: *' phase older
# There was one of these traces each second since the start, minutes ago.
eventually 60 '{*"done":true,"traces":[1-9][0-9][0-9]}' status older 'fromTempo | tojson'
eventually 1 'Active: in force on every engine' phase older
echo "ok: from memory $(status older 'recovered | tojson')"
sleep 3
after=$(arrived | jq .customer)
[ $((after - before)) -gt 80 ] || fail "only $((after - before)) old traces arrived"
echo "ok: $((after - before)) old traces arrived"
printf '\nAll passed with the engine %s\n' "$ENGINE"
