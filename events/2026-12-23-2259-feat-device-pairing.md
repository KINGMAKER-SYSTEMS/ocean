# Let Ocean run an agreed action on a real machine over SSH

- worktree: feat/device-pairing
- date: 2026-12-23
- time: 22:59 UTC
- agent: claude (Claude Opus 5.6)
- type: feature
- area: ocean-os ocean-daemon (device actions, file routes), docs
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon -- device filesystem router_contract banner_routes local_room_agent_bootstrap p4_settings room_wire_fixtures` passed; `cargo clippy --locked -p ocean-daemon --all-targets` reports nothing in the changed files; `cargo xtask docs-check` passed. With 15 protections removed one group at a time, the new tests fail. A script stands in for ssh in every test. Not tried on a real machine yet.

`devices.toml` could name a device but not reach one: it had no account, port or host key, a mistake in it gave an empty list without a reason, and with a missing key ssh fell back to a person's own keys. A device now has `host`, `user`, `port`, `host_key` and `identity_file`, and a broken rule is named with its device and action. ssh gets only that key and accepts only that host key. Before the first action, after an edit and daily, Ocean sends an `echo` that the machine must refuse; a machine that runs it, or that logs Ocean in without the key, gets no action. If ssh did not log in, nothing ran: the use is given back, no cooldown starts, and the reason is named. A writing action whose end was not seen is `not_known_whether_it_ran`, and a reading one can be asked again, also after a crash. Only the fields that an action declares under `output` reach the agent. What ssh and the machine print goes to the daemon log, and the ledger and the room get fixed codes. The machine hears the agent's package name, or `owner`. The owner can run a reading action without a room through `POST /v1/devices/{device}/actions/{action}`. The file routes now refuse Ocean's state folder, where the machine keys live. An old `devices.toml` is refused with the missing field named; it never reached a machine.
