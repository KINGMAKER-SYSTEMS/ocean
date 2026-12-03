time: [10:52 EST] [2026-12-03] America/New_York
agent: [codex] [factory run ocean-510-609de3, attempt 1]
worktree: [factory/510-turns-that-hit-the-max-turns-cap-609de3]
type: [fix]
area: [ocean-agent] [ocean-runtime] [ocean-daemon]

Issue #510. A turn that exhausts its model-round budget streams and saves an
assistant step-limit note, retaining any final synthesis. The shared leased
prompt path persists `last_turn_status: "max_turns"` for client readback.
The default is 200 rounds. A positive `OCEAN_AGENT_MAX_TURNS` overrides the
default, and an explicit request budget takes precedence.

Validation from `platform/ocean-os` on macOS arm64 with development and test
debug info disabled:

- `cargo test --locked --offline -j 4 -p ocean-agent --lib turn_limit_reports_the_outcome_and_persists_the_reply` passed, covering four capped and ordinary turn cases.
- `cargo test --locked --offline -j 4 -p ocean-runtime --test agent_loop_e2e final_round_after_tool_result_disables_tools_and_forces_reply` passed.
- `cargo test --locked --offline -j 4 -p ocean-runtime --lib tool_limit_fallback_preview_truncates_on_a_char_boundary` passed.
- `cargo test --locked --offline -j 4 -p ocean-daemon --bin ocean-daemon agent_turn_survives_request_future_drop` passed.
- `CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 cargo build --locked --offline -j 3 -p ocean-daemon -p ocean-tui -p ocean-cli -p ocean-acp -p ocean-mcp` passed.
- `cargo clippy --locked --offline -j 4 -p ocean-agent -p ocean-runtime -p ocean-daemon --all-targets --no-deps` passed with warnings outside the changed lines.
- The package rustfmt check reported existing formatting differences in the daemon model-list test and runtime offshore tools. File-by-file comparison against `HEAD` showed zero new formatting differences.
