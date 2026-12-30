#!/usr/bin/env bash
# Tests the library for Blood on the cluster of the current kubectl context, which must be a kind
# cluster with the images hitari:test and hitari-blood:test. HITARI is the command line tool.
set -euo pipefail
cd "$(dirname "$0")/.."

HITARI=${HITARI:-target/release/kubectl-hitari}
ns=blood-test-$RANDOM
case $(kubectl config current-context) in
kind-* | orbstack) ;;
*) echo "not a local cluster" >&2 && exit 1 ;;
esac

k() { kubectl -n "$ns" "$@"; }
step() { printf '\n== %s\n' "$*"; }
fail() {
    echo "FAILED: $*" >&2
    k get telemetryoverrides -o wide >&2
    k logs -l app=reviews --tail=8 >&2
    exit 1
}
# eventually <seconds> <expected pattern> <command...>
eventually() {
    local pattern=$2 got='' end=$((SECONDS + $1))
    shift 2
    while :; do
        got=$("$@" 2>&1) || true
        # shellcheck disable=SC2053
        [[ $got == $pattern ]] && echo "ok: ${got:0:200}" && return
        [ $SECONDS -lt $end ] || break
        sleep 0.5
    done
    fail "$* gave '$got', not $pattern"
}
# Asks each instance once.
review() { # review <customer>
    local ip
    for ip in $(k get pods -l app=reviews -o jsonpath='{.items[*].status.podIP}'); do
        k exec client -- bash -c 'exec 3<>/dev/tcp/'"$ip"'/3000
            printf "GET /reviews/tea HTTP/1.1\r\nhost: reviews\r\nx-customer-id: '"$1"'\r\nconnection: close\r\n\r\n" >&3
            cat <&3 >/dev/null'
    done
}
# written <jq condition>: how many such records the instances have written
written() { k logs -l app=reviews --tail=-1 | jq -s "[.[] | select($1)] | length"; }
status() { k get telemetryoverride "$1" -o json | jq -r ".status.$2"; }
detail='.kind == "event" and .level == "debug"'
span='.kind == "span_end" and .level == "debug"'

step "Install"
helm upgrade --install hitari chart -n hitari-system --create-namespace --wait \
    --set image=hitari:test >/dev/null
kubectl create namespace "$ns" >/dev/null
trap 'kubectl delete namespace "$ns" --wait=false >/dev/null' EXIT
k apply -f tests/blood.yaml -f examples/policies.yaml >/dev/null
k run client --image=hitari:test --image-pull-policy=IfNotPresent --command -- sleep infinity >/dev/null
k rollout status deploy/reviews --timeout=60s | tail -1
k wait pod --all --for=condition=Ready --timeout=60s >/dev/null
services() {
    k get telemetryoverridepolicy default -o json |
        jq -r '.status.services[] | "\(.name) \(.instances) \(.usualLogs) \(.usualTraces)"'
}
eventually 20 'reviews 2 info info' services

step "One customer, for logs only"
"$HITARI" -n "$ns" set reviews --logs reviews.ratings=debug --when 'customer.id == "42"' --for 20s --watch 0s |
    tee /tmp/set.$$
grep -q 'in force on 2 of 2 instances' /tmp/set.$$ || fail "not confirmed"
name=$(k get telemetryoverrides -o jsonpath='{.items[0].metadata.name}')
review 41
review 42
eventually 5 2 written "$detail"
eventually 1 0 written "$span"
eventually 8 2 status "$name" logsAdded

step "It ends by itself, also without the control service"
kubectl -n hitari-system scale deploy/hitari-control --replicas=0 >/dev/null
while [ "$(date +%s)" -le "$(date -d "$(status "$name" expiresAt)" +%s)" ]; do sleep 0.5; done
sleep 1
review 42
sleep 1
eventually 1 2 written "$detail"
eventually 5 2 written '.level == "warn" and .target == "hitari"'
kubectl -n hitari-system scale deploy/hitari-control --replicas=1 >/dev/null
kubectl -n hitari-system rollout status deploy/hitari-control --timeout=60s | tail -1
eventually 40 'reviews 2 info info' services

step "Traces, and less than usual"
k delete telemetryoverrides --all >/dev/null
"$HITARI" -n "$ns" set reviews --logs off --traces reviews=debug --for 1m --watch 0s | grep 'in force on 2 of 2'
usual=$(written '.kind == "event" and .target == "reviews"')
review 42
eventually 5 2 written "$span"
eventually 1 2 written "$detail"
eventually 1 "$usual" written '.kind == "event" and .target == "reviews"'
name=$(k get telemetryoverrides -o jsonpath='{.items[0].metadata.name}')
eventually 8 2 status "$name" spansAdded
eventually 1 2 status "$name" logsRemoved

step "It stops cleanly at a signal"
pod=$(k get pods -l app=reviews -o jsonpath='{.items[0].metadata.name}')
start=$SECONDS
k delete pod "$pod" >/dev/null
[ $((SECONDS - start)) -le 5 ] || fail "it took $((SECONDS - start)) s"
echo "ok: took $((SECONDS - start)) s"

printf '\nAll passed.\n'
