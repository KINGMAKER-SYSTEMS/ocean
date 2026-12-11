# Isolate model-catalog fixtures (#740)

- date: 2026-12-11
- time: 14:14 UTC
- agent: codex-rt (codex)
- worktree: factory/740-fix-red-checks-on-main-build-bui-4746fd
- type: test repair
- area: ocean-daemon model catalog
- evidence: Main run 48751341236, job 149867667450, passed the build and TUI tests;
  its sole daemon failure was `model_catalog_lists_discovered_tool_models_and_round_trips_selection`
  (empty discovered legacy IDs instead of the two fixture models).
- change: Run the round-trip and unavailable-endpoint fixtures in isolated test
  processes with clean provider environments, disposable auth/home paths, and
  independent discovery caches, including negative entries. Assert the live
  fixture is actually queried. No runtime policy, workflow, or skip changes.
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon tests::model_catalog_`
  passed all six tests. The exact failing test also passed with synthetic ambient
  provider and endpoint overrides. `cargo clippy --locked -p ocean-daemon --bin
  ocean-daemon --tests --no-deps` passed with existing warnings; scoped rustfmt
  and `git diff --check` passed. Hosted checks remain for the PR.
