# Show how computer control picks a local model

- worktree: local-hands-role-1222
- date: 2026-12-22
- time: 15:00 UTC
- agent: Claude Opus 5.6
- type: docs
- area: ocean-agent config test, operations guide
- validation: `cargo test --locked -p ocean-agent --lib config::tests`

The operations guide says how to give computer control its own local model with `[roles] hands` and a local backup, using settings Ocean already has. A test checks that Ollama and llama.cpp each work as the first choice with the other as backup, and that a hosted model in the backup list is ignored.
