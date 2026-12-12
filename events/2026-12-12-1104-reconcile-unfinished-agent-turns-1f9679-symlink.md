# Issue #829 — recovery follows supported bucket symlinks

- worktree: `factory/829-reconcile-unfinished-agent-turns-1f9679`
- date: 2026-12-12
- time: 11:04 EST
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol), studio, attempt 3
- type: fix
- area: ocean-agent session recovery; ocean-daemon startup regression
- validation (from `platform/ocean-os/`, Rust 1.97.0, supplied scratch directories):
  - `cargo test --locked -p ocean-agent --lib durable_turn_boot_recovery` — 3 passed.
  - `cargo test --locked -p ocean-agent --lib load_resumable` — 9 passed.
  - `cargo test --locked -p ocean-daemon --test startup_bind` — 2 passed.
  - `cargo fmt -p ocean-agent -p ocean-daemon -- --check` — passed.
  - `cargo clippy --locked -p ocean-agent --lib` — passed with existing warnings outside this fix.

Confirmed the review finding: the new symlink recovery test failed before the fix because the session remained `running`. Recovery discovery now follows directory target metadata like resumable discovery, skips missing/dangling and non-directory entries, and reports other metadata errors. The regression verifies interruption, preserved transcript/turn identity and symlink, and byte-identical second recovery. The shared-custody startup fixture now verifies a competing child cannot change a running session. Preserved current `origin/main`'s #830 code and frozen event entries rather than reversing that independently landed work; no replay, new run, or terminal event publication was added.
