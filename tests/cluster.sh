#!/usr/bin/env bash
# Tests live levels on the cluster of the current kubectl context, which must be a kind
# cluster with the images hitari:test and hitari-python:test. HITARI is the command line tool.
set -euo pipefail
cd "$(dirname "$0")/.."

HITARI=${HITARI:-target/release/kubectl-hitari}
ns=overrides-test-$RANDOM
case $(kubectl config current-context) in
kind-* | orbstack) ;;
*) echo "not a local cluster" >&2 && exit 1 ;;
esac

k() { kubectl -n "$ns" "$@"; }
# Sets without the wait for a first effect, as the requests here come later.
hitari() {
    if [ "$1" = set ] && [[ " $* " != *" --try "* ]]; then set -- "$@" --watch "${watch:-0s}"; fi
    "$HITARI" -n "$ns" "$@"
}
step() { printf '\n== %s\n' "$*"; }
fail() {
    echo "FAILED: $*" >&2
    k get telemetryoverrides -o wide >&2
    kubectl -n hitari-system logs deploy/hitari-control --tail=8 | cut -c1-400 >&2
    exit 1
}
# eventually <seconds> <expected pattern> <command...>
eventually() {
    local seconds=$1 pattern=$2 got='' end
    shift 2
    end=$((SECONDS + seconds))
    while :; do
        got=$("$@" 2>&1) || true
        # shellcheck disable=SC2053
        [[ $got == $pattern ]] && echo "ok: ${got:0:200}" && return
        [ $SECONDS -lt $end ] || break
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
    echo "ok: $(tail -1 <<<"$got" | cut -c1-220)"
}
override() { # override <name> <user> <spec as JSON>
    k create --as="$2" -f - <<EOF
{"apiVersion": "hitari.dev/v1alpha1", "kind": "TelemetryOverride", "metadata": {"name": "$1"},
 "spec": $(jq -c --arg by "$2" '{requestedBy: $by, service: "shop", logs: "debug"} + .' <<<"$3")}
EOF
}
phase() { k get telemetryoverride "$1" -o jsonpath='{.status.phase}: {.status.message}'; }
status() { k get telemetryoverride "$1" -o json | jq -r ".status.$2"; }
ended_early() { kubectl -n hitari-system logs deploy/hitari-control | grep "Ended early.*$1"; }
order() { # order <customer> <number>
    # The image has no curl.
    k exec shop-client -- bash -c 'for i in $(seq 1 '"$2"'); do
        exec 3<>/dev/tcp/shop/3000
        printf "GET /orders/'"$1"' HTTP/1.1\r\nhost: shop\r\nx-customer-id: '"$1"'\r\nconnection: close\r\n\r\n" >&3
        cat <&3 >/dev/null
    done'
}
# written <app> <jq condition>: how many such records its instances have written
written() { k logs -l "app=$1" --tail=-1 | jq -R 'fromjson? // empty' | jq -s "[.[] | select($2)] | length"; }
debug='.level == "DEBUG" and .target == "shop::prices"'

step "Install"
helm upgrade --install hitari chart -n hitari-system --create-namespace --wait \
    --set image=hitari:test >/dev/null
kubectl -n hitari-system rollout restart deploy/hitari-control >/dev/null
kubectl -n hitari-system rollout status deploy/hitari-control --timeout=60s | tail -1
kubectl create namespace "$ns" >/dev/null
trap 'kill "${ui:-}" 2>/dev/null || true; kubectl delete namespace "$ns" --wait=false >/dev/null' EXIT
k apply -f tests/cluster.yaml -f examples/policies.yaml >/dev/null
k run shop-client --image=hitari:test --image-pull-policy=IfNotPresent --command -- sleep infinity >/dev/null
k rollout status deploy/shop --timeout=60s | tail -1
k wait pod --all --for=condition=Ready --timeout=60s >/dev/null
pods=$(k get pods -l app=shop -o jsonpath='{.items[*].metadata.name}')
sleep 5 # Each instance has asked.
order 41 5
eventually 1 0 written shop "$debug"

