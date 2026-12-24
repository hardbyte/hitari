#!/usr/bin/env bash
# How many usual spans are lost when Grafana Alloy is slow: `opentelemetry/bench/run.sh [seconds]`.
# Alloy takes that long for each batch, or else 1 second. It needs Linux, Docker and Python.
set -euo pipefail
cd "$(dirname "$0")/../.."
cargo build -q --release -p hitari-opentelemetry --example queues
image=${ALLOY:-grafana/alloy:latest}
trap 'docker rm -f hitari-bench-{0,1,2} >/dev/null 2>&1; kill $(jobs -p) 2>/dev/null || true' EXIT
modes=(none shared apart)
sinks=()
for i in 0 1 2; do
    python3 opentelemetry/bench/slow.py $((14400 + i)) "${1:-1}" &
    sinks+=($!)
    docker run -d --name "hitari-bench-$i" --network host -e PORT=$((14300 + i)) -e BEHIND=$((14400 + i)) \
        -v "$PWD/opentelemetry/bench/collector.alloy:/config.alloy:ro" "$image" \
        run --server.http.listen-addr="127.0.0.1:$((14500 + i))" --storage.path=/tmp/alloy /config.alloy >/dev/null
done
sleep 5
services=()
for i in 0 1 2; do
    target/release/examples/queues "${modes[$i]}" $((14300 + i)) &
    services+=($!)
done
wait "${services[@]}"
sleep 2
for i in 0 1 2; do
    echo "${modes[$i]}"
    kill "${sinks[$i]}" && wait "${sinks[$i]}" || true
done
