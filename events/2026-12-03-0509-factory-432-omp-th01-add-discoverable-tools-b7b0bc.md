time: [05:09 EST] [03-12-26] America/New_York (10:09 UTC)
agent: [codex] [factory run ocean-432-b7b0bc, attempt 1]
worktree: [factory/432-omp-th01-add-discoverable-tools-b7b0bc]
type: [implementation]
area: [ocean-agent] [ocean-runtime] [OMP TH01]

Issue #432 adds `search_tools` to eligible standard-route turns. Agent passes
the final profile, Room, and named-agent tool set to runtime. Runtime keeps
essential tools in the initial request, ranks deferred definitions by keyword,
and appends activated definitions on the next round. The offered set stays
fixed during a round and its clean retries. Discovery requires another tool-use
round for activation. A new run builds its index from current schemas, and the
execution permission policy still checks real calls. Kimi K3 retains its
provider-specific declaration format and pairs each replayed search result with
its own assistant batch.

The [runtime contract](../platform/ocean-os/crates/ocean-runtime/AGENTS.md)
records the activation limits. The
[Oh My Pi notice](../platform/ocean-os/NOTICE.md#oh-my-pi) records the licensed
design reference and exact upstream revision.

Validation from `platform/ocean-os`:

- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 cargo test --locked --offline -p ocean-runtime --test agent_loop_e2e -- --nocapture` passed 28 tests. The initial request estimate fell from 3,475 tokens with 16 schemas to 667 tokens with 7 schemas. The fixture measures serialized system prompt, transcript and tool definitions using four bytes per token.
- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 cargo test --locked --offline -p ocean-runtime --lib agent_loop::tests` passed 23 tests.
- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 cargo test --locked --offline -p ocean-agent --lib tool_discovery` passed the Agent assembly and authorization fixture.
- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 cargo test --locked --offline -p ocean-agent --lib strict_named_agent` passed four ceiling regression tests.
- Changed-file rustfmt, `git diff --check`, and `cargo run --locked --offline -p xtask -- docs-check` passed.
- Package rustfmt flagged baseline formatting in three runtime tool files.
  Unfiltered strict Clippy flagged baseline warnings in the provider,
  runtime, and agent crates. Targeted `--no-deps` Clippy passed with only
  those baseline lint categories allowed.
- Independent source review identified the late-search activation edge case
  and verified its repair. The final Kimi batch-pairing review found no blocker.

AgentsWorld owns the commit, PR, and hosted validation. Provider smoke testing
and production rollout remain separate.
