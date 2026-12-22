# Document soak faults, add long-mode soak command

- worktree: factory/2221-document-soak-faults-add-long-mo-96135e
- date: 2026-12-22
- time: 15:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: docs
- area: ocean-os ocean-daemon soak (#2221, part of #2199)
- validation: `cargo test -p ocean-daemon --test soak_faults`; `cargo xtask docs-check`.

Added `platform/ocean-os/docs/RELIABILITY_SOAK.md` (the four faults, how each is injected, resumed/escalated/silent-stall rules, short and long commands, CI note) and linked it from the docs README, `crates/AGENTS.md` and the ocean-os verification section. Added an `#[ignore]`d `long_soak` test that reuses the short schedule; the short run now injects all four real faults. The 8-hour Mac Studio run with real local models needs a person with live hardware access; no real-model result is claimed.
