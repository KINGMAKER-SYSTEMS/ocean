# Broken tool arguments fail closed on Anthropic and Codex too

- worktree: fix/refuse-broken-tool-calls
- date: 2026-12-21
- time: 03:30 EST
- agent: claude (Opus 5.5)
- type: fix
- area: ocean-protocol providers/anthropic.rs, providers/codex.rs
- validation: `cargo test --locked -p ocean-protocol --lib`; `cargo test --locked -p ocean-runtime --test agent_loop_e2e arguments`; fmt; clippy on ocean-protocol lib.

The Anthropic and Codex providers turned cut-short or broken tool arguments into `{}`, so a tool could run with no arguments. They now use the same finalizer as the OpenAI-compatible provider: the call reaches the runtime marked invalid and is refused before any permission check or execution, with a short error that carries no argument text. Codex also logged the raw argument text on a parse failure; the log now carries only the tool name and size.
