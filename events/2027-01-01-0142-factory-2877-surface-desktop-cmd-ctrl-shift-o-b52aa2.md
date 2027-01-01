---
time:      [01:42] [01-01-27]
date:      2027-01-01
agent:     glm-rt (claude sonnet)
worktree:  factory/2877-surface-desktop-cmd-ctrl-shift-o-b52aa2
type:      [fix]
area:      [apps/ocean-surface/crates/ocean-surface-ui/src/app.rs] floor shortcut wiring
---

On the Tauri desktop, Cmd/Ctrl+Shift+O now opens Ocean Floor (reducer contract §11, `platform/ocean-os/docs/specs/2026-07-17-observatory-surface-reducer-contract.md`). The window keydown listener that already owns Cmd/Ctrl+P (sessions) and Cmd/Ctrl+Shift+F (recall) gained a third branch: a pure `should_handle_floor_shortcut(in_tauri, command, shift, alt, key)` (same shape as `should_handle_recall_shortcut`, key `o`) composed with the Feature::Floor offer gate in `should_open_floor_on_shortcut`, so the press prevent_defaults and sets `show_floor` only when `device.offers(Feature::Floor)` — the same gate as the `open-ocean-floor` palette command. In the browser/PWA the key is left to the browser.

Validation: `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui shortcut` (6 passed, incl. the two new tests), `cargo fmt -p ocean-surface-ui`, `cargo clippy --locked -p ocean-surface-ui --bins -- -D warnings`.
