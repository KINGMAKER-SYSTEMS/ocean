# Preserve Gemini tool-call thought signatures

- date: 2026-12-12
- time: 23:08 UTC
- agent: codex-rt (codex)
- worktree: factory/840-gemini-tool-calls-fail-the-googl-5f71fc
- type: fix
- area: Ocean OS Google provider (#840)

The Google SSE collector keeps each function call's opaque thought signature on
the corresponding assistant tool-call block. The request encoder places it back
on that function call's Gemini part and omits the field for unsigned calls.

The two-tool SSE fixture verifies the next request body carries both signatures
unchanged. The unsigned regression verifies the previous wire shape. All 35
Google provider tests passed with
`cargo test --locked -j 2 -p ocean-protocol --lib providers::google::tests`.
Protocol Clippy, formatting, and the runtime, agent, and daemon compilation
checks passed. The live Hydrogen turn is a separate operations check.