step "A policy lists the services that can be changed"
services() { k get telemetryoverridepolicy default -o json | jq -r '.status.services[] | "\(.name) \(.instances)"' | paste -sd,; }
eventually 20 'quotes 1,shop 2,stock 1' services
usual() { k get telemetryoverridepolicy default -o json | jq -r '.status.services[].usualLogs' | paste -sd' '; }
eventually 10 'info* info* info*' usual

step "One customer is in force on every instance, without a restart"
start=$SECONDS
hitari set shop --as ana --logs shop::prices=debug --when 'customer.id == "42"' --for 40s --reason "a test" |
    tee /tmp/set.$$
echo "ok: took $((SECONDS - start)) s"
[ $((SECONDS - start)) -le 15 ] || fail "too slow"
grep -q 'in force on 2 of 2 instances' /tmp/set.$$ || fail "not confirmed"
order 41 10
order 42 10
# Three items in each order.
eventually 5 30 written shop "$debug"
eventually 1 30 written shop "$debug and .span[\"customer.id\"] == \"42\""
eventually 1 0 written shop '.fields.card != null'
hitari list
eventually 1 '*shop::prices=debug*customer.id == "42"*ana*in force on 2 of 2*a test*' hitari list
name=$(k get telemetryoverrides -o jsonpath='{.items[0].metadata.name}')
eventually 8 30 status "$name" logsAdded
eventually 45 'Ended: its time is over' phase "$name"
order 42 5
eventually 1 30 written shop "$debug"
[ "$pods" = "$(k get pods -l app=shop -o jsonpath='{.items[*].metadata.name}')" ] ||
    fail "the shop was restarted"
eventually 1 'No overrides are in force.*' hitari list

step "A Python service, with a span that is usually not made"
quotes() { # quotes <customer>
    k exec quotes -- python -c "from urllib.request import Request, urlopen
urlopen(Request('http://localhost:3000/quotes/$1', headers={'x-customer-id': '$1'})).read()"
}
quoted() { k logs quotes | grep -c "$1" || true; }
quotes 42
eventually 5 1 quoted 'INFO quotes Answered'
hitari set quotes --as ana --logs quotes.database=debug --traces quotes.database=debug \
    --when 'customer.id == 42' --for 30s | tee /tmp/set.$$
grep -q 'in force on 1 of 1 instances' /tmp/set.$$ || fail "not confirmed"
quotes 41
quotes 42
eventually 5 1 quoted 'DEBUG quotes.database Looked up quote 42'
eventually 1 1 quoted '"name": "SELECT quotes"'
eventually 1 0 quoted 'Looked up quote 41'
name=$(k get telemetryoverrides -o json | jq -r '.items[] | select(.spec.service == "quotes").metadata.name')
eventually 8 1 status "$name" logsAdded
eventually 1 1 status "$name" spansAdded
eventually 35 'Ended: its time is over' phase "$name"
quotes 42
eventually 5 4 quoted 'INFO quotes Answered'
eventually 1 1 quoted 'DEBUG'

step "Levels for logs never change traces, and the other way round"
usual_traces() { k get telemetryoverridepolicy default -o json | jq -r '.status.services[] | "\(.name)=\(.usualTraces)"' | paste -sd,; }
eventually 1 'quotes=info,shop=null,stock=null' usual_traces
hitari set quotes --as ana --logs quotes.database=debug >/dev/null
quotes 43
eventually 5 1 quoted 'Looked up quote 43'
eventually 1 1 quoted '"name": "SELECT quotes"'
k delete telemetryoverrides --all >/dev/null
hitari set quotes --as ana --traces quotes.database=debug >/dev/null
# The other one has ended by the time that this one is confirmed.
quotes 44
eventually 5 2 quoted '"name": "SELECT quotes"'
eventually 1 0 quoted 'Looked up quote 44'
hitari end "$(k get telemetryoverrides -o jsonpath='{.items[0].metadata.name}')" --as ana
# The shop exports no traces.
refused 'this service has no traces that Hītari can change' hitari set shop --as ana --traces debug
hitari set shop --as ana --logs debug --traces debug | grep 'in force on 2 of 2.*but this service has no traces'
refused 'which levels logs or traces go to' override neither ana '{"logs": null}'
refused 'required' hitari set shop --as ana
k delete telemetryoverrides --all >/dev/null

