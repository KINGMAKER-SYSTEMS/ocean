# Generalize ocean-tui confirm answer transport to ComponentAnswer

- worktree: factory/2362-generalize-ocean-tui-confirm-ans-12cac0
- date: 2026-12-23
- time: 12:00 UTC
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5)
- type: refactor
- area: ocean-os ocean-tui shell action, client, app, chat (#2362, part of #2352)
- validation: `cargo fmt --check -p ocean-tui`; `cargo test --locked -p ocean-tui --bin ocean-tui confirm_`; `cargo test --locked -p ocean-tui --bin ocean-tui component_event`; `cargo check --locked -p ocean-tui`.

Confirm-only answer transport, dispatch, and mount/in-flight/settle tracking now run through `ComponentAnswer` (`Action::ComponentAnswer`, `Action::ComponentAnswerResult`, `DaemonClient::post_component_answer`, `ChatComponent::submit_answer`/`settle_answer`). Runtime behavior is unchanged and only `Confirm` exists, so later PRs can add `choice` cards on the same machinery.
