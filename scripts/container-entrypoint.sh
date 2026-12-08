#!/bin/sh
# Entrypoint of the full image.
#   serve [args]   run the server (default)
#   rebuild        rebuild from /src offline, run the unit tests, install the binaries
#   bench [args]   run wfs-bench
#   <anything>     exec it
set -e
cmd=${1:-serve}
[ $# -gt 0 ] && shift
case "$cmd" in
  serve)
    exec /usr/local/bin/redis-wfs "$@"
    ;;
  rebuild)
    cd /src
    cargo build --release --offline --locked -p wfs-server -p wfs-bench
    cargo test --release --offline --locked --workspace
    install -m 0755 target/release/redis-wfs target/release/wfs-bench /usr/local/bin/
    echo "rebuilt offline: $(/usr/local/bin/redis-wfs --version)"
    ;;
  bench)
    exec /usr/local/bin/wfs-bench "$@"
    ;;
  *)
    exec "$cmd" "$@"
    ;;
esac