step "It says when an override has no effect"
refused 'only quotes, shop, stock' hitari set shpo --as ana --logs debug --wait 12s
eventually 1 'No overrides are in force.*' hitari list
watch=3s eventually 1 '*It changed nothing yet.*It ends in*' hitari set shop --as ana --logs shop::nothing=debug --for 30s
watch=15s eventually 1 '*So far it added * log records.*It ends in*' hitari set shop --as ana --logs shop::prices=debug --for 30s &
waiting=$!
for _ in 1 2 3 4 5; do sleep 2 && order 42 2; done
wait $waiting
k delete telemetryoverrides --all >/dev/null
override odd ana '{"logs": "shop::nothing=debug"}'
eventually 15 'Active: in force on 2 of 2 instances, but it changed nothing yet' phase odd
hitari end odd --as ana
eventually 5 'Ended: ended early by ana' phase odd

step "A trial says how much a level adds, and never lowers one"
refused 'a trial would lose some' hitari set shop --as ana --logs debug,shop::prices=warn --try
refused 'Nothing shows what is usual for shpo' hitari set shpo --as ana --logs debug --try
refused 'cannot be used with' hitari set shop --as ana --logs debug --try --for 5m
eventually 1 'No overrides are in force.*' hitari list
hitari set shop --as ana --logs shop::prices=debug --try >/tmp/set.$$ &
waiting=$!
while kill -0 $waiting 2>/dev/null; do order 42 2; sleep 1; done
wait $waiting || fail "$(cat /tmp/set.$$)"
eventually 1 '*Extra log records, over all instances: about [1-9]* per *' cat /tmp/set.$$
k delete telemetryoverrides --all >/dev/null

step "It lists the services, and what is printed can be cut off"
eventually 1 '*shop * 2 * info* -*' hitari services
eventually 1 "*$ns/quotes * 1 * info * info*" hitari services -A
hitari services --as ana | head -1 | grep '^SERVICE'
hitari set stock --as ana --logs debug --for 30s | head -1 >/dev/null
[ "${PIPESTATUS[0]}" = 0 ] || fail "it failed when its output was cut off"
k delete telemetryoverrides --all >/dev/null

step "The page does the same, with the rights of whoever started it"
page() { # page <method> <path> [body]
    curl -sS --noproxy '*' -X "$1" "http://127.0.0.1:8377/api/$2" -H "x-hitari-token: $token" \
        -H 'content-type: application/json' ${3:+-d "$3"}
}
serve() { # serve <user>
    # Not the function, or only its shell would be stopped.
    "$HITARI" -n "$ns" ui --as "$1" >/tmp/ui.$$ &
    ui=$!
    eventually 10 '*It acts as*' cat /tmp/ui.$$
    token=$(sed -n 's/^Open .*#//p' /tmp/ui.$$)
}
asks() { jq -nc --arg by "$1" '{requestedBy: $by, service: "shop", logs: "debug", duration: "40s"}'; }
serve ana
eventually 1 '*"name":"shop"*' page GET "$ns"
# Nobody else can take her place.
made=$(page POST "$ns/overrides" "$(asks ben)" | jq -r .name)
eventually 15 '*shop*ana*in force on 2 of 2*' hitari list
token=wrong eventually 1 'open the address*' page GET "$ns"
page DELETE "$ns/overrides/$made" >/dev/null
eventually 5 'Ended: ended early by ana' phase "$made"
check() { page POST -/check "$(jq -nc --arg logs "$1" --arg when "$2" '{logs: $logs, when: $when}')"; }
eventually 1 '{"error":null}' check shop::prices=trace '"x-tenant" in attributes || has(attributes.took) || took > 5'
eventually 1 '*Write == to compare*' check debug 'customer.id = 42'
eventually 1 '*logs: *no level loud*' check loud 'customer.id == 42'
kill "$ui"
serve dan
eventually 1 '*dan may not use*' page POST "$ns/overrides" "$(asks dan)"
kill "$ui"

