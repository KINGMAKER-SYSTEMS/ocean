# Keep Antigravity prompts under the agy truncation limit

- worktree: factory/2227-antigravity-turns-lose-the-newes-94bc59
- date: 2026-12-21
- time: 02:47 EST
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: fix
- area: ocean-protocol native CLI delegation (#2227)
- validation: `cargo test --locked -p ocean-protocol --lib native_cli` (34 passed) and `cargo fmt -p ocean-protocol -- --check`.

`agy` replaces the tail of a stream-json user message with `<truncated N bytes>` near 200,000 characters, so a long chat lost the newest turn, which sits at the end of the serialized conversation. `providers/native_cli.rs` adds `antigravity_prompt`: for `antigravity` only, the prompt stays under `ANTIGRAVITY_PROMPT_LIMIT` (150,000 UTF-8 bytes). The system prompt, the instruction and everything from the newest user message on are never cut. Older tool results over 8,000 bytes are shortened to their first 2,000 characters first, then the oldest messages are dropped together with the results of their tool calls, and a user-role note marks the removal. A call whose result follows the newest message stays. A prompt that still does not fit returns an error instead of a cut prompt. The provider has no user notice path, so trimming is logged. Grok and Cursor prompts are unchanged. `ocean-protocol/AGENTS.md` records the contract.
