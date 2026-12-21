# Browser pool: view-only VNC password, lease documents, per-session networks and dead-box reaping

- worktree: ec/ocean-vm-pool-http
- date: 2026-12-21
- time: 08:35 EST
- agent: Claude Code (claude-opus-5-5)
- type: feature
- area: platform/ocean-os/ops/browser-pool (pool_service.py, entrypoint.sh, image contract test)
- validation: `cd platform/ocean-os && python3 -B -m unittest discover -s ops/browser-pool -p test_pool_service.py` passed (69 tests); `cd platform/ocean-os/ops && python3 -B -m unittest test_browser_pool_image` passed (15 tests, includes `bash -n` of the entrypoint). The image was not rebuilt (no Docker daemon on this host), so the x11vnc two-password startup and the per-session networks are unverified against a real daemon.

Each lease now gets two random 8-character VNC passwords: one for control and one view-only. The pool writes them over `docker exec` stdin into the container's tmpfs `/tmp`, so they are not in the image, the writable layer, the environment, argv or `docker inspect`. The entrypoint waits (bounded) for that file and starts x11vnc with `-passwdfile rm:...`; x11vnc treats the password after `__BEGIN_VIEWONLY__` as view-only and deletes the file once read. `docker run` now passes `--tmpfs /tmp`, which the entrypoint already required. `create()` returns only once Chromium answers `/json/version`, and records the browser target path for the CDP URL.

`session_document(lease, advertise_host)` builds `{cdp_ws_url, vnc_url, vnc_view_url, expires_at}`; the noVNC links put the password in the URL fragment (noVNC 1.3.0 reads config from the fragment first) and set `view_only` explicitly. `PoolService.list_sessions(advertise_host)` returns `{"sessions": [{session_id, vnc_url, vnc_view_url, expires_at, headful}]}`. No HTTP handler is added here; the HTTP layer from #2047 calls these.

Each session now runs on its own user-defined Docker network, `ocean-browser-net-<session>`, labelled like the containers. CDP has no authentication, and on the shared default bridge one box could drive another's browser; Docker does not route between bridge networks, while internet egress and the published loopback ports keep working. The network is created on launch and removed on release, expiry, drain and failed launches (including a failed `network create`), and `remove()` only succeeds once the network is confirmed gone. `reconcile()` removes labelled networks that no lease owns.

`reconcile()` also ends leases whose container exited or vanished: it removes the container, volume and network and frees the slot instead of waiting for the TTL. It attempts every removal before raising the first failure, so one stuck container cannot block the rest; an expiry or drain removal that fails is retried as an orphan. `session_document` and `list_sessions` refuse an advertise host that is not an IP address or `localhost` with a clear `invalid_advertise_host` error, because Chromium DevTools rejects connections addressed to a DNS name.
