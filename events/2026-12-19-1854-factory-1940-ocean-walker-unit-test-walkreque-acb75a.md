# Test WalkRequest per-file visitors

- worktree: factory/1940-ocean-walker-unit-test-walkreque-acb75a
- date: 2026-12-19
- time: 18:54 UTC
- agent: ocean-ec (openai-codex/gpt-6.2-sol) on erics-machine
- type: test
- area: ocean-walker (#1940)
- validation: Four tests passed with `cargo test -p ocean-walker --test for_each_file`. Targeted rustfmt and Clippy checks passed.

Both visitor methods must visit each of the three files exactly once, skip directories, and return the callback error when one file fails.
