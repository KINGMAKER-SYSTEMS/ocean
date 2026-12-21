# Unit-test native_cli_executable against process PATH/HOME

- worktree: factory/2137-ocean-providers-unit-test-native-abc84e
- date: 2026-12-20
- time: 16:00 EST
- agent: ocean-claude
- type: test
- area: ocean-providers (#2137)
- validation: `rustfmt --check` and `cargo test --locked -p ocean-providers --test native_cli_executable` (see summary).

New `tests/native_cli_executable.rs` (unix-only, own process) calls `native_cli_executable` directly: PATH hit, PATH-before-HOME order, `$HOME/.local/bin` fallback, non-executable file and CLI-less provider return None. No production change.