step "Less than usual, except where someone wants more"
hitari set shop --as ana --logs warn --for 30s | grep 'in force on 2 of 2'
hitari set shop --as agent --logs shop::prices=debug --when 'customer.id in ["42", "43"] && !has(nothing.here)' --for 60s |
    grep 'in force on 2 of 2'
info='.level == "INFO" and .target != "hitari_tracing::follow"'
before=$(written shop "$info") detail=$(written shop "$debug")
order 41 3
order 42 1
sleep 1
eventually 1 $((detail + 3)) written shop "$debug"
eventually 1 "$before" written shop "$info"
quiet=$(k get telemetryoverrides -o json | jq -r '.items[] | select(.spec.logs == "warn").metadata.name')
eventually 8 '[1-9]*' status "$quiet" logsRemoved
eventually 35 'Ended: its time is over' phase "$quiet"
order 41 1
eventually 5 $((before + 1)) written shop "$info"

step "An instance that can't follow it makes the command fail"
# Stands in for a service with an old library.
k exec shop-client -- timeout 40 bash -c 'reports=
    while sleep 1; do
        body="{\"namespace\": \"'"$ns"'\", \"service\": \"legacy\", \"instance\": \"1\", \"overrides\": [$reports]}"
        exec 3<>/dev/tcp/hitari-control.hitari-system/80
        printf "POST /v1/overrides HTTP/1.1\r\nhost: hitari\r\ncontent-type: application/json\r\ncontent-length: %s\r\nconnection: close\r\n\r\n%s" "${#body}" "$body" >&3
        uid=$(cat <&3 | grep -o "\"uid\":\"[^\"]*\"" | head -1)
        reports=${uid:+"{$uid, \"isRefused\": true, \"problem\": {\"cause\": \"tooOld\"}}"}
    done' >/dev/null 2>&1 &
sleep 3
refused '1 of 1 instances refused it: this service'"'"'s Hītari library is too old for part of it' hitari set legacy --as ana --logs debug
k delete telemetryoverrides --all >/dev/null

step "A condition that services can't check is refused"
refused 'Write == to compare' hitari set shop --as ana --logs debug --when 'customer.id = 42'
override regexp ana '{"when": "customer.id.matches(\"4.\")"}'
eventually 10 'Denied: when: there is no matches() here*' phase regexp
k delete telemetryoverrides --all >/dev/null

step "It names its cluster, and never takes another"
k delete telemetryoverrides --all >/dev/null
context=$(kubectl config current-context)
hitari set stock --as ana --logs debug --reason "a test" | tee /tmp/set.$$
grep -qF "In $ns on $context (" /tmp/set.$$ || fail "the cluster is not named"
eventually 1 '*in force on 1 of 1*a test*' hitari list
# The command to copy works while another context is the current one.
kubectl config view --raw >/tmp/kubeconfig.$$
KUBECONFIG=/tmp/kubeconfig.$$ kubectl config set-context elsewhere --cluster=elsewhere >/dev/null
KUBECONFIG=/tmp/kubeconfig.$$ kubectl config use-context elsewhere >/dev/null
end=$(sed -n 's/^Made .*: kubectl hitari //p' /tmp/set.$$)
# shellcheck disable=SC2086
KUBECONFIG=/tmp/kubeconfig.$$ "$HITARI" $end
rm /tmp/kubeconfig.$$
eventually 5 'No overrides are in force.*' hitari list
refused 'no-such-cluster' hitari set shop --logs debug --context no-such-cluster
refused '/no/such/file' hitari set shop --logs debug --kubeconfig /no/such/file

