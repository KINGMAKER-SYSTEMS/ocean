# Repair daemon Room owner authority fixtures (#692)

- date: 2026-12-11
- time: 05:59 UTC
- worktree: factory/692-repair-owner-authority-setup-in-8a2ad7
- agent: codex-rt (codex)
- type: fix
- area: ocean-daemon Room fixtures

Bootstrap the test Agent and its owner attribution before granting outbound
capabilities, and explicitly declare the requested capabilities. Seed matching
daemon Human identities for the memory and HTTP bootstrap fixtures. Ensure the
memory callback fixture advertises both memory verbs without dynamic discovery
intercepting the calls. Preserve production gates and refusal assertions:
compare the non-member transcript with its join-marker baseline, count the
first successful post toward the cap, and check the empty device-grant
projection after registry removal. All test HTTP endpoints are disposable
loopback fixtures.

## Validation

On hosted Ubuntu (rt-server-2), from `platform/ocean-os`, with the locked
dependency graph and factory-local Cargo cache, each command passed one test
individually:

- `cargo test --locked -p ocean-daemon room_tools::tests::file_issue_posts_to_agentsworld_and_is_logged_when_granted`
- `cargo test --locked -p ocean-daemon room_tools::tests::outbound_tools_refuse_when_not_granted`
- `cargo test --locked -p ocean-daemon room_tools::tests::room_post_lands_in_a_member_room_and_is_logged_when_granted`
- `cargo test --locked -p ocean-daemon room_tools::tests::web_fetch_returns_page_text_and_is_logged_when_granted`
- `cargo test --locked -p ocean-daemon room_agent_authority::tests::daemon_issued_memory_callback_refuses_retain_and_recall_without_other_gates`
- `cargo test --locked -p ocean-daemon tests::local_room_agent_bootstrap_is_authenticated_previewable_and_non_authorizing`

`cargo fmt -p ocean-daemon -- --check` and `git diff --check` passed.
Workspace-wide formatting reports existing differences in ocean-hashline and
ocean-oauth. `cargo clippy --locked -p ocean-daemon --all-targets -- -D warnings`
fails on six pre-existing ocean-providers lints (redundant closures and
needless borrows). No unrelated edits or lint suppressions.

The #682 CI skip-list removal of these exact six names is deferred to the
authorized workflow change; no workflow edits were made here.
