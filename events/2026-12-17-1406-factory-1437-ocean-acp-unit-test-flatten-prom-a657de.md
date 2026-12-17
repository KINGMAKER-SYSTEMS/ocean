# Unit-test flatten_prompt and parse_session_id in ocean-acp (#1437)

- worktree: factory/1437-ocean-acp-unit-test-flatten-prom-a657de
- date: 2026-12-17
- time: 14:06 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-acp
- validation: `cargo test --locked -p ocean-acp flatten_prompt` (plus `cargo fmt -p ocean-acp -- --check` and `cargo clippy --locked -p ocean-acp --tests`)

Added `flatten_prompt_concatenates_text_and_placeholders_for_non_text_blocks`
(mixed Text/ResourceLink/Image/Audio/Text prompt flattens to exactly
"a\n[resource: file:///x]\n\n[image]\n\n[audio]\nb") and
`flatten_prompt_empty_prompt_yields_empty_string` to main.rs's test module,
and `parse_session_id_accepts_uuid_and_rejects_garbage` (valid UUID parses;
"not-a-uuid" errors containing "invalid session id") to daemon.rs's. No
production lines changed.
