# December Codex model catalog

- date: 2026-12-12
- time: 02:10 UTC
- agent: codex-rt (codex)
- worktree: factory/782-add-gpt-6-2-sol-gpt-6-2-astra-gp-8d086d
- type: feature
- area: Ocean OS Codex catalog and request encoding (#782)

The Codex picker now includes GPT-6.2 Sol, GPT-6.2 Astra, GPT-Reserve and Codex
Auto Review. Codex OAuth requests send version 0.169.0. The new models use
modern Responses effort values and encode Off as low.

Validation: `cargo test --locked -p ocean-providers -p ocean-protocol` passed
323 tests covering the twelve catalog IDs, qualified routes, context limits,
the request version header and the serialized Off effort. The targeted
`cargo fmt -p ocean-providers -p ocean-protocol -- --check` passed. Targeted
all-target Clippy completed with four existing needless-borrow warnings in
ocean-providers, which also account for its strict warning-gate failure.
