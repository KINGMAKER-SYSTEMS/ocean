# Ocean VM phone box: design spec and offline prototype

- worktree: ec/ocean-vm-phone-box
- date: 2026-12-21
- time: 08:38 EST
- agent: Claude Opus 5.5 (ocean-vm phone-box lane)
- type: design + prototype
- area: platform/ocean-os/docs/specs, platform/ocean-os/ops/phone-pool, platform/ocean-os/AGENTS.md
- validation: first commit: `cd platform/ocean-os && python3 -B -m unittest discover -s ops/phone-pool -p test_phone_runtime.py` (24 tests, OK). Second commit: `python3 -B -m unittest discover -s ops/phone-pool -p 'test_*.py'` (57 tests, OK); seven more mutations (no `%s` split, unquoted text, an off-by-one bound, any URL scheme, no output cap, no in-container timeout code, no APK root check) each failed the suite. Also: `python3 -B -m unittest discover -s ops/browser-pool -p test_pool_service.py` (41 tests, OK, unchanged); `bash -n ops/phone-pool/entrypoint.sh` (OK). Five deliberate mutations of `phone_runtime.py` (no shell quoting, bool accepted as a coordinate, viewer capabilities kept, network leak unchecked, any URL scheme) each failed the suite. No image was built or run.

Adds `docs/specs/2026-12-21-ocean-vm-phone-box.md`, which compares redroid, the Android emulator and Cuttlefish inside Colima, and the emulator on macOS, with sources. It recommends redroid in a dedicated `ocean-phones` Colima VM. The only host step is installing Ubuntu's `linux-modules-extra` for binder, with no reboot and no nested virtualization. Watching uses a scrcpy, x11vnc and noVNC viewer sidecar with a view-only password enforced by the server. Agent input goes through pool-side adb actions. Also adds `ops/phone-pool/`: `PhoneRuntime`, which leases through the unchanged `PoolService`, a viewer `Dockerfile` and `entrypoint.sh`, and offline tests with a fake docker.

Second commit: adds `ops/phone-pool/phone_actions.py`, the closed allow-list. It covers tap, swipe, type, key, screenshot, install_apk, open_url, launch, list_packages, ui_dump and screen_size, all as exact `adb -s <serial>` argv. Bounds come from the screen size the device reports. `input text` escaping follows AOSP's `%s` rule. Unicode goes through ADBKeyBoard's base64 broadcast, or is refused. APKs stream over stdin from inside the APK root. Also adds `phone_runner.py` (`docker exec` into the viewer with timeouts and output caps, plus `perform`) and `phone_session.py` (the phone session document, with no adb endpoint). The spec now has the Rust `phone_*` tool contract and error prefixes.
