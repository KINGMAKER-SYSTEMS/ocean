# Unit-test text tool-call scanners directly

- worktree: factory/2472-ocean-protocol-text-tool-calls-r-0471bc
- date: 2026-12-22
- time: 0919 UTC
- agent: claude (claude sonnet)
- type: test
- area: ocean-os ocean-protocol providers/text_tool_calls.rs (#2472)
- validation: `cargo test --locked -p ocean-protocol --lib text_tool_calls::tests` (9 passed)

Adds unit tests that call `next_hermes`, `next_llama`, `next_mistral` and `named_call` directly, pinning their returned offsets (block start, block end, end just past the opening tag for broken blocks) and the argument normalisation. No production code changed.
