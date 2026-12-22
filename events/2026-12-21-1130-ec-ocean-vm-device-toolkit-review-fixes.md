# Device toolkit: review fixes, now on top of the fixed browser, Surface, pool and phone branches

- worktree: ec/ocean-vm-device-toolkit
- date: 2026-12-21
- time: 11:30 EST
- agent: Claude Code (claude-fable-5-2)
- type: fix
- area: platform/ocean-os/ops browser-pool and phone-pool; crates ocean-runtime tools/device and tools/browser/remote, ocean-agent, ocean-daemon browser_boxes; apps/ocean-surface Computers view
- validation: `python3 -B -m unittest discover -s ops/browser-pool -p 'test_*.py'` (180) and `-s ops/phone-pool` (97); `cargo fmt --check`; `cargo clippy -p ocean-runtime -p ocean-agent -p ocean-daemon -- -D warnings` in default features and with `--features ocean-daemon/legacy-chromium`; `cargo test -p ocean-runtime --lib tools::` (default and `--features legacy-chromium`); `cargo test -p ocean-daemon --bin ocean-daemon -- router_contract browser_boxes`; `cargo test -p ocean-agent --lib browser`; `cargo test -p ocean-surface-ui` and its clippy. Four hand mutations of the new pool guards were each caught by a test. Tests use fakes and a mock pool; nothing ran against a real box, phone or docker.

The branch now contains the current heads of the browser, Surface, pool-integration and phone-box branches, and the fixes made there also hold for the desktop and phone paths added here.

- Takeover of a phone follows the same rules as a computer. The refresh form (`{"refresh": true}`) only extends a takeover that is still running and answers `409 takeover_lapsed` otherwise, so a late heartbeat cannot pause an agent that already has its phone back.
- A `desktop_*` or `phone_*` tool checks for a takeover again once it has its box, and again after a re-lease, so a call that was waiting does not act on a box the operator took meanwhile. When the pool drops a lease during a takeover, the new lease stays under the takeover.
- Older pools are detected instead of trusted. A phone lease must say it is a phone; a pool that answers with the desktop box is refused with a clear error. A pool without the action routes gives `<kind>_host_unavailable:` and no longer ends an operator's takeover.
- Phones and computers that only the `desktop_*` tools used are given back `release_after_turn_secs` after the session's last turn (as browsers are), as well as after `idle_secs`. Shutdown releases phones and computers together inside the existing five-second bound.
- A phone box no longer carries its control link outside the takeover answer. Pool error text shown to an agent is shortened and has URLs and `host:port` addresses removed, for device tools too. A full pool is `desktop_busy:` (it was `desktop_host_unavailable:`).
- Surface: phone tiles use the sandboxed, no-referrer frames; a test fails if any frame in the view lacks them. The refresh heartbeat, the lapse rule and the hand-back of a late grant work for phone ids.
- Pool: an action that waited for its box is checked again (draining, isolation, lease ended) before it runs. The phone isolation probe now also proves the phone network has internet and cannot reach the VM's sshd, like the desktop probe. The `phone` block of `/health` no longer calls the phone runtime. New tests pin one action at a time per phone, the lease-ended check, and that the serve loop sweeps and drains phones.

Correction to the earlier note for this branch: a phone was not released when a session's browser closed (that code had no caller). Release is by turn end, idle time and shutdown, as described above.
