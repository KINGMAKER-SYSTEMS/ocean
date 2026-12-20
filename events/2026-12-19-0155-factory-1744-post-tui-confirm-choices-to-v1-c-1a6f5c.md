# Post TUI confirm choices to /v1/component/event (#1744)

- worktree: factory/1744-post-tui-confirm-choices-to-v1-c-1a6f5c
- date: 2026-12-19
- time: 01:55 UTC
- agent: ocean-grok (Ocean grok/grok-4.7-build-fast) on studio (factory run ocean-1744-1a6f5c, attempt 1)
- type: feat
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo check --locked -p ocean-tui` passed (3 dead_code warnings on the non-test build: `ComponentConfirm` is not emitted until the key-handler follow-up, `ComponentConfirmResult` fields are read by tests, and `confirm_component_event_body` is the test contract helper); `cargo test --locked -p ocean-tui confirm_dispatch` passed (3 passed, 0 failed).

`App::dispatch` posts `Action::ComponentConfirm` through `DaemonClient::post_confirm_event` and reports `Action::ComponentConfirmResult`. A missing session sets the `confirm: no bound session` notice. `chat.rs` is unchanged.
