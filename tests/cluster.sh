#!/usr/bin/env bash
# Tests live levels on the cluster of the current kubectl context, which must be a kind
# cluster with the image hitari:test. HITARI is the command line tool.
set -euo pipefail
cd "$(dirname "$0")/.."

HITARI=${HITARI:-target/release/kubectl-hitari}
ns=levels-test-$RANDOM
case $(kubectl config current-context) in
kind-*) ;;
*) echo "not a kind cluster" >&2 && exit 1 ;;
esac

k() { kubectl -n "$ns" "$@"; }
hitari() { "$HITARI" -n "$ns" "$@"; }
step() { printf '\n== %s\n' "$*"; }
fail() {
    echo "FAILED: $*" >&2
    k get levelboosts -o wide >&2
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
boost() { # boost <name> <user> <spec as JSON>
    k create --as="$2" -f - <<EOF
{"apiVersion": "hitari.dev/v1alpha1", "kind": "LevelBoost", "metadata": {"name": "$1"},
 "spec": $(jq -c --arg by "$2" '{requestedBy: $by, reason: "a test", service: "shop"} + .' <<<"$3")}
EOF
}
phase() { k get levelboost "$1" -o jsonpath='{.status.phase}: {.status.message}'; }
status() { k get levelboost "$1" -o json | jq -r ".status.$2"; }
decide() { # decide <boost> <user> <approved>
    k patch levelboost "$1" --as="$2" --subresource=status --type=merge \
        -p "{\"status\": {\"decision\": {\"approved\": $3, \"by\": \"$2\"}}}"
}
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
trap 'kubectl delete namespace "$ns" --wait=false >/dev/null' EXIT
k apply -f tests/cluster.yaml -f examples/allowances.yaml >/dev/null
k run shop-client --image=hitari:test --image-pull-policy=IfNotPresent --command -- sleep infinity >/dev/null
k rollout status deploy/shop --timeout=60s | tail -1
k wait pod --all --for=condition=Ready --timeout=60s >/dev/null
pods=$(k get pods -l app=shop -o jsonpath='{.items[*].metadata.name}')
sleep 5 # Each instance has asked.
order 41 5
eventually 1 0 written shop "$debug"

step "One customer is raised on every instance, without a restart"
start=$SECONDS
hitari up shop --as ana --target shop::prices --where customer.id=42 --for 40s --reason "a test" |
    tee /tmp/up.$$
echo "ok: took $((SECONDS - start)) s"
[ $((SECONDS - start)) -le 15 ] || fail "too slow"
grep -q 'raised on 2 of 2 instances' /tmp/up.$$ || fail "not confirmed"
order 41 10
order 42 10
# Three items in each order.
eventually 5 30 written shop "$debug"
eventually 1 30 written shop "$debug and .span[\"customer.id\"] == \"42\""
eventually 1 0 written shop '.fields.card != null'
hitari list
eventually 1 '*shop::prices customer.id=42*ana*raised on 2 of 2*a test*' hitari list
name=$(k get levelboosts -o jsonpath='{.items[0].metadata.name}')
eventually 8 30 status "$name" added
eventually 45 'Ended: its time is over' phase "$name"
order 42 5
eventually 1 30 written shop "$debug"
[ "$pods" = "$(k get pods -l app=shop -o jsonpath='{.items[*].metadata.name}')" ] ||
    fail "the shop was restarted"
eventually 1 'Nothing is raised.' hitari list

step "It says when a boost has no effect"
refused 'only shop, stock' hitari up shpo --as ana --reason typo --wait 12s
boost odd ana '{"targets": ["h2"]}'
eventually 15 'Active: raised on 2 of 2 instances, but this service never raises h2' phase odd
hitari end odd --as ana

step "Limits hold"
refused 'no more detail than debug' hitari up shop --as ana --reason x --level trace
refused 'at most 8h' hitari up shop --as ana --reason x --for 9h
refused 'more than 7 days' hitari up shop --as ana --reason x --for 100000y
refused 'does not allow to raise shop::cards' hitari up shop --as ana --reason x -t shop::cards
refused 'no LevelAllowance other here' hitari up shop --reason x --allowance other
order 42 2
eventually 1 0 written shop '.fields.card != null'

step "Only the right people ask, approve and end"
trace='"allowanceRef": {"name": "trace"}, "level": "trace"'
refused 'dan may not use' boost x dan '{}'
refused 'requestedBy must be ana' boost x ana '{"requestedBy": "ben"}'
refused 'kubectl hitari approve' hitari up shop --as ana --reason x --allowance trace --level trace --wait 4s
k delete levelboosts --all >/dev/null
boost asked ana "{$trace}"
eventually 10 'PendingApproval: *' phase asked
refused "can't be edited" k patch levelboost asked --type=merge -p '{"spec": {"level": "info"}}'
refused 'someone else' k patch levelboost asked --subresource=status --type=merge \
    --as=ana --as-group=system:masters \
    -p '{"status": {"decision": {"approved": true, "by": "ana"}}}'
refused 'dan may not approve' decide asked dan true
refused 'only the control service' k patch levelboost asked --as=ben --subresource=status \
    --type=merge -p '{"status": {"phase": "Active"}}'
refused 'decision.by must be ben' k patch levelboost asked --as=ben --subresource=status \
    --type=merge -p '{"status": {"decision": {"approved": true, "by": "ana"}}}'
hitari approve asked --as ben
eventually 15 'Active: raised on 2 of 2*' phase asked
order 41 1
eventually 5 '[1-9]*' written shop '.level == "TRACE"'
refused 'only ana or an approver' hitari end asked --as agent
hitari end asked --as ben
boost unwanted ana "{$trace}"
eventually 10 'PendingApproval: *' phase unwanted
hitari deny unwanted --as ben --reason "use debug"
eventually 10 'Denied: denied by ben: use debug' phase unwanted

step "One person can't take the places of others"
for i in 1 2 3 4 5 6; do boost "agent-$i" agent '{"service": "stock"}' >/dev/null; done
eventually 10 'Pending: agent has 5 boosts in force*' phase agent-6
boost hers ana '{"service": "stock"}'
eventually 15 'Active: raised on 1 of 1*' phase hers
hitari end agent-1 --as agent
eventually 15 'Active: raised on 1 of 1*' phase agent-6
k delete levelboosts --all >/dev/null

step "An instance that starts later takes it up, from its first record on"
hitari up shop --as ana --reason "a test" --for 5m >/dev/null
k rollout restart deploy/shop >/dev/null
k rollout status deploy/shop --timeout=60s | tail -1
eventually 25 2 written shop '.fields.message == "Starts"'
eventually 20 '*raised on 2 of 2 instances*' hitari list
k delete levelboosts --all >/dev/null

step "The control service is away"
hitari up shop --as ana --reason "a test" --for 40s >/dev/null
kubectl -n hitari-system scale deploy/hitari-control --replicas=0 >/dev/null
kubectl -n hitari-system wait --for=delete pod -l app.kubernetes.io/name=hitari-control --timeout=60s
before=$(written shop "$debug")
order 42 1
eventually 5 $((before + 3)) written shop "$debug"
name=$(k get levelboosts -o jsonpath='{.items[0].metadata.name}')
while [ "$(date +%s)" -le "$(date -d "$(status "$name" expiresAt)" +%s)" ]; do sleep 0.5; done
sleep 1
order 42 1
sleep 1
eventually 1 $((before + 3)) written shop "$debug"
kubectl -n hitari-system scale deploy/hitari-control --replicas=1 >/dev/null
eventually 40 'Ended: *' phase "$name"

step "The control service can do nothing else"
account=system:serviceaccount:hitari-system:hitari-control
for what in 'get secrets' 'list pods' 'patch deployments' 'create levelboosts.hitari.dev'; do
    # shellcheck disable=SC2086
    eventually 1 'no*' kubectl auth can-i $what --as=$account -A
done

step "A namespace with boosts can be deleted"
boost last ana '{}'
trap - EXIT
kubectl delete namespace "$ns" --timeout=60s
printf '\nAll passed\n'
