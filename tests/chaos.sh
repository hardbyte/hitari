#!/usr/bin/env bash
# Breaks the parts around a busy service while its levels change. No usual log record may be lost,
# and no override may outlive its time. It takes about 6 minutes.
#
# It needs a kind cluster of its own, with at least one worker and the images hitari:test and
# hitari-python:test: it stops the Kubernetes API and changes the firewall of the nodes.
set -euo pipefail
cd "$(dirname "$0")/.."

ns=chaos-test-$RANDOM
case $(kubectl config current-context) in
kind-*) ;;
*) echo "not a kind cluster" >&2 && exit 1 ;;
esac
work=$(mktemp -d)
api=$(kubectl get nodes -l node-role.kubernetes.io/control-plane -o jsonpath='{.items[0].metadata.name}')
nodes=$(kubectl get nodes -o jsonpath='{.items[*].metadata.name}')
me=$(kubectl auth whoami -o jsonpath='{.status.userInfo.username}')
manifest=/etc/kubernetes/manifests/kube-apiserver.yaml

k() { kubectl -n "$ns" "$@"; }
hc() { kubectl -n hitari-system "$@"; }
on() { docker exec -i "$@"; }
step() { printf '\n== %s\n' "$*"; }
fail() { echo "FAILED: $*" >&2 && exit 1; }
heal() {
    on "$api" sh -c "[ ! -e /root/api.yaml ] || mv /root/api.yaml $manifest"
    for node in $nodes; do on "$node" sh -c 'iptables-save | grep -v hitari-chaos | iptables-restore'; done
}
trap 'heal; kubectl delete namespace "$ns" --wait=false >/dev/null; rm -r "$work"' EXIT
# drop <node> <what, for iptables>
drop() {
    # shellcheck disable=SC2086
    on "$1" iptables -I FORWARD 1 -s 10.244.0.0/16 -p tcp $2 -m comment --comment hitari-chaos -j DROP
}
stop() { on "$1" sh -c "crictl stop -t 0 \$(crictl ps -q --name '^$2\$')" >/dev/null 2>&1 || true; }
control() { hc get pod -l app.kubernetes.io/name=hitari-control -o jsonpath="{.items[0].$1}"; }
override() { # override <name> <spec as JSON>
    k create -f - >/dev/null <<EOF
{"apiVersion": "hitari.dev/v1alpha1", "kind": "TelemetryOverride", "metadata": {"name": "$1"},
 "spec": $(jq -c --arg by "$me" '{requestedBy: $by, service: "shop"} + .' <<<"$2")}
EOF
}
# within <seconds> <command...>
within() {
    local start=$SECONDS seconds=$1
    shift
    until "$@"; do
        [ $((SECONDS - start)) -lt "$seconds" ] || fail "$* took longer than $seconds s"
        sleep 0.5
    done
    echo "ok: $* took $((SECONDS - start)) s"
}
last_told() { k logs "$1" --tail=500 | grep 'Changed the level' | tail -1; }
follows() { for pod in $(k get pod -l app=shop -o name); do [[ $(last_told "$pod") == *"$1"* ]] || return 1; done; }
follows_no() { for pod in $(k get pod -l app=shop -o name); do [[ $(last_told "$pod") != *"$1"* ]] || return 1; done; }

step "Install"
helm upgrade --install hitari chart -n hitari-system --create-namespace --wait --set image=hitari:test >/dev/null
kubectl create namespace "$ns" >/dev/null
k apply -f tests/cluster.yaml -f examples/policies.yaml >/dev/null
k patch telemetryoverridepolicy default --type=merge -p '{"spec": {"maxActiveEach": 50}}' >/dev/null
k wait pod --all --for=condition=Ready --timeout=60s >/dev/null

step "The connections to the Kubernetes API die without a sign"
override gone '{"logs": "debug"}'
within 20 follows gone
node=$(control spec.nodeName) ip=$(control status.podIP)
for port in $(on "$node" conntrack -L -s "$ip" 2>/dev/null | sed -nE 's/.*sport=([0-9]+) dport=443 .*/\1/p' | sort -u); do
    drop "$node" "--sport $port"
    on "$node" iptables -I FORWARD 1 -d "$ip" -p tcp --dport "$port" -m comment --comment hitari-chaos -j DROP
done
k delete telemetryoverride gone >/dev/null
override next '{"logs": "trace"}'
within 30 follows_no gone
within 15 follows next
heal
k delete telemetryoverrides --all >/dev/null

step "Containers stop and the network fails, while levels and orders come and go"
k delete pod -l app=shop --wait=false >/dev/null
sleep 3
k rollout status deploy/shop --timeout=60s | tail -1
sleep 5
k exec -i quotes -- python - 90 >"$work/orders" <<'EOF' &
import sys, threading, time
from urllib.request import Request, urlopen

