---
worktree: factory/2306-ocean-tui-add-steers-sent-by-oth-97dec5
time: 16:00
date: 2026-12-21
agent: ocean-api
type: feature
area: platform/ocean-os/crates/ocean-tui
validation: cargo test -p ocean-tui steering; cargo test -p ocean-tui chat; cargo build -p ocean-tui --release
---

ocean-tui: a `SteeringDelivered` event for a steer id with no row (sent by another client) now adds a delivered steer row to the transcript. A bounded shown-id set keeps replays from adding it twice and is cleared with the session steer state. `apply_steer_result` no longer pushes a second row when the event arrived first. Refs #2306, part of #2226.
