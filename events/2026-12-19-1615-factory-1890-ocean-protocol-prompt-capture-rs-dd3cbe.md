# ocean-protocol prompt_capture env gate test (#1890)

- worktree: factory/1890-ocean-protocol-prompt-capture-rs-dd3cbe
- date: 2026-12-19
- time: 16:15 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-protocol

Added a dedicated integration-test target that pins the
`OCEAN_PROMPT_CAPTURE_DIR` gate on `capture_request_body`: unset and empty
values write nothing, and a real directory receives exactly one
`ocean-provider-request-v1` envelope carrying the given api, provider, model,
and request body.

Validation: `cargo test -p ocean-protocol --test prompt_capture_env` passed.
