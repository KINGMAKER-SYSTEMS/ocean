# Say in the documents that messages and tasks between sessions are core

- worktree: feat/turn-results
- date: 2026-12-23
- time: 22:58 UTC
- agent: Claude Opus 5.6
- type: plan
- area: ocean-os docs, ocean-daemon tests
- validation: on macOS with an empty `HOME` and no Ocean settings: `cargo xtask docs-check`; `cargo test --locked -p ocean-daemon`; the new test fails for each of seven deliberate mistakes in the document; `cargo test --locked -p ocean-agent --lib shipped_example_agent_resolves`; `cargo clippy --locked` for `ocean-daemon --all-targets` and the `seed_memory` example, with no complaint about the changed code

The documents now say that the daemon owns messages and tasks between sessions. The July plan gave tasks to an extension that does not exist, so everything that needed one built its own: the subagent plugin and the crew demo each keep a ledger, and a program that lost an answer had to guess whether its turn ran. The operator decided in December 2026 that Ocean gets one saved system for all of them. The rule stands once, in the Work Guidance of `platform/ocean-os/AGENTS.md`, and the places that repeated the old one point to it. Deciding what work to do, and judging it, stay outside: roles, prompts, graphs, joins, retries and model choice belong to folder agents, extensions or programs. The manifests of July 14 and July 18 carry notes dated 2026-12-23 with the replaced text struck through. Crew stays an extension that keeps the graph and starts its members through session messages. No phase, stage, slice or gate is accepted by this.

`docs/SESSION_MESSAGES.md` is the new contract. It marks every column, state, call, tool, promise and limit as `built` or `planned`, and lists the routes and programs that still start work without a saved message. A new daemon test compares the marks with the table, the states, the routes and the limits in the code, and a second one runs the query that the document gives for looking at the table. The documents also describe the A3b amendment as accepted on 2026-12-15, and send new log entries to `events/` instead of `events.md`. Nothing changes in how Ocean behaves.
