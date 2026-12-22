#!/usr/bin/env bash
# The real macOS backend on a real screen, with two small AppKit windows (the
# target app, and another app over part of it). It captures the screen, moves the
# pointer and types, so it runs only on a machine nobody is using: in CI, or
# where OCEAN_HANDS_E2E_THIS_MAC=1 says so. The program that runs it needs Screen
# Recording and Accessibility.
set -euo pipefail

CRATE=$(cd "$(dirname "$0")/.." && pwd)

if [ "$(uname -s)" != "Darwin" ]; then
  echo "macos-e2e.sh runs on macOS only" >&2
  exit 2
fi
if [ -z "${CI:-}" ] && [ "${OCEAN_HANDS_E2E_THIS_MAC:-}" != 1 ]; then
  echo "this test takes over the mouse and keyboard: set OCEAN_HANDS_E2E_THIS_MAC=1 on a Mac nobody is using" >&2
  exit 2
fi

SCRATCH=$(mktemp -d "${TMPDIR:-/tmp}/ocean-hands-e2e.XXXXXXXX")
PIDS=()
cleanup() {
  local result=$?
  for p in ${PIDS[@]+"${PIDS[@]}"}; do kill "$p" 2>/dev/null || true; done
  for p in ${PIDS[@]+"${PIDS[@]}"}; do wait "$p" 2>/dev/null || true; done
  if [ "$result" -eq 0 ]; then
    rm -rf -- "$SCRATCH"
  else
    printf 'test logs kept in %s\n' "$SCRATCH" >&2
  fi
}
trap cleanup EXIT

# Built first, so the windows are up only while the tests run.
cargo test --locked --manifest-path "$CRATE/Cargo.toml" --features macos --test macos_e2e --no-run
swiftc -swift-version 5 "$CRATE/tests/macos/fixture.swift" -o "$SCRATCH/hands-fixture"
cp "$SCRATCH/hands-fixture" "$SCRATCH/hands-other"

start_fixture() { # name color x y [floating]
  local status="$SCRATCH/$1.json"
  "$SCRATCH/$1" "$status" "${@:2}" >"$SCRATCH/$1.log" 2>&1 &
  PIDS+=($!)
  for _ in $(seq 200); do
    [ -s "$status" ] && return 0
    sleep 0.05
  done
  echo "fixture $1 did not start:" >&2
  cat "$SCRATCH/$1.log" >&2
  exit 1
}

# The other window floats, or a click on the target would bring that in front.
start_fixture hands-other red 300 200 floating
start_fixture hands-fixture blue 100 100
sleep 1

export OCEAN_HANDS_E2E_TARGET="$SCRATCH/hands-fixture.json"
export OCEAN_HANDS_E2E_OTHER="$SCRATCH/hands-other.json"
export OCEAN_HANDS_E2E_FIXTURE="$SCRATCH/hands-fixture"
cargo test --locked --manifest-path "$CRATE/Cargo.toml" --features macos --test macos_e2e -- --nocapture "$@"