done, failed, end = [], [], time.time() + float(sys.argv[1])
def order(customer):
    while time.time() < end:
        request = Request(f"http://shop:3000/orders/{customer}", headers={"x-customer-id": str(customer)})
        try:
            urlopen(request, timeout=5).read()
            done.append(1)
        except OSError:
            failed.append(1)
        time.sleep(0.02)
threads = [threading.Thread(target=order, args=(customer,)) for customer in (41, 42, 43)]
[thread.start() for thread in threads]
[thread.join() for thread in threads]
print(len(done), len(failed))
EOF
orders=$!
end=$((SECONDS + 80)) i=0
asks=('{"logs": "debug"}' '{"logs": "trace", "when": "customer.id == \"42\""}'
    '{"logs": "shop::prices=debug", "traces": "debug"}' '{"logs": "debug", "when": "customer.id in [\"41\", \"43\"]"}')
RANDOM=${SEED:-1}
while [ $SECONDS -lt $end ]; do
    i=$((i + 1))
    override "level-$i" "$(jq -c --arg for "$((5 + RANDOM % 12))s" '.duration = $for' <<<"${asks[RANDOM % 4]}")"
    if [ $i -gt 3 ] && [ $((RANDOM % 3)) = 0 ]; then
        k patch telemetryoverride "level-$((i - 2))" --type=merge -p '{"spec": {"endedBy": "'"$me"'"}}' >/dev/null 2>&1 || true
    fi
    what=$((RANDOM % 6))
    [ $what -lt 2 ] || heal
    case $what in
    0) hc delete pod -l app.kubernetes.io/name=hitari-control --wait=false >/dev/null && echo "control service moved" ;;
    1) stop "$(control spec.nodeName)" control && echo "control service stopped" ;;
    2) for node in $nodes; do drop "$node" "-m statistic --mode random --probability 0.2"; done && echo "20% of packets lost" ;;
    3) for node in $nodes; do drop "$node" "--dport 8080"; done && echo "nobody reaches the control service" ;;
    4) echo "all is well" ;;
    5) drop "${node##* }" "" && echo "a node is cut off" && sleep 6 && heal ;;
    esac
    # Once for each, as Kubernetes keeps the log of only one container that stopped.
    [ $i != 7 ] || for node in $nodes; do stop "$node" shop; done
    sleep 2
done
heal
wait $orders
read -r done failed <"$work/orders"
sleep 20
for node in $nodes; do on "$node" sh -c "cat /var/log/pods/${ns}_shop*/shop/*.log 2>/dev/null || true"; done |
    sed 's/^[^{]*//' >"$work/log"
k get telemetryoverrides -o json >"$work/overrides"
written=$(grep -c 'The order is ready' "$work/log" || true)
echo "$done orders were answered and $failed failed. $written have their usual log record."
[ "$done" -gt 500 ] || fail "too few orders to tell"
[ "$written" -ge "$done" ] || fail "usual log records are missing"
jq -r '.items[] | select(.status.phase | . != "Ended" and . != "Denied") | .metadata.name' "$work/overrides" |
    { ! grep .; } || fail "these overrides go on"
jq -Rn --slurpfile all "$work/overrides" '
    def seconds: sub("\\.[0-9]+Z$"; "Z") | fromdate;
    [$all[0].items[] | select(.status.expiresAt)
        | [(.metadata.creationTimestamp | seconds), (.status.expiresAt | seconds)]] as $times
    | [inputs | fromjson? | select(.level == "DEBUG" or .level == "TRACE") | .timestamp | seconds] as $extra
    | {extra: ($extra | length),
       late: [$extra[] | . as $at | select(any($times[]; .[0] <= $at and $at <= .[1]) | not)] | length}
    ' "$work/log" >"$work/result"
jq -r '"\(.extra) records were added, and \(.late) of them outside the time of every override."' "$work/result"
jq -e '.extra > 100 and .late == 0' "$work/result" >/dev/null || fail "an override outlived its time"
k delete telemetryoverrides --all >/dev/null

# The last, as the parts of Kubernetes itself take minutes to start again after it.
step "The Kubernetes API is down for 100 seconds, and the control service stops meanwhile"
# It can be elsewhere by now, and Kubernetes waits longer each time that it stops.
hc rollout restart deploy/hitari-control >/dev/null
hc rollout status deploy/hitari-control --timeout=60s | tail -1
override short '{"logs": "debug", "duration": "30s"}'
within 20 follows short
on "$api" mv $manifest /root/api.yaml
stop "$api" kube-apiserver
sleep 2
for node in $nodes; do stop "$node" control; done
sleep 100
heal
up() { kubectl get --raw /readyz >/dev/null 2>&1; }
within 90 up
within 20 override after '{"logs": "debug"}'
# Kubernetes takes most of this, to see that the control service is ready again.
within 90 follows after
[ "$(k get telemetryoverride short -o jsonpath='{.status.phase}')" = Ended ] || fail "it goes on"
printf '\nAll passed\n'
