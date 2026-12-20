#!/bin/sh
# Build deskd (release) and run the wire tests against the disposable fixture.
#   test/run.sh            functional tests
#   test/run.sh --bench    also measure and rewrite test/RESULTS.md
# Exits non-zero on any failure. Needs Screen Recording, Accessibility and
# Input Monitoring for the launching terminal; never requests Microphone or
# Speech Recognition.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
cd "$here"
swift build -c release
# Test a private copy: the system keys screen-capture identity by binary path,
# so a different build running from .build/release (a client's deskd) would
# make this run's captures hang, and vice versa.
bin=$(mktemp -d "${TMPDIR:-/tmp}/deskd-bin.XXXXXX")
trap 'rm -rf "$bin"' EXIT
cp .build/release/deskd .build/release/deskd-fixture .build/release/deskd-testpost "$bin/"
if [ "${1:-}" = "--bench" ]; then
    python3 test/deskd_test.py --bin "$bin" --bench --results test/RESULTS.md
    exit $?
fi
python3 test/deskd_test.py --bin "$bin" "$@"
