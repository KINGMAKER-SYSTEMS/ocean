# Send images to local models that say they can see

- worktree: local-model-vision
- date: 2026-12-22
- time: 15:00 UTC
- agent: Claude Opus 5.6 (Claude Code)
- type: fix
- area: ocean-os ocean-protocol local_context and OpenAI encoder, ocean-agent turn setup, ocean-runtime local trim, ops README
- validation: `cargo fmt --check`; `cargo test --locked -p ocean-protocol -p ocean-agent -p ocean-runtime` (1,630 passed, 0 failed, 3 ignored; test binaries run side by side); `cargo clippy --locked` on the same crates with `-D warnings` clean. With `--all-targets`, clippy lists 7 older sites in ocean-agent test code and none on changed lines. A live Ollama server listed `vision` in `/api/show`; no live turn with an image was completed.

Ollama and mesh models were always marked as having no image input, so every screenshot was dropped. The per-turn read of `/api/show` that finds the context window now also takes `vision` from the `capabilities` list. A route with an `OCEAN_LOCAL_CONTEXT_WINDOWS` entry, which skipped that read, now makes it once a turn (750 ms at most). A model gets images only when its backend reports that; llama.cpp, `openai-compatible`, older servers and backends that do not answer stay text-only. The note left in place of a dropped screenshot now tells the model not to take another one and to use a text tool, because an agent had repeated `browser_screenshot` until its step limit.

Local routes now count an image at about what it costs the model (1,500 to 4,096 tokens by file size) instead of its base64 length, so one screenshot no longer pushes the rest of the turn out of a small window. Compaction between turns (`compact_history` in ocean-agent) still counts base64 on every provider.
