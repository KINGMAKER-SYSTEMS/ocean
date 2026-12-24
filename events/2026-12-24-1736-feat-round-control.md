# Say why a hub's provider refused, and wait out a lost connection and a resting login

- worktree: feat/round-control
- date: 2026-12-24
- time: 17:36 UTC
- agent: claude (Claude Code/claude-opus-5-6)
- type: fix
- area: ocean-os login hub (ocean-protocol client, ocean-daemon relay); ocean-runtime round retry; ocean-agent login pool; runtime notes on Chat Completions
- validation: from `platform/ocean-os` on Linux: `cargo test --locked --no-fail-fast -p ocean-protocol -p ocean-runtime -p ocean-agent` and `-p ocean-daemon` (3,464 pass, 0 fail, 5 ignored); clippy with `-D warnings` on ocean-protocol and ocean-runtime; clippy on ocean-agent and ocean-daemon reports nothing in the changed files; `cargo xtask docs-check`. Each part of the change was broken on purpose and a test caught it (10 of 10). Not run against a real hub or a real model.

Review of this branch found four gaps. A login hub answered every refusal with the same 502, so a turn behind it waited two and a half minutes for a spent quota. The hub now sends the meaning of the refusal, the stated wait and whether it has already repeated the request, but still nothing the provider wrote. A single request after a long wait is a single request on the hub too. A connection that closed before any answer counted as a reply that broke off and got one more try; it is now a failed connection, which a turn with finished rounds waits out. This is what a restarting hub looks like. When the last ready login refused, a login that already rested was forgotten, even if it was back within a minute. The pool now asks the resting login that is back first, once, after the ready ones. A runtime note joins the tool result before it on every `openai-compatible` server, not only on a loopback address, because it is the model that refuses a user message there. Two comments that still said the last round changes the system prompt are corrected.
