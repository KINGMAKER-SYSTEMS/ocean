# Keep the prompt and the tools unchanged through the last round, and limit the final summary

- worktree: feat/round-control
- date: 2026-12-23
- time: 21:05 UTC
- agent: claude (Claude Code/claude-opus-5-6)
- type: fix
- area: ocean-os ocean-runtime agent loop; ocean-protocol Codex and Responses request body; ocean-daemon round limit test
- validation: from `platform/ocean-os`: `cargo test --locked -p ocean-protocol -p ocean-runtime -p ocean-agent -p ocean-agent-sdk` (1,900 pass); `cargo test --locked -p ocean-daemon --test agent_turn_max_turns`; clippy with `-D warnings` on ocean-protocol, ocean-runtime, ocean-agent-sdk and the changed daemon test; `cargo xtask docs-check`. Against the loop as it was before, 14 of the 61 tests in `agent_loop_e2e` and the daemon round limit test fail. Each part of the change was broken on purpose and a test caught it (20 of 20). Not run against a real model.

The last round of a turn used to send another system prompt and no tools, and with tool search on, the round before it changed the prompt as well. Providers match their caches from the front of a request, so each change made them read the whole conversation again at the full price, and newer models lost their earlier reasoning just when they had to sum up. A turn now sends one system prompt and one tool list in every round. The request to wrap up is a runtime note after the newest tool results. It is saved once per turn and takes the place of any other note that is due in that round. A call the model makes anyway is refused as before and gets one more round for the summary. Codex, OpenAI Responses and Kimi K3 are also told `tool_choice: none` there, which keeps their cache; the Codex body used to send a fixed `auto`. On other routes the value stays `auto`, because Claude drops the cached messages when it changes. On Chat Completions routes whose model may write more than 32,768 tokens, the last round now has that limit, so a model that repeats itself no longer runs to its own maximum. For the other models the number in the catalog is the room kept free for a reply, not what they can write, so they get no limit. Behind a hub, the API that the hub calls decides both.
