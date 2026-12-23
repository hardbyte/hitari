#!/usr/bin/env bash
# Adds the plugin to the Grafana of examples/bookapp, which must run already.
set -euo pipefail
cd "$(dirname "$0")/.."

context=${CONTEXT:-orbstack}
ns=hitari-bookapp
case $context in
orbstack | docker-desktop | kind-*) ;;
*) echo "$context is not a local cluster. Set CONTEXT to orbstack, docker-desktop or kind-..." >&2 && exit 1 ;;
esac
k() { kubectl --context "$context" -n "$ns" "$@"; }

if [ -z "${SKIP_BUILD:-}" ]; then
    case $context in
    kind-*) docker build -t hitari-grafana:dev -f Dockerfile .. ;;
    *) docker --context "${context/docker-desktop/desktop-linux}" build -t hitari-grafana:dev -f Dockerfile .. ;;
    esac
fi
case $context in kind-*) kind load docker-image hitari-grafana:dev --name "${context#kind-}" ;; esac

k create serviceaccount grafana --dry-run=client -o yaml | k apply -f -
sed "/kind: ServiceAccount/{n;s/hitari-grafana/grafana/;n;s/hitari-system/$ns/}" rbac.yaml | kubectl --context "$context" apply -f -
k apply -f namespace.yaml
k create configmap hitari-grafana --from-file=demo/apps.yaml --from-file=demo/datasources.yaml --dry-run=client -o yaml | k apply -f -
# The book app's dashboard, with a mark for each time that a level is changed.
jq '.annotations.list = [{
    name: "Levels changed", enable: true, iconColor: "blue",
    datasource: {type: "hardbyte-hitari-datasource", uid: "hitari"},
    target: {refId: "levels", service: "bookapp|backend"}
}]' ../examples/bookapp/dashboard.json |
    jq -Rs '{data: {"hitari.json": .}}' | k patch configmap dashboards --patch-file /dev/stdin
k patch deploy telemetry --patch-file demo/telemetry.patch.yaml
# The tag stays the same when the image changes.
k rollout restart deploy/telemetry
k rollout status deploy/telemetry --timeout=5m
echo "Open Grafana with examples/bookapp/run.sh show, and sign in as admin with the password admin."
