# Isolate hosted session model pin selection fixture (#695)

- date: 2026-12-11
- time: 05:52 UTC
- worktree: factory/695-fix-hosted-model-pin-selection-t-3d00d4
- agent: codex-rt (codex)
- type: fix
- area: platform/ocean-os/crates/ocean-daemon test fixtures

The clean Ubuntu runner reproduced the failure after a successful hosted
PATCH: session-config RPC returns its configuration projection, not an
`ok: true` envelope. Check the actual response and revision, retain both
hosted pin variants, and prove refusal leaves the hosted pin unchanged before
pinning the served local model. Clear inherited provider/discovery inputs,
use disposable auth paths, and bypass proxies for the loopback stub.
No production selection change, hosted inference, or real credential use.

## Validation

From `platform/ocean-os` on rt-server-1 (Ubuntu, Rust 1.97.0):

- `cargo test --locked -p ocean-daemon tests::session_config_http_keeps_a_hosted_bare_id_selectable_beside_a_local_pin`: original failed on the absent `ok` field; revised fixture passed (1 test).
- Same exact test in the built test executable with deliberately invalid
  ambient provider, loopback endpoint/catalog and proxy settings: passed.
- `cargo fmt -p ocean-daemon -- --check`: passed.
- `cargo clippy --locked -p ocean-daemon --tests`: passed with unrelated existing warnings.

When #682 workflow changes are authorized, remove exactly
`tests::session_config_http_keeps_a_hosted_bare_id_selectable_beside_a_local_pin`
from its skip list and verify on GitHub-hosted Ubuntu. No workflow edits here.
