# Unit-test safe_filename_component in prompt_capture.rs (#1396)

- worktree: factory/1396-ocean-protocol-prompt-capture-rs-2a7a96
- date: 2026-12-17
- time: 11:28 UTC
- agent: glm-rt (Ocean claude-code/glm-rt)
- type: test
- area: platform/ocean-os/crates/ocean-protocol
- validation: `cargo test --locked -p ocean-protocol prompt_capture::tests` — 2 passed, 0 failed

Added `safe_filename_component_keeps_safe_chars_and_replaces_the_rest` to
`prompt_capture.rs`'s test module, the first test to exercise the filename
guard that keeps provider/model names from producing path separators or
traversal in capture filenames. It pins kept characters ("gpt-5.1_mini"
unchanged), '/' and ':' replacement with dots kept
("hf.co/org/model:Q4" -> "hf.co_org_model_Q4"), traversal input
("../etc/passwd" -> ".._etc_passwd", asserted to contain no '/'), space and
backslash ("a b\c" -> "a_b_c"), exactly one '_' per non-ASCII char
("é" -> "_"), and the empty string. No production lines changed.
