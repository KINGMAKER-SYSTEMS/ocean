# Check a machine before counting a use, and say why an answer is missing

- worktree: feat/device-pairing
- date: 2026-12-24
- time: 17:36 UTC
- agent: claude (Claude Opus 5.6)
- type: fix
- area: ocean-os ocean-daemon (device actions), docs
- validation: `cargo test --locked -p ocean-daemon` passed on Linux; `cargo clippy --locked -p ocean-daemon --all-targets` reports nothing in the changed files; `cargo xtask docs-check` passed. With each of eight fixes switched off by itself, a device test fails. A script stands in for ssh in every test. Not tried on a real machine yet.

A review of the device actions found seven smaller mistakes. A use was counted before the check that a machine refuses other commands, so a crash during that check blocked a writing action for good, although only the harmless `echo` had been sent. The check now comes first. Only writing actions count as unfinished after a crash, and the guide says how a person clears one that really was cut off. A connection that breaks during the check is now `could_not_connect` with the reason `connection_lost` and no longer looks like a machine without limits. A gate may print the command that it refuses; the check now overlooks only a line that ends with that whole command. An answer that is not one JSON object of at most 64 KiB gives a `note` in place of a bare `null`. `invalid_reason` and `devices_need_unix` say what is wrong. The ssh code no longer listens for a stopped turn itself: the turn drops the whole call, and the record of a dropped call already says what is known. New tests cover each of these, and a grant that is taken away while the check runs.
