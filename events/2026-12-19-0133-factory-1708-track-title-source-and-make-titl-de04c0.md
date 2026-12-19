# Track title_source and make titling continuation-aware in ocean-agent (#1708)

- worktree: factory/1708-track-title-source-and-make-titl-de04c0
- date: 2026-12-19
- time: 01:33 UTC
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high) on local (factory run ocean-1708-de04c0, attempt 2)
- type: feat
- area: platform/ocean-os/crates/ocean-agent
- validation: `cargo fmt -- --check crates/ocean-agent/src/session/mod.rs crates/ocean-agent/src/lib.rs` passed; `cargo test --locked -p ocean-agent --lib session::` passed (49 passed, 0 failed); `cargo test --locked -p ocean-agent --lib session_title` passed (2 passed, 0 failed); `cargo clippy --locked -p ocean-agent --lib --tests -- -W clippy::all` exited 0 with no warnings in touched files. Note: full `cargo test --locked -p ocean-agent` passed 473 tests with 3 unrelated pre-existing failures in model catalog / credential failover (`claude_code_pre_stream_failover_creates_session_with_route_pin`, `every_auth_route_constructs_the_selected_runtime_model`, `every_catalog_model_constructs_a_runtime_wire_model`).

Added `TitleSource` (`auto` / `user`) and persisted `Session::title_source` in `platform/ocean-os/crates/ocean-agent/src/session/mod.rs` (re-exported from `ocean-agent`), using `SessionWire` deserialization so legacy sessions with a persisted title default to `user` and untitled sessions stay unset. Updated `Session::ensure_title` to strip leading continuation preambles via `strip_continuation_preamble` (`<!--earlier-->...<!--/earlier-->`, HTML comments, and `"This chat moved to a fresh session"` notices), record `TitleSource::Auto`, preserve first-write-wins for auto titles, and never overwrite `TitleSource::User` titles. Added `Session::set_user_title`, `Session::new_continuation`, `Session::new_continuation_with_route`, and `Session::inherit_title_from` so continuation sessions inherit parent title and source on creation, extended `session_display_title` to strip continuation preambles on legacy titles and fallback text, and added unit tests in `session::title_tests`.
