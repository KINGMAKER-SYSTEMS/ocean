# Handoff store default-dir tests (#1865)

- worktree: factory/1865-ocean-context-unit-test-store-de-2fe5ca
- date: 2026-12-19
- time: 14:37 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-context

Added direct unit coverage for the default handoff location contract: `default_dir` maps a repo root to `<repo_root>/.ocean/handoffs`, and `write_handoff` into that directory creates the nested path, returns a file directly inside it, and `read_freshest` finds the handoff there. Extended the crates index store-tests line to name the contract.

Validation: `cargo test -p ocean-context store::` passed all 15 tests including the two new ones. Targeted rustfmt and Clippy checks on the package passed.
