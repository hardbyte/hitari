#!/usr/bin/env bash
# Runs hardbyte/rust-telemetry-example with Hītari on a local cluster. See the README beside this.
set -euo pipefail
cd "$(dirname "$0")/../.."

# Always named, so that switching contexts meanwhile can't point this at another cluster.
context=${CONTEXT:-orbstack}
ns=hitari-bookapp
example=${EXAMPLE:-https://github.com/hardbyte/rust-telemetry-example}
revision=a83ca13e57d6c057cd86a1467525528c17377181
here=examples/bookapp
source=target/bookapp
grafana=${GRAFANA_PORT:-3300}

case $context in
orbstack | docker-desktop | kind-*) ;;
*) echo "$context is not a local cluster. Set CONTEXT to orbstack, docker-desktop or kind-..." >&2 && exit 1 ;;
esac
k() { kubectl --context "$context" -n "$ns" "$@"; }
chart() { helm --kube-context "$context" -n hitari-system "$@"; }
hitari() { cargo run -q --release -p hitari-control --bin kubectl-hitari -- --context "$context" -n "$ns" "$@"; }
# OrbStack and Docker Desktop run the images of their own Docker. Kind copies them.
images() {
    case $context in
    kind-*) docker "$@" ;;
    *) docker --context "${context/docker-desktop/desktop-linux}" "$@" ;;
    esac
}

build() {
    if [ ! -d "$source" ]; then
        git clone -q "$example" "$source"
    fi
    git -C "$source" checkout -q --force --detach "$revision"
    # So that nothing stays from another version of this script.
    git -C "$source" clean -qfd
    git -C "$source" apply "$PWD/$here/bookapp.patch"
    # The app is built with the library of this checkout.
    mkdir "$source/hitari"
    cp -R core tracing "$source/hitari"
    cp "$here/dashboard.json" "$source/telemetry-config/dashboards/hitari.json"
    [ -z "${SKIP_BUILD:-}" ] || return 0
    images build -t hitari:dev .
    images build -t hitari-bookapp:dev --target bookapp "$source"
}

up() {
    build
    case $context in kind-*) kind load docker-image hitari:dev hitari-bookapp:dev --name "${context#kind-}" ;; esac
    # Helm never updates resource definitions that are there already.
    k apply --server-side --force-conflicts -f chart/crds
    chart upgrade --install hitari chart --create-namespace --wait --set image=hitari:dev
    k create namespace "$ns" --dry-run=client -o yaml | k apply -f -
    k create configmap telemetry-config --from-file="$source/telemetry-config" --dry-run=client -o yaml | k apply -f -
    k create configmap dashboards --from-file="$source/telemetry-config/dashboards" --dry-run=client -o yaml |
        k apply --server-side --force-conflicts -f -
    k apply -f examples/policies.yaml -f "$here/stack.yaml"
    # The tags stay the same when the images change.
    kubectl --context "$context" -n hitari-system rollout restart deploy/hitari-control
    k rollout restart deploy/bookapp deploy/backend deploy/readers
    # The first time, this also downloads Postgres, Kafka and Grafana.
    for service in db kafka telemetry bookapp backend readers; do
        k rollout status "deploy/$service" --timeout=10m
    done
}

# forward <local port>:<port>...: reaches the telemetry stack from this machine
forward() {
    # Not the function, or only its shell would be stopped.
    kubectl --context "$context" -n "$ns" port-forward deploy/telemetry "$@" >/dev/null &
    forwarded=$!
    trap 'kill "$forwarded" 2>/dev/null || true' EXIT
    sleep 2
    kill -0 "$forwarded" 2>/dev/null || exit 1
}

show() {
    forward "$grafana:3000"
    echo
    echo "Grafana: http://localhost:$grafana/d/hitari"
    echo "Hītari:"
    hitari ui
}

# Sets levels, and looks for it in Loki and Tempo.
check() {
    local loki=3410 tempo=3420 since
    fail() { echo "FAILED: $*" >&2 && exit 1; }
    # The Collector sends every 10 seconds, and Tempo takes longer to find what is new.
    eventually() {
        local end=$((SECONDS + 60))
        until "$@"; do [ $SECONDS -lt $end ] || return 1; sleep 2; done
    }
    # lines <service>: the trace and span of each debug line that it has sent since $since
    lines() {
        curl -sSfG "localhost:$loki/loki/api/v1/query_range" --data-urlencode "start=$since" \
            --data-urlencode "query={service_name=\"$1\"} | severity_text=~\"DEBUG|TRACE\"" |
            jq -r '.data.result[].stream | "\(.trace_id) \(.span_id)"'
    }
    has_lines() { [ -n "$(lines "$1")" ]; }
    # book_of <trace> <span>: which book that span of the backend reads
    book_of() {
        # Tempo gives the ids of spans in base64.
        local span
        span=$(printf '%b' "$(sed 's/../\\x&/g' <<<"$2")" | base64)
        curl -sSf -H 'accept: application/json' "localhost:$tempo/api/traces/$1" |
            jq -r --arg span "$span" '.batches[].scopeSpans[].spans[] | select(.spanId == $span)
                | .attributes[] | select(.key == "book.id") | .value | .stringValue // .intValue'
    }
    is_of_book_3() { [ "$(book_of "$@" 2>/dev/null)" = 3 ]; }
    has_database_span() {
        curl -sSfG "localhost:$tempo/api/search" --data-urlencode "start=$since" \
            --data-urlencode "end=$(date +%s)" \
            --data-urlencode 'q={resource.service.name="bookapp" && name="get_all_books_from_db"}' |
            jq -e '.traces | length > 0' >/dev/null
    }
    forward "$loki:3100" "$tempo:3200"
    [[ $(hitari list) == 'No overrides are in force.'* ]] || fail "end the overrides first"

    since=$(date +%s)
    sleep 15
    if has_lines backend || has_lines bookapp; then fail "there is detail before any override"; fi
    echo "ok: no detail without an override"

    hitari set backend --logs sqlx=debug --when 'id == 3' --for 30s --watch 0s
    hitari set bookapp --traces bookapp_dal=debug --for 30s --watch 0s
    eventually has_lines backend || fail "no SQL in Loki"
    while read -r trace span; do
        eventually is_of_book_3 "$trace" "$span" || fail "span $span of trace $trace doesn't read book 3"
    done <<<"$(lines backend)"
    echo "ok: SQL in Loki, all of it from spans in Tempo that read book 3"
    eventually has_database_span || fail "no span of the database layer in Tempo"
    echo "ok: Tempo has spans of the database layer that are usually off"

    while [[ $(hitari list) != 'No overrides are in force.'* ]]; do sleep 1; done
    since=$(date +%s)
    sleep 15
    if has_lines backend || has_lines bookapp; then fail "there is detail after the end"; fi
    echo "ok: no detail after the end"
}

case ${1:-} in
up) up ;;
'') up && show ;;
show) show ;;
check) check ;;
hitari) shift && hitari "$@" ;;
down)
    k delete namespace "$ns" --ignore-not-found
    chart uninstall hitari --ignore-not-found
    ;;
*) echo "usage: $0 [up | show | check | hitari ... | down]" >&2 && exit 2 ;;
esac
