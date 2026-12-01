#!/bin/sh
# Component rehearsal only: no daemon, tailnet peer, remote push or installed binary is touched.
set -eu
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cd "$script_dir/.."
printf '%s\n' 'Fake-peer replication: response loss and ordered import'
cargo test -p ocean-daemon room_replication::sync_tests::response_loss_retries_without_duplicate_and_replica_imports_ordered_log -- --exact
printf '%s\n' 'Fake-peer factory placement and uncertain response'
cargo test -p ocean-factory dispatch::tests::
printf '%s\n' 'CI gate and disposable Git compare-and-swap'
cargo test -p ocean-factory github_merge::tests::
printf '%s\n' 'Component rehearsal complete. This is not a two-daemon acceptance run.'
