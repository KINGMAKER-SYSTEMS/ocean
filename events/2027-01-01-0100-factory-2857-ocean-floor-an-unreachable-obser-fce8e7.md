---
time:      [01:00] [01-01-27]
date:      2027-01-01
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2857-ocean-floor-an-unreachable-obser-fce8e7
type:      [fix]
area:      [apps/ocean-surface/crates/ocean-surface-ui/src/observatory] unreachable-observatory error card
---

While `IntegrityState::Disconnected`, Ocean Floor now shows only the contract §7.3 card ("Unable to connect to Ocean Observatory.", the `last_error` details with the HTTP status when known, and Retry) in place of the attention shelf, execution list or scene, and replay controls. A pure `floor_body(IntegrityState)` in the new `observatory/floor_body.rs` picks the body; every other state, including Unsupported, keeps the normal view. New `styles/observatory-connection.css` is linked in `index.html`, `extension/sidepanel.html`, the extension inventory test and the `build-extension.sh` comment.

Validation: `cargo test --locked -p ocean-surface-ui --bins observatory::floor_body` (9 passed), `cargo fmt -p ocean-surface-ui`.
