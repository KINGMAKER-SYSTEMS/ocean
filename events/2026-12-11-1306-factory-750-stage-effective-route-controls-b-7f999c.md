time: [13:06] [11-12-26]
agent: [codex (codex)] [local factory run ocean-750-7f999c, attempt 1]
worktree: factory/750-stage-effective-route-controls-b-7f999c
type: [bug report]
area: [backend]

#750 stages effective route/readiness and native, strict (including zero-match), and Room controls before existing durable admission. The staged route is consumed under the existing session lease; per-attempt fallback validation and terminal cleanup remain intact. #655 owns the bounded admission/cleanup follow-up; #656 remains blocked.

Validation from `platform/ocean-os` (passed):
- `cargo test --locked -p ocean-daemon --bin ocean-daemon -- prepared_dispatch_refusal longhouse_turn_preparation_call_sites_and_order_are_exact room_post_message_source_preserves_persist_event_audit_spawn_order durable_daemon_admission legacy_prompt_terminal --test-threads=1` — 12 tests.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon -- actual_room_success_releases_capacity_without_capability_clone_custody abort_before_first_poll_restores_room_capacity_and_settles_once room_history_policy_turn_keeps_the_admitted_history_path --test-threads=1` — 3 tests.
- `cargo test --locked -p ocean-agent --lib -- strict_named_agent refusal_preserves_durable_session_bytes native_cli --test-threads=1` — 12 tests.
- `cargo check --locked -p ocean-daemon --tests` and `cargo clippy --locked -p ocean-agent -p ocean-daemon --tests` — passed with existing warnings.
- `rustfmt --check --edition 2021 --config skip_children=true` on the three changed Rust files; `git diff --check` — passed.

All Cargo commands used this attempt's scratch TMPDIR/CARGO_HOME/CARGO_TARGET_DIR and disabled RUSTC_WRAPPER because sccache cannot bind a socket under the long scratch path. Fixtures used disposable auth/config paths and a marked native CLI stub; no live providers, services, or containers. Updated the two owning crate devlogs; parent contracts and child indexes are unchanged because scope and structure are unchanged.
