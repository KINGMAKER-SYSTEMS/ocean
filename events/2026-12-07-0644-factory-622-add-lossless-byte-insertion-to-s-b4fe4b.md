# Issue #622 / PR #623 — artifact byte insertion review repair

- date: 2026-12-07
- time: 06:44 UTC
- worktree: factory/622-add-lossless-byte-insertion-to-s-b4fe4b
- agent: codex (codex) on smaths-server; factory run ocean-622-b4fe4b, attempt 2
- type: review repair
- area: ocean-os / ocean-runtime session artifacts

Both review findings were correct. Store each artifact body once as canonical
bytes, expose a borrowed UTF-8 view for text callers, and decode durable records
without retaining redundant payloads. All artifact resolver paths now preserve
exact bytes while keeping the existing line-read contract. Existing session
identity, retention, eviction and pin rules remain intact. The registered-read
fixture inserts real binary bytes rather than lossy text, proves in-memory
recovery on a fresh provider, checks adjacent split-UTF-8 ranges, encoded bounds,
and cross-session refusal. Mixed-body accounting and idle-session eviction
fixtures cover the retained-payload budget. No web-fetch consumer changes.

Validation (from platform/ocean-os):
- `cargo fmt -p ocean-runtime -- --check` and `git diff --check`: passed.
- `cargo test --locked -p ocean-runtime --test artifact_spill_wiring`
- `cargo test --locked -p ocean-runtime --lib artifacts::tests`
- `cargo test --locked -p ocean-runtime --lib tools::artifact_resource::tests`
- `cargo test --locked -p ocean-runtime --lib tools::read::tests`
- `cargo test --locked -p ocean-runtime --lib capability::session_store_tests`
- `cargo test --locked -p ocean-runtime --lib output_economy::tests`
- `cargo test --locked -p ocean-runtime --test m2a_characterization spill_threshold_boundary_and_exact_artifact_round_trip`
- `cargo test --locked -p ocean-runtime --test m2b_command_minimization gated_command_output_minimization_end_to_end`
- `cargo clippy --locked -p ocean-runtime --all-targets -- -D warnings`

All Cargo test/lint commands were attempted and blocked before compilation:
crates.io DNS is unavailable, and the offline cache lacks chrono. The initial
sccache wrapper is also disallowed; retries used RUSTC_WRAPPER= and offline
resolution. No test result is claimed. No dependency/lockfile, workflow,
publication or deployment changes.
