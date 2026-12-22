# Agents can use their whole computer and a phone; the operator watches both

- worktree: ec/ocean-vm-device-toolkit
- date: 2026-12-21
- time: 10:30 EST
- agent: Claude Code (claude-fable-5-2)
- type: feature
- area: platform/ocean-os/ops browser-pool and phone-pool; crates ocean-runtime tools/device and tools/browser/remote, ocean-agent config, ocean-daemon browser_boxes; apps/ocean-surface Computers view
- validation: `python3 -B -m unittest discover -s ops/browser-pool -p 'test_*.py'` (171) and `-s ops/phone-pool` (92); `cargo fmt --check`; `cargo clippy -p ocean-runtime -p ocean-agent -p ocean-daemon -- -D warnings` in default features and with `--features ocean-daemon/legacy-chromium`; `cargo test -p ocean-runtime --lib tools::` (default and `--features legacy-chromium`); `cargo test -p ocean-agent --lib browser`; `cargo test -p ocean-daemon --bin ocean-daemon -- router_contract browser_boxes`; `cargo test -p ocean-surface-ui`, its clippy and a wasm32 check. Tests use fakes and a mock pool: nothing was run against a real box, phone or docker.

Until now an agent could only drive the Chromium inside its leased box, over CDP. It can now use the whole box and a phone.

- Pool, desktop: `POST /sessions/{id}/desktop {"action": ...}` runs one of a fixed list of actions in the box with `docker exec` (argv only, no shell): `screenshot`, `screen_size`, `move`, `click`, `drag`, `type`, `key`, `scroll`. Every value is bounds-checked, each run has a timeout and an output cap, and actions are refused while the pool drains or its isolation check fails. Input uses `xdotool`, the one package added to the box image (under 1 MB, estimated). Screenshots need no package: Xvfb keeps the screen in a file on the box's tmpfs and the pool turns it into a PNG.
- Pool, phones: started with `--phone-docker`, the pool also leases Android phones. `POST /sessions` takes `"kind": "phone"`, release and renew take `?kind=phone`, and `POST /sessions/{id}/phone` runs the phone action list. The lease cap, disk floor, idle reaping and restart reconcile cover phones. Without the flag `kind=phone` answers `503 phone_unavailable` and desktops are unchanged. `GET /sessions` items gain `kind`; `/health` gains `phone`.
- Agent tools (remote browser backend only, plain HTTP, no Chromium code, default builds included): `desktop_screenshot`, `desktop_click`, `desktop_move`, `desktop_drag`, `desktop_type`, `desktop_key`, `desktop_scroll`, and with `[browser] phones = true` the `phone_*` tools (`tap`, `swipe`, `type`, `key`, `screenshot`, `screen_size`, `install_apk`, `open_url`, `launch`, `list_packages`, `ui_dump`). The phone is leased the first time a phone tool runs. Errors start with `desktop_` or `phone_` plus `host_unavailable:`, `busy:`, `invalid_request:`, `action_failed:` or `operator_control:`. Idle device boxes are given back and ending leases renewed in the background.
- Operator: `GET /v1/browser/boxes` entries gain `kind` and `id`. A phone's id is `phone:<session_id>` and works in the existing takeover routes. Each box has its own takeover; while it runs, tools that change that box refuse and tools that only look still work. The Surface Computers grid shows phones as portrait tiles with the same watch and take-over flow.

Not covered: a run on a real box or phone (no docker in this lane), desktop window list/activate, and the phone VM's binder preflight.
