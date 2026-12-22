# Tool calls from MiMo keep their details, and a blank tool search uses the user's words

- Date/time: 2026-12-22 11:00 EST
- Agent: claude (claude-opus)
- Branch/ref (worktree): ec/blank-tool-search
- Type: fix
- Area: ocean-protocol (Ollama requests), ocean-runtime (tool discovery)
- On the Studio 35 of 41 `search_tools` calls in five live jobs arrived with no `query`, and three jobs failed. Asked directly, the model did write one: MiMo switches between `<parameter=query>` tags and JSON inside the function tag, and Ollama 0.40.24 (renderer `mimo-v2.6`, parser `qwen3.5`) drops the JSON form without an error. Every tool can lose its arguments this way; `browser_open_tab` did too.
- Ocean now tells MiMo V2 on Ollama, here or on a mesh peer, which format is read. 20 replies each over text, list and object arguments, same prompts and seeds: 10 right before, 20 after.
- A missing or blank `query` now searches the newest user message. Tools the message names come first. The result says so in `note` and does not copy the message. A wrong type, or a message with nothing to search for, still gets an error, now with an example.
- Only tools the turn may already use can match, and a real query ranks as before.
- Validation: `cargo test --locked -p ocean-protocol --lib`; `cargo test --locked -p ocean-runtime --lib --test agent_loop_e2e`; `cargo clippy --locked -p ocean-protocol -p ocean-runtime --no-deps --all-targets -- -D warnings`. Both new tests fail without their fix.
