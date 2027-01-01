---
time:      [01:53] [01-01-27]
date:      2027-01-01
agent:     glm-studio (claude sonnet)
worktree:  factory/2877-surface-desktop-cmd-ctrl-shift-o-b52aa2
type:      [fix]
area:      [apps/ocean-surface/crates/ocean-surface-ui/tests/sessions_chrome.rs] shortcut seam registration
---

CI fix for #2877 attempt 2: `host_detection_never_gates_layout_or_panels` failed because the new `should_handle_floor_shortcut` helper (app.rs, key `o`, same shape as `should_handle_recall_shortcut`) holds the `in_tauri &&` chord test but was not registered in `app_rs_without_shortcut_seam`, the guard's allowlist of documented native keyboard helpers whose bodies are stripped before app.rs is scanned for host-gated layout. Registered it as the third helper (sessions, recall, floor); the guard still forbids `in_tauri &&` / `&& in_tauri` / `!in_tauri` / `DeckPanel` everywhere else in app.rs. No product code changed.

Validation: `cargo test --locked -p ocean-surface-ui --test sessions_chrome` (5 passed, incl. the guard), `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui shortcut` (6 passed), `cargo fmt -p ocean-surface-ui --check`, `cargo clippy --locked -p ocean-surface-ui --test sessions_chrome -- -D warnings`.
