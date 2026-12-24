# Ocean tells you when a turn ends, fails or waits for you

- worktree: feat/hooks-that-tell-you
- date: 2026-12-24
- time: 18:35 UTC
- agent: claude (opus 5.6)
- type: feature-request
- area: ocean-os ocean-hooks ocean-agent ocean-daemon ocean-cli ocean-tui docs
- validation: `cargo test --locked -p ocean-hooks -p ocean-agent -p ocean-daemon -p ocean-cli -p ocean-tui`; `cargo clippy --locked -p ocean-hooks --all-targets -- -D warnings`; `cargo clippy --locked -p ocean-agent -p ocean-cli -- -D warnings`; `cargo xtask docs-check` (Linux); `cargo test --locked -p ocean-hooks -p ocean-cli --lib --test turn_hooks --test tell_me` (macOS). No test shows a real alert

Until now a hook could only run before a turn that went well; a failed, stopped or cut-off turn told nobody. Two events are new. `TurnEnd` runs after a turn is saved and its chat is free again, once for each ending: completed, failed, cancelled, max_turns, repeat, and interrupted after a restart. `Notification` runs when a turn waits for a permission or an answer, and once when nothing was heard of it for ten minutes. `ocean hooks add tell-me` turns both into desktop alerts with the title of the chat, what happened and how long it took; `ocean hooks remove tell-me` stops that, and nothing is on until somebody adds it. An entry can choose outcomes, kinds of chat and a least length. These hooks run beside Ocean and side by side, so no turn waits for one. They get a basic environment and the variables they name, not the daemon's keys, and leave no program behind. A hook's `command` may no longer be a relative path, because that could start a file of the project. docs/HOOKS.md describes all of it.
