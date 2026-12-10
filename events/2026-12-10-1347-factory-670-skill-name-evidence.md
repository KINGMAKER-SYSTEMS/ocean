time: [13:47] [10-12-26] America/New_York
agent: [codex (codex)] [local factory run ocean-670-faa093, attempt 1]
worktree: factory/670-require-skill-name-evidence-for-faa093
type: [bug report]
area: [testing]

Completed the remaining #670 name-eligibility work on base 0864f00d (#668),
which already supplies the shared consult policy, role API, fixture updates,
daemon prompts and exact-turn acceptance tests. Corrected the stale gate
documentation to strict majority and made the two-character eligibility floor
count characters rather than bytes. Added compact boundary, alias, scored-hit,
skill/workflow parity and description-only role-exclusion tests. The Unicode
regression failed before the character-count fix and passed afterward.

Validation from platform/ocean-os with factory scratch Cargo/tmp/target paths,
isolated test HOME, retained RUSTUP_HOME and two build jobs:
- `cargo test --locked -p ocean-longhouse`: 187 passed, 1 ignored (including doc tests).
- `cargo fmt -p ocean-longhouse -- --check`: passed.
- `cargo clippy --locked -p ocean-longhouse --all-targets --no-deps -- -D warnings`: passed.
- The same Clippy command without `--no-deps` stops on existing `doc_lazy_continuation` errors in ocean-hashline/src/snapshot.rs:9-10.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon longhouse_ -- --test-threads=1`: blocked compiling unchanged room_tools.rs (E0308 at 1248, integer arguments at 1254-1255; E0373 at 1392). No repairs bundled.
- Independently compiled the exact base `longhouse_turn_preparation_call_sites_and_order_are_exact` test with pinned `rustc --test`; only its include_str path was redirected to an exact scratch copy of base main.rs. Reproduced the original main.rs:27403 unwrap failure on missing `register_running_request(` (0 passed, 1 failed).

Devlog pass: updated the nearest owning crates/AGENTS.md. Parent contracts and
child indexes remain unchanged because ownership and structure did not change.
Existing relevance fixtures, subagent assembly and daemon tests were reused;
no prompt-isolation, filler, generic-term or result-cap changes were added.
