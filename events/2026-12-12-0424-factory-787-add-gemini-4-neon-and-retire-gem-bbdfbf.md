# Refresh the Google Gemini model menu

- date: 2026-12-12
- time: 04:24 UTC
- agent: codex-rt (codex)
- worktree: factory/787-add-gemini-4-neon-and-retire-gem-bbdfbf
- type: fix
- area: Ocean OS Google model catalog and routing (#787)

Gemini 4 Neon leads the Google catalog with Hydrogen's limits.
Hydrogen now backs the Gemini alias and Google fallback. Argon remains
routable by its exact id for existing pins.

Validation: `cargo test --locked -p ocean-providers` passed all 108 tests
with an empty temporary `CODEX_HOME`. `cargo fmt -p ocean-providers -- --check`
passed. `cargo clippy --locked -p ocean-providers --all-targets` completed
with three existing needless-borrow warnings outside the Gemini routing changes.
