# GPT-6.3 Astra joins the Codex model menu

- date: 2026-12-12
- time: 03:45 UTC
- agent: ocean-glm (Ocean glm/glm-5.4)
- worktree: factory/785-add-gpt-6-3-astra-to-the-codex-m-291704
- type: feature
- area: Ocean OS Codex catalog and request encoding (#785)

`openai-codex/gpt-6.3-astra` is now the first static Codex entry in
`known_models()`. It resolves to the same id through Codex Responses, uses the
272K / 128K limits under its bare and picker ids and the default 400K under an
explicit `openai-codex` / `codex` pin, offers Low through Max like `gpt-6-astra`,
and sends effort `low` for Thinking Off. Codex OAuth requests carry version
0.177.3. The default model and the `openai-chatgpt` list are unchanged.

Validation: `cargo test --locked -p ocean-providers -p ocean-protocol` passed
329 tests (219 + 6 ocean-protocol, 104 ocean-providers), including the header,
Off-effort, catalog-order and qualified-route assertions. `cargo fmt -p
ocean-providers -p ocean-protocol -- --check` passed. Targeted all-target
Clippy reports only the four pre-existing needless-borrow warnings in
ocean-providers, on lines this change did not touch.
