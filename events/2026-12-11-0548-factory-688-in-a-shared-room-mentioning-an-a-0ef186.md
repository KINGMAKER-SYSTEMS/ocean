# Resolve shared-room agent mentions by name

- date: 2026-12-11
- time: 05:48 UTC
- worktree: factory/688-in-a-shared-room-mentioning-an-a-0ef186
- agent: codex-rt (codex)
- type: fix
- area: Ocean OS daemon / room federation

Resolve exact agent display/package names in the current federated roster to
canonical mention member IDs before allocating an outbox event. Preserve raw
ID compatibility, ordered deduplication, and unchanged chat text; do not
choose an arbitrary target for ambiguous names. Confirmed-event admission
and reply routing remain unchanged.

## Validation

From `platform/ocean-os`, the targeted outbox fixture posts
`@floor-desk what is the floor working on?` and checks the canonical ID and
unchanged text. The confirmation fixture feeds the outbox event into the
receiver and checks dispatch to the bound member. The existing fake-provider
fixture checks that the dispatched agent returns a reply to the outbox.
The live Mac mini room is not modified by these fixtures.

- `cargo test --locked -p ocean-daemon --bin ocean-daemon -- p2c_enqueue_is_outbox_only_filters_mentions_and_rejects_closed p2c_positive_user_dispatches_once_and_receiver_closure_suppresses_replay p2c_invited_member_dispatch_uses_own_agent_and_reply_reenters_outbox --test-threads=1`: 3 passed.
- `cargo fmt -p ocean-daemon -- --check`: passed.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --no-deps`: passed with warnings.
- `git diff --check`: passed.
