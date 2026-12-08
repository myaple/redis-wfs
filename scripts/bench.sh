#!/usr/bin/env bash
# Load N synthetic records into a local Redis and run the HTTP benchmark suite.
#
#   scripts/bench.sh [records] [codec: json|hash] [duration-seconds] [concurrency]
#
# Requires a running Redis (REDIS_URL, default redis://127.0.0.1:6379) with enough
# memory (~1 KB per record with the example schema). The database is FLUSHED.
set -euo pipefail
cd "$(dirname "$0")/.."

RECORDS=${1:-1000000}
CODEC=${2:-json}
DURATION=${3:-10}
CONCURRENCY=${4:-32}
REDIS_URL=${REDIS_URL:-redis://127.0.0.1:6379}
OUT=${OUT:-target/bench}
mkdir -p "$OUT"

CFG="$OUT/config-$CODEC.toml"
sed "s/^codec = \"[a-z]*\"/codec = \"$CODEC\"/" config/example.toml > "$CFG"

cargo build --release --locked -p wfs-server -p wfs-bench
BIN=target/release

echo "== loading $RECORDS records ($CODEC codec)"
"$BIN/wfs-bench" load --config "$CFG" --records "$RECORDS" --flush --redis-url "$REDIS_URL" | tee "$OUT/load-$CODEC-$RECORDS.txt"

RUST_LOG=warn "$BIN/redis-wfs" --config "$CFG" --redis-url "$REDIS_URL" --bind 127.0.0.1:8080 &
SERVER=$!
trap 'kill $SERVER 2>/dev/null || true' EXIT
for _ in $(seq 50); do
  curl -sf http://127.0.0.1:8080/ready >/dev/null && break
  sleep 0.2
done

echo "== benchmarking"
"$BIN/wfs-bench" http --duration "$DURATION" --concurrency "$CONCURRENCY" --max-id "$RECORDS" \
  | tee "$OUT/http-$CODEC-$RECORDS.md"