step "Ending one says what still holds"
k delete telemetryoverrides --all >/dev/null
hitari set stock --as ana --logs trace >/dev/null
hitari set stock --as ana --logs debug >/dev/null
name=$(k get telemetryoverrides -o json | jq -r '.items[] | select(.spec.logs == "debug").metadata.name')
eventually 1 "*still sets stock's logs to trace." hitari end "$name" --as ana
k delete telemetryoverrides --all >/dev/null

step "An older resource definition refuses what it doesn't know"
override old ana '{}'
spec=/spec/versions/0/schema/openAPIV3Schema/properties/spec
kubectl patch crd telemetryoverrides.hitari.dev --type=json -p '[
    {"op": "remove", "path": "'$spec'/properties/when"},
    {"op": "remove", "path": "'$spec'/properties/endedBy"},
    {"op": "replace", "path": "'$spec'/x-kubernetes-validations/0/rule", "value": "self == oldSelf"}]' >/dev/null
sleep 3
refused 'definitions in the cluster are older' \
    hitari set shop --as ana --logs debug --when 'customer.id == "42"' --wait 1s
# Ending one still works, without a record.
hitari end old --as ana
refused 'not found' k get telemetryoverride old
kubectl apply --server-side --force-conflicts -f chart/crds >/dev/null
sleep 3
eventually 1 'No overrides are in force.*' hitari list

step "Limits hold"
refused 'no more detail than debug' hitari set shop --as ana --logs trace --policy strict
refused 'at most 8h' hitari set shop --as ana --logs debug --for 9h
refused 'such as 20m' hitari set shop --as ana --logs debug --for 20
[[ $(hitari set shop --as ana --logs debug --for 9h 2>&1) != *Made* ]] || fail "it was made first"
refused 'more than 7 days' hitari set shop --as ana --logs debug --for 100000y
refused 'does not allow to change shop::cards' hitari set shop --as ana --logs shop::cards=debug --policy strict
refused 'no TelemetryOverridePolicy other here' hitari set shop --logs debug --policy other

step "Only the right people make and end overrides"
strict='"policyRef": {"name": "strict"}'
refused 'dan may not use' override x dan '{}'
refused 'requestedBy must be ana' override x ana '{"requestedBy": "ben"}'
override asked ana "{$strict}"
eventually 15 'Active: in force on 2 of 2*' phase asked
refused "can't be edited" k patch telemetryoverride asked --type=merge -p '{"spec": {"logs": "info"}}'
# Its end is there.
for verb in patch update; do
    eventually 1 'no*' k auth can-i "$verb" telemetryoverrides.hitari.dev --subresource=status --as=ana
done
before=$(written shop '.level == "DEBUG"')
order 41 1
sleep 1
[ "$(written shop '.level == "DEBUG"')" -gt "$before" ] || fail "nothing was added"
eventually 1 0 written shop '.fields.card != null'
refused 'dan may not use' k delete telemetryoverride asked --as=dan
ends() { k patch telemetryoverride "$1" --as="$2" --type=merge -p "{\"spec\": $3}"; }
refused 'dan may not use' ends asked dan '{"endedBy": "dan"}'
refused 'endedBy must be agent' ends asked agent '{"endedBy": "ana"}'
refused "can't be edited" ends asked agent '{"endedBy": "agent", "duration": "8h"}'
refused 'only for an override that exists' override over ana '{"endedBy": "ana"}'
# Whoever may use the policy can end the overrides of others too. A record stays.
hitari end asked --as agent
eventually 5 'Ended: ended early by agent' phase asked
eventually 1 '*asked*ended early by agent*' hitari list --ended
refused "can't be edited" ends asked agent '{"endedBy": null}'
eventually 1 'asked is over already.*' echo "$(hitari end asked --as agent | tail -1)"
before=$(written shop '.level == "DEBUG"')
sleep 5
order 41 1
sleep 1
eventually 1 "$before" written shop '.level == "DEBUG"'

