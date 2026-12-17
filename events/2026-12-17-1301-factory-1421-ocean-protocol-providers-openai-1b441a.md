# Unit-test openai_reasoning_effort, deepseek_reasoning_effort and openai_chat_model_reasons in ocean-protocol providers/openai.rs (#1421)

- worktree: factory/1421-ocean-protocol-providers-openai-1b441a
- date: 2026-12-17
- time: 13:01 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-protocol
- validation: `cargo test --locked -p ocean-protocol --lib openai` (76 passed, includes the three new tests)

Added three table tests to the existing `#[cfg(test)]` module in
`src/providers/openai.rs`: `openai_reasoning_effort_maps_every_thinking_level`
(all seven `ThinkingLevel` variants; Xhigh/Max fold into "high", Off -> None),
`deepseek_reasoning_effort_maps_every_thinking_level` (Minimal..High -> "high",
Xhigh/Max -> "max", Off -> None), and
`openai_chat_model_reasons_detects_reasoning_families` (true for o1, o3,
o4-mini, gpt-5, gpt-5.1, gpt-6; false for omni, o, gpt-4o, gpt-4.1, "").
No production lines changed.
