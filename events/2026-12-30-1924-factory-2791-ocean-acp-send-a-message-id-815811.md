time:      [19:24] [12-30-26]
agent:     ocean-glm (glm-5.4)
worktree:  factory/2791-ocean-acp-send-a-message-id-with-815811
type:      [fix]
area:      [platform/ocean-os/crates/ocean-acp, platform/ocean-os/docs]

`ocean-acp` now sends a `message_id` with every prompt turn (#2791). `run_turn` mints one `AgentTurnId` per ACP prompt and `DaemonClient::submit_turn` sends it as `message_id`, so the daemon saves the message under that id and it is the id of the first turn. The bridge does not retry a submit by itself; what keeps a lost reply from running the prompt twice is that the id is a parameter of `submit_turn`, so a caller that sends the same prompt again after a transport error sends the same id, and the daemon answers with the first turn (`repeated`). The ACP row in `docs/SESSION_MESSAGES.md` is taken out of the "send no id" row and marked done. Validation: `cargo test --locked -p ocean-acp` (76 + 3 + 20 tests, including the new `submit_turn_sends_message_id_and_a_retry_sends_the_same_one`), `cargo clippy --locked -p ocean-acp --all-targets -- -D warnings`, `cargo fmt -p ocean-acp -- --check` and `cargo xtask docs-check`, all from `platform/ocean-os/`.
