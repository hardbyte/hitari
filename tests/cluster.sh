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
    k get pipelines,telemetrypolicies,temporarychanges -o wide >&2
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
change() { # change <name> <user> <spec as JSON>
    k create --as="$2" -f - <<EOF
{"apiVersion": "hitari.dev/v1alpha1", "kind": "TemporaryChange", "metadata": {"name": "$1"},
 "spec": $(jq -c --arg by "$2" '{requestedBy: $by, reason: "a test"} + .' <<<"$3")}
EOF
}
phase() { k get temporarychange "$1" -o jsonpath='{.status.phase}: {.status.message}'; }
status() { k get temporarychange "$1" -o json | jq -r ".status.$2"; }
applied() {
    k get telemetrypolicy "$1" \
        -o jsonpath='{.status.conditions[0].reason}: {.status.conditions[0].message}'
}
in_force() {
    k get configmap main-engines -o json | jq -c '.data["policies.json"] | fromjson
        | .set.policies | map_values(.keep | floor)'
}
decide() { # decide <change> <user> <approved>
    k patch temporarychange "$1" --as="$2" --subresource=status --type=merge \
        -p "{\"status\": {\"decision\": {\"approved\": $3, \"by\": \"$2\"}}}"
}
arrived() { k logs load --tail=1 | grep -o '{.*}'; }
customer='"match": {"service": "shop", "attributes": {"customer.id": "42"}}, "keep": 100'
plain='"match": {"service": "shop", "spanName": "step-1"}'

step "Install"
helm upgrade --install hitari chart -n hitari-system --create-namespace --wait \
    --set images.operator=hitari:test,images.engine=hitari:test \
    --set images.arrowEngine=hitari-arrow:test >/dev/null
kubectl create namespace "$ns" >/dev/null
trap 'kubectl delete namespace "$ns" --wait=false >/dev/null' EXIT
k create configmap alloy --from-literal=config.alloy="$(
    sed 's/hostname = "engine"/hostname = "main-engines"/' config/alloy.alloy)"
k apply -f tests/cluster/load.yaml -f examples/allowances.yaml
sed "s/engine: Small/engine: $ENGINE/; s/^  replicas: 2/  trial: 8s\n&/" examples/pipeline.yaml |
    k apply -f -

step "The engines run and forward errors"
eventually 90 2 k get pipeline main -o jsonpath='{.status.readyEngines}'
eventually 60 'Applied: *' applied errors
eventually 60 '*"errors":[1-9]*' arrived

step "A temporary change goes through its trial, reaches back and ends by itself"
change look ana "{\"allowanceRef\": {\"name\": \"look-closer\"}, $customer,
    \"duration\": \"35s\", \"lookBack\": true}"
eventually 20 'Trial: runs*' phase look
eventually 30 'Active: *' phase look
eventually 15 '[1-9]*' status look recovered.traces
eventually 20 '[1-9]*' status look matched
eventually 40 'Ended: *' phase look
eventually 10 '{"policy/errors":100}' in_force

step "Limits hold"
for spec in '"decides": "traces", "match": {"service": "stock"}, "keep": 50' "$plain, \"keep\": 1" \
    "$customer, \"duration\": \"3h\"" "$customer, \"skipTrial\": true"; do
    k delete temporarychange over --ignore-not-found >/dev/null
    change over ana "{\"allowanceRef\": {\"name\": \"look-closer\"}, $spec}" >/dev/null
    eventually 10 'Denied: *' phase over
done
change much ana "{\"allowanceRef\": {\"name\": \"look-closer\"}, $plain, \"keep\": 100}"
eventually 20 'Failed: would keep *over the limit*' phase much

step "Only the right people ask and approve"
allowance='"allowanceRef": {"name": "incident"}'
refused 'dan may not use' change x dan "{$allowance, $customer}"
refused 'requestedBy must be ana' change x ana "{$allowance, $customer, \"requestedBy\": \"ben\"}"
change asked ana "{$allowance, $customer, \"skipTrial\": true}"
eventually 10 'PendingApproval: *' phase asked
eventually 10 '[1-9]*' status asked preview.wouldKeep
refused "can't be edited" k patch temporarychange asked --type=merge -p '{"spec": {"keep": 1}}'
refused 'someone else' decide asked ana true
refused 'dan may not approve' decide asked dan true
refused 'only the operator' k patch temporarychange asked --as=ben --subresource=status \
    --type=merge -p '{"status": {"phase": "Active"}}'
refused 'decision.by must be ben' k patch temporarychange asked --as=ben --subresource=status \
    --type=merge -p '{"status": {"decision": {"approved": true, "by": "ana"}}}'
decide asked ben true
# It skips the trial.
eventually 6 'Active: *' phase asked
change unwanted ana "{$allowance, $customer}"
eventually 10 'PendingApproval: *' phase unwanted
decide unwanted ben false
eventually 10 'Denied: denied by ben' phase unwanted

step "Deleting a change ends it"
eventually 10 '*"change/asked":100*' in_force
k delete temporarychange asked --as=ana
eventually 5 '{"policy/errors":100}' in_force

step "A lasting policy that keeps too much is not applied, and the last good one stays"
policy() {
    k apply -f - <<EOF
{"apiVersion": "hitari.dev/v1alpha1", "kind": "TelemetryPolicy", "metadata": {"name": "books"},
 "spec": {"pipelineRef": {"name": "main"}, "match": {"spanName": "GET /books/{id}"}, "keep": $1}}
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

step "A change ends while the operator is down"
change unattended ana "{\"allowanceRef\": {\"name\": \"look-closer\"}, $customer, \"duration\": \"30s\"}"
eventually 25 'Active: *' phase unattended
kubectl -n hitari-system scale deploy/hitari-operator --replicas=0 >/dev/null
kubectl -n hitari-system wait --for=delete pod -l app.kubernetes.io/name=hitari-operator \
    --timeout=60s
sleep 28 # The change ends, and the engines decide on what came before.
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
printf '\nAll passed with the engine %s\n' "$ENGINE"
