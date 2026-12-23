# App tests cover steer delivery scoping and replay (#2307)

- Date/time: 2026-12-22 22:54
- Agent: ocean-glm (Ocean glm/glm-5.4)
- Branch/ref (worktree): factory/2307-ocean-tui-cover-steer-delivery-s-d371eb
- Type: test
- Area: ocean-tui
- Rewrote the unknown-id case in `steering_delivered_event_marks_bound_session_steer_and_settles_on_turn_end` to expect one delivered row with the event's text (post-chat-change behavior) and dropped the old "ignored" wording; the different-session dispatch there stays, now relying on the app.rs session filter.
- Added three app-level tests in `shell/app/tests/steering_delivered.rs`: another session's `SteeringDelivered` adds no row (session filter in `app.rs`, no app change needed), the same delivery replayed after reconnect adds one row, and delivery before `SteerFinished` reconciles to one delivered row.
- Added `steer_row_texts_for_test` to the chat component to assert row identity and text, not just pending flags.
- Validation: `cargo test -p ocean-tui steering_delivered` (18 passed) and full `cargo test -p ocean-tui` (1007 passed, 4 ignored); `cargo fmt -p ocean-tui` applied; `cargo clippy -p ocean-tui` clean on changed files (6 pre-existing warnings elsewhere).
