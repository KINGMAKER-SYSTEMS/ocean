#!/bin/sh
# Test executable only: no installed binaries, tailnet, providers or services.
set -eu
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cd "$script_dir/.."
# Keep compilation modest on the shared mini; override explicitly if appropriate.
CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2}
export CARGO_BUILD_JOBS
case "${1-}" in
    "") test_name=run; ignored= ;;
    --probe-peer) test_name=probe_peer; ignored=--ignored ;;
    *) echo "usage: $0 [--probe-peer]" >&2; exit 2 ;;
esac
[ "$#" -le 1 ] || { echo "too many arguments" >&2; exit 2; }
cargo test --locked -p ocean-daemon --bin ocean-daemon "two_daemon_acceptance::$test_name" -- --exact --nocapture --test-threads=1 $ignored
