# Ocean VM phone box: design spec and offline prototype

- worktree: ec/ocean-vm-phone-box
- date: 2026-12-21
- time: 08:38 EST
- agent: Claude Opus 5.5 (ocean-vm phone-box lane)
- type: design + prototype
- area: platform/ocean-os/docs/specs, platform/ocean-os/ops/phone-pool, platform/ocean-os/AGENTS.md
- validation: `cd platform/ocean-os && python3 -B -m unittest discover -s ops/phone-pool -p test_phone_runtime.py` (24 tests, OK); `python3 -B -m unittest discover -s ops/browser-pool -p test_pool_service.py` (41 tests, OK, unchanged); `bash -n ops/phone-pool/entrypoint.sh` (OK). Five deliberate mutations of `phone_runtime.py` (no shell quoting, bool accepted as a coordinate, viewer capabilities kept, network leak unchecked, any URL scheme) each failed the suite. No image was built or run.

Adds `docs/specs/2026-12-21-ocean-vm-phone-box.md`, which compares redroid, the Android emulator and Cuttlefish inside Colima, and the emulator on macOS, with sources. It recommends redroid in a dedicated `ocean-phones` Colima VM. The only host step is installing Ubuntu's `linux-modules-extra` for binder, with no reboot and no nested virtualization. Watching uses a scrcpy, x11vnc and noVNC viewer sidecar with a view-only password enforced by the server. Agent input goes through pool-side adb actions. Also adds `ops/phone-pool/`: `PhoneRuntime`, which leases through the unchanged `PoolService`, a viewer `Dockerfile` and `entrypoint.sh`, and offline tests with a fake docker.
