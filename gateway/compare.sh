#!/bin/bash
# Compares the engines under the same load: ./compare.sh <small|arrow> <traces per second>
# Each trace has 10 spans and 3 log records, of which LOGS percent are kept, 100 by
# default. Halfway through, a policy is added that reaches back.
set -euo pipefail
cd "$(dirname "$0")"
work=$(mktemp -d)
trap 'code=$?; [ $code = 0 ] || cat "$work/log"; kill $(jobs -p) 2>/dev/null; wait; rm -rf "$work"; exit $code' EXIT
export FORWARD_TO=http://127.0.0.1:4319 POLICY_FILE=$work/policies.json RUST_LOG=warn NO_PROXY=127.0.0.1,localhost
if [ "$1" = arrow ]; then
  sed 's/backend:4317/127.0.0.1:4319/' config/arrow-engine.yaml > "$work/config.yaml"
  ../target/release/arrow-engine "$work/config.yaml" > "$work/log" 2>&1 &
else
  ../target/release/hitari-engine > "$work/log" 2>&1 &
fi
engine=$!
version() {
  curl -sf --retry 5 --retry-connrefused -X PUT localhost:8080/version -o /dev/null \
    -H 'content-type: application/json' -d "{\"version\":$1,\"set\":{\"baseline\":{\"traces\":5,\"logs\":${LOGS:-100}},\"policies\":{$2}}}"
}
errors='"errors":{"owner":"compare","match":{"error":true},"samplingPercentage":100}'
customer='"customer":{"owner":"compare","match":{"attributes":{"customer.id":"42"}},"samplingPercentage":100}'
version 1 "$errors"
SECONDS=0
env TRACES_PER_SECOND="$2" SECONDS=30 ../target/release/load > "$work/result" &
load=$!
sleep 15
version 2 "$errors,$customer"
curl -s -X POST localhost:8080/look-back -w ' in %{time_total}s\n'
sleep 13
ps -o comm=,rss= -p $engine | awk '{printf "%s resident %d MiB\n", $1, $2/1024}'
awk -v hz="$(getconf CLK_TCK)" -v s=$SECONDS '{printf "%.2f cores\n", ($14+$15)/hz/s}' /proc/$engine/stat
wait $load
cat "$work/result"
