#!/usr/bin/env bash
# Runs Hītari and the demo shop on a local cluster, sends the shop some orders, and opens the
# page. The cluster is that of the current kubectl context, or of CONTEXT, such as in
# `CONTEXT=orbstack demo/local.sh`. `demo/local.sh down` removes it again.
set -euo pipefail
cd "$(dirname "$0")/.."

ns=hitari-demo
context=${CONTEXT:-$(kubectl config current-context)}
case $context in
orbstack | docker-desktop | kind-*) ;;
*) echo "$context is not a local cluster. Try: CONTEXT=orbstack demo/local.sh" >&2 && exit 1 ;;
esac
# The current context can change while this runs.
kubectl() { command kubectl --context "$context" "$@"; }
helm() { command helm --kube-context "$context" "$@"; }

if [ "${1:-}" = down ]; then
    kubectl delete namespace "$ns" --ignore-not-found
    helm uninstall hitari -n hitari-system
    exit
fi

[ -n "${SKIP_BUILD:-}" ] || docker build -t hitari:test .
case $context in kind-*) kind load docker-image hitari:test --name "${context#kind-}" ;; esac
# Helm never updates resource definitions that are there already.
kubectl apply --server-side --force-conflicts -f chart/crds
helm upgrade --install hitari chart -n hitari-system --create-namespace --wait --set image=hitari:test
# The tag stays the same when the image changes.
kubectl -n hitari-system rollout restart deploy/hitari-control
kubectl create namespace "$ns" --dry-run=client -o yaml | kubectl apply -f -
# So that they start again from the new image.
kubectl -n "$ns" delete pod --all
# The service in Python needs an image of its own, which takes long to build.
kubectl -n "$ns" apply -f tests/cluster.yaml -f examples/policies.yaml -l 'app!=quotes'
# Customers 41 to 43 each order something every few seconds.
kubectl -n "$ns" run orders --image=hitari:test --image-pull-policy=IfNotPresent --command -- bash -c '
    while sleep 0.5; do
        customer=$((41 + RANDOM % 3))
        exec 3<>/dev/tcp/shop/3000 || continue
        printf "GET /orders/$customer HTTP/1.1\r\nhost: shop\r\nx-customer-id: $customer\r\nconnection: close\r\n\r\n" >&3
        cat <&3 >/dev/null
    done'
kubectl -n "$ns" rollout status deploy/shop --timeout=120s

echo
echo "See what the shop writes with: kubectl --context $context -n $ns logs -f -l app=shop"
exec cargo run -q --release -p hitari-control --bin kubectl-hitari -- ui --context "$context" -n "$ns"
