# A turn that a crash cut off is told however long it ran

- worktree: feat/hooks-that-tell-you
- date: 2026-12-24
- time: 19:55 UTC
- agent: claude (opus 5.6)
- type: review
- area: ocean-os ocean-hooks ocean-agent docs
- validation: `cargo test --locked -p ocean-hooks`; `cargo test --locked -p ocean-agent --lib turn_hooks`; `cargo test --locked -p ocean-daemon --test turn_hooks`; `cargo clippy --locked -p ocean-hooks --all-targets -- -D warnings`; `cargo clippy --locked -p ocean-agent -- -D warnings`; `cargo xtask docs-check` (Linux). Both tests fail without the fix

A running turn is saved when it is accepted and after each completed round, so after a crash its known length leaves out the round that was running. For a delegated turn or a long first command that is close to zero, and `min_secs = 60` of `tell-me` kept the alert back. The length of an interrupted turn is only a lower bound, so `min_secs` no longer leaves such a turn out.
