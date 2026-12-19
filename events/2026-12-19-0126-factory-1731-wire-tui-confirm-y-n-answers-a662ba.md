# Wire TUI confirm Y/N answers to /v1/component/event (#1731)

- worktree: factory/1731-wire-tui-confirm-y-n-answers-to-a662ba
- date: 2026-12-19
- time: 01:26 UTC
- agent: ocean-grok (Ocean grok/grok-4.7-build-fast) on rt-server-1 (factory run ocean-1731-a662ba, attempt 1)
- type: feat
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo fmt -- --check` on the edited shell files passed; `cargo check --locked -p ocean-tui` passed; `cargo build --locked -p ocean-tui` passed; `cargo test --locked -p ocean-tui -- confirm_answer component_event` passed (12 passed, 0 failed).

Plain Y/N on the newest unresolved confirm card (inline or pinned) now emits `Action::ComponentConfirm` and posts `POST /v1/component/event`. The card stays in flight until `ComponentConfirmResult`: `Ok` renders `✓ Confirmed` or `✗ Declined` and stops intercepting keys; `Err`, including HTTP 500 and no bound session, surfaces a `confirm:` notice and leaves the card answerable. Duplicate Y/N while that post is in flight is ignored.
