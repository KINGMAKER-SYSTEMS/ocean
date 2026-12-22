# Unit-test Antigravity prompt-trimming helpers directly

- worktree: factory/2476-ocean-protocol-providers-native-6da64b
- date: 2026-12-22
- time: 20:00 UTC
- agent: claude (claude sonnet)
- type: test
- area: ocean-os ocean-protocol src/providers/native_cli.rs (#2476)
- validation: `cd platform/ocean-os && cargo test --locked -p ocean-protocol providers::native_cli::tests` (39 passed)

Adds test-only coverage in the existing `#[cfg(test)] mod tests` for `tool_call_ids`, `tool_result_id`, `shortened_tool_result` (small/non-result passthrough, 8_000-byte threshold, multibyte 2_000-char head plus note, kept `tool_call_id`) and `removed_note` singular/plural wording. No production code changed.
