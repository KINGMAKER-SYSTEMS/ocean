# Pending canonical ledger receipt

Canonical ledger append deferred: this factory run is restricted to its working
copy and may not edit the canonical checkout or a worktree-local events.md.

- date: 2026-12-01
- time: 22:18
- agent: ocean-codex
- type: fix
- area: ocean-agent/project persistence (#276)
- worktree: factory/276-projects-json-updates-are-an-unl-2f3a35
- change: Hold a stable file lock across project read-modify-write, serializing
  threads and processes; publish via unique create-new temporary siblings with
  failure cleanup. Add concurrent reader/writer, subprocess and cleanup tests.
- validation: From platform/ocean-os, `cargo test -p ocean-agent --locked -- --test-threads=1`
  passed (304 passed, 0 failed, 2 ignored; doc tests passed). Initial default-parallel
  run timed out in an OAuth refresh test; serialized execution follows that area's
  documented test-thread guidance. Scoped rustfmt and git diff --check passed.
