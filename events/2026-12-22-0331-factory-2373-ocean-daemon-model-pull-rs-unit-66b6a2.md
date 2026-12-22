# Unit-test trained_context and modelfile_weights

- worktree: factory/2373-ocean-daemon-model-pull-rs-unit-66b6a2
- date: 2026-12-22
- time: 03:31 UTC
- agent: claude (claude sonnet), factory run ocean-2373-66b6a2
- type: test
- area: platform/ocean-os/crates/ocean-daemon/tests/model_pull/copy.rs
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon copy_tests`

Direct tests cover the context-length lookup with its fallback and the Modelfile `FROM` parsing. No source changes.
