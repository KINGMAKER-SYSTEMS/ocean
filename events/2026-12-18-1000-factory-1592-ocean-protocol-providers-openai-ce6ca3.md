# Unit-test glm_reasoning_effort and normalize_glm_messages (#1592)

- worktree: factory/1592-ocean-protocol-providers-openai-ce6ca3
- date: 2026-12-18
- time: 10:00 EST
- agent: ocean-claude (factory run ocean-1592-ce6ca3, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-protocol
- validation: `cargo test -p ocean-protocol --lib providers::openai` from platform/ocean-os.

Test-only additions in the openai.rs test module covering every ThinkingLevel mapping and the
normalize_glm_messages wire fixes (tool-call text blanking, empty content, image arrays,
reasoning field stripping, trailing user message, non-object entries). No production edits.