step "A role without the right to patch can still end one"
override norecord ana '{}'
k patch role hitari-requester --type=json -p '[{"op": "replace", "path": "/rules/0/verbs",
    "value": ["get", "list", "watch", "create", "delete"]}]' >/dev/null
sleep 1
hitari end norecord --as ana
eventually 5 '*norecord*made_by="ana"*' ended_early norecord
k apply -f examples/policies.yaml >/dev/null

step "Any level and module"
hitari set shop --as ana --logs trace | grep 'in force on 2 of 2'
order 42 1
eventually 5 '[1-9]*' written shop '.level == "TRACE"'
eventually 1 '[1-9]*' written shop '.fields.card != null'
k delete telemetryoverrides --all >/dev/null

step "One person can't take the places of others"
for i in 1 2 3 4 5 6; do override "agent-$i" agent '{"service": "stock"}' >/dev/null; done
eventually 10 'Pending: agent has 5 overrides in force*' phase agent-6
override hers ana '{"service": "stock"}'
eventually 15 'Active: in force on 1 of 1*' phase hers
hitari end agent-1 --as agent
eventually 15 'Active: in force on 1 of 1*' phase agent-6
k delete telemetryoverrides --all >/dev/null

step "An instance that starts later takes it up, from its first record on"
hitari set shop --as ana --logs debug --for 5m >/dev/null
k rollout restart deploy/shop >/dev/null
k rollout status deploy/shop --timeout=60s | tail -1
eventually 25 2 written shop '.fields.message == "Starts"'
eventually 20 '*in force on 2 of 2 instances*' hitari list
k delete telemetryoverrides --all >/dev/null

step "The control service is away"
hitari set shop --as ana --logs debug --for 40s >/dev/null
kubectl -n hitari-system scale deploy/hitari-control --replicas=0 >/dev/null
kubectl -n hitari-system wait --for=delete pod -l app.kubernetes.io/name=hitari-control --timeout=60s
before=$(written shop "$debug")
order 42 1
eventually 5 $((before + 3)) written shop "$debug"
name=$(k get telemetryoverrides -o jsonpath='{.items[0].metadata.name}')
while [ "$(date +%s)" -le "$(date -d "$(status "$name" expiresAt)" +%s)" ]; do sleep 0.5; done
sleep 1
order 42 1
sleep 1
eventually 1 $((before + 3)) written shop "$debug"
kubectl -n hitari-system scale deploy/hitari-control --replicas=1 >/dev/null
eventually 40 'Ended: *' phase "$name"

step "A trial without the control service says that nobody counted"
sleep 20 # Then the control service has heard of all instances.
hitari set shop --as ana --logs shop::prices=debug --try >/tmp/set.$$ &
waiting=$!
eventually 15 '*Counts for 30s*' cat /tmp/set.$$
kubectl -n hitari-system scale deploy/hitari-control --replicas=0 >/dev/null
order 42 3
sleep 12
kubectl -n hitari-system scale deploy/hitari-control --replicas=1 >/dev/null
wait $waiting || fail "$(cat /tmp/set.$$)"
eventually 1 '*nobody knows, as not all of it was counted*' cat /tmp/set.$$
k delete telemetryoverrides --all >/dev/null

step "The control service can do nothing else"
account=system:serviceaccount:hitari-system:hitari-control
for what in 'get secrets' 'list pods' 'patch deployments' 'create telemetryoverrides.hitari.dev' \
    'update telemetryoverridepolicies.hitari.dev'; do
    # shellcheck disable=SC2086
    eventually 1 'no*' kubectl auth can-i $what --as=$account -A
done

step "A namespace with overrides can be deleted"
override last ana '{}'
trap - EXIT
kubectl delete namespace "$ns" --timeout=60s
printf '\nAll passed\n'
