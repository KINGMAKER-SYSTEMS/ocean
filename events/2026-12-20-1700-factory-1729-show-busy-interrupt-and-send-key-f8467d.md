# Show busy interrupt-and-send key hint in ocean-tui chat footer

- worktree: factory/1729-show-busy-interrupt-and-send-key-f8467d
- date: 2026-12-20
- time: 17:00 EST
- agent: ocean-api
- type: feature
- area: ocean-tui chat footer (#1729)
- validation: `cargo test -p ocean-tui footer` (see summary).

The busy-only chat panel footer hint now lists `ctrl+enter interrupt & send · esc stop` alongside steer/queue. Idle and scrolled-idle footers stay blank. Tests in `chat.rs` cover busy, idle and busy-cleared renders; `AGENTS.md` notes the hint.
