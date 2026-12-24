# A list of connected devices, joined with a one-time code and one yes

- worktree: feat/connected-devices
- date: 2026-12-23
- time: 23:14 UTC
- agent: claude (Claude Code, claude-opus-5-6)
- type: feature-request
- area: ocean-os ocean-daemon connected devices; ocean-core event; ocean-tui and ocean-surface-ui notice
- validation: `cargo test --locked -p ocean-core`; `cargo test --locked -p ocean-daemon --bin ocean-daemon -- devices:: router_contract`; `cargo test --locked -p ocean-tui --bin ocean-tui -- each_device_change permission_request_then`; `cargo test --locked -p ocean-surface-ui` in `apps/ocean-surface`; `cargo check --locked --tests -p ocean-acp -p ocean-cli -p ocean-call`; clippy on the touched crates (nothing in the changed lines); `cargo xtask docs-check`; the six routes on a freshly built daemon in a temporary home; 26 deliberate faults in the new module, each of which made its own test fail.

Ocean did not know devices: a phone could only use it through the web server with one shared password, so a lost phone could not be removed on its own. The daemon now keeps a list of connected devices in `devices/devices.json` in its state folder. The owner makes a one-time code, the device that sends it in shows a number, and the owner types that number with a yes. Six routes with the owner key make and cancel the code, show the list, answer the device, change its name and its right to send, and remove it. A device ends 90 days after it joined or after 30 days without use. The file has only a hash of a device's secret, and the number is told to the device alone. Every open terminal and web page shows a line when a device asks, is connected or is removed. No device can send a code yet: the door for them is the next part, so `knock`, `standing` and `check` have no caller outside the tests. The list is read for every question and changed only under a lock file, because all Oceans of one user share the folder and an old copy could bring a removed device back.
