# Prune expired provider refusal scopes

- date: 2026-12-13
- time: 02:49 EST
- worktree: factory/928-land-the-prerequisite-896-needs-dc5b66
- agent: codex (codex) on studio
- type: fix
- area: platform/ocean-os (ocean-providers)

Provider refusal publications now remove expired provider-wide and model
entries, including credential accounts left empty by pruning. This ports only
the expiry-pruning prerequisite from the earlier #884 implementation.

Validation: `cargo test --locked -p ocean-providers --lib
publishing_prunes_expired_entries_and_empty_accounts` and
`rustfmt --edition 2021 --check crates/ocean-providers/src/refusals.rs`.
