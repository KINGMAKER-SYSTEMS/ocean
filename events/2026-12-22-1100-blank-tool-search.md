# A blank tool search uses the user's words

- Date/time: 2026-12-22 11:00 EST
- Agent: claude (claude-opus)
- Branch/ref (worktree): ec/blank-tool-search
- Type: fix
- Area: ocean-runtime (tool discovery)
- Small local models often call `search_tools` with no `query`. Asked directly, without Ocean, MiMo left it out in all 7 calls, and rewording the schema did not fix it. In five live agent jobs 35 of 41 searches were blank and three jobs failed.
- A missing or blank `query` now searches the newest user message. Tools the message names come first. The result says so in `note` and does not copy the message. A wrong type, or a message with nothing to search for, still gets an error, now with an example.
- Only tools the turn may already use can match, and a real query ranks as before.
- Validation: `cargo test --locked -p ocean-runtime --lib --test agent_loop_e2e` (478 and 53 passed, also after merging main 8fb827ff); `cargo clippy --locked -p ocean-runtime --no-deps --all-targets -- -D warnings` clean. Without `--no-deps` clippy stops on an older `collapsible_match` in `ocean-protocol/src/providers/openai.rs`, not touched here. The new end-to-end test fails without the fix.
