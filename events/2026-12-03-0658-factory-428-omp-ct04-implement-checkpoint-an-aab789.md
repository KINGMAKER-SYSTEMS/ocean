time: [06:58 EST] [2026-12-03] America/New_York
agent: [codex] [factory run ocean-428-aab789, attempt 1]
worktree: [factory/428-omp-ct04-implement-checkpoint-an-aab789]
type: [implementation]
area: [ocean-agent] [ocean-runtime] [OMP CT04]

Issue #428 adds permission-gated `checkpoint(goal)` and
`rewind(checkpoint_id, report)` to eligible operator TUI and ACP turns. IDs
expire when consumed or when the turn ends. Rewind replaces completed
exploration in provider context and preserves operator input, including steers.
The session commits the original batches and rewind provenance together.
After the first successful mark, session detail retains the original rows
through subsequent turns and compaction. Existing tool effects remain in
effect. The [Oh My Pi notice](../platform/ocean-os/NOTICE.md#oh-my-pi) records
the pinned MIT-licensed design reference.

Verification from `platform/ocean-os`:

- `cargo test --locked --offline -p ocean-runtime --lib context_checkpoint::tests` passed 1 test.
- `cargo test --locked --offline -p ocean-agent --lib checkpoint_rewind_` passed 2 tests. The end-to-end fixture covers pending permission and steering, stale and mixed-batch refusals, durable history through compaction and reload, and one actual write across a provider retry.
- `cargo test --locked --offline -p ocean-agent --lib compact_session_` passed 11 tests.
- `cargo test --locked --offline -p ocean-daemon --bin ocean-daemon ocean_373_agentevent_relay_classification_is_exhaustive_and_documented` passed 1 test.
- `cargo run --locked --offline -p xtask -- docs-check` and `git diff --check` passed.
- Scoped rustfmt and Clippy reported no changes or warnings on the edited lines. Strict package runs flagged existing formatting and lint findings outside those lines.
- Independent source review found an Anthropic assistant-prefill risk and verified the labeled context-input repair. The final delta review found no blockers.

AgentsWorld owns publication and hosted CI. Live provider smoke testing and
deployment remain unverified.
