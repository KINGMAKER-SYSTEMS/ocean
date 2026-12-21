# Browser pool: view-only VNC password and lease documents

- worktree: ec/ocean-vm-pool-http
- date: 2026-12-21
- time: 08:35 EST
- agent: Claude Code (claude-opus-5-5)
- type: feature
- area: platform/ocean-os/ops/browser-pool (pool_service.py, entrypoint.sh, image contract test)
- validation: `cd platform/ocean-os && python3 -B -m unittest discover -s ops/browser-pool -p test_pool_service.py` passed (54 tests); `cd platform/ocean-os/ops && python3 -B -m unittest test_browser_pool_image` passed (15 tests, includes `bash -n` of the entrypoint). The image was not rebuilt (no Docker daemon on this host), so the x11vnc two-password startup is unverified at runtime.

Each lease now gets two random 8-character VNC passwords: one for control and one view-only. The pool writes them over `docker exec` stdin into the container's tmpfs `/tmp`, so they are not in the image, the writable layer, the environment, argv or `docker inspect`. The entrypoint waits (bounded) for that file and starts x11vnc with `-passwdfile rm:...`; x11vnc treats the password after `__BEGIN_VIEWONLY__` as view-only and deletes the file once read. `docker run` now passes `--tmpfs /tmp`, which the entrypoint already required. `create()` returns only once Chromium answers `/json/version`, and records the browser target path for the CDP URL.

`session_document(lease, advertise_host)` builds `{cdp_ws_url, vnc_url, vnc_view_url, expires_at}`; the noVNC links put the password in the URL fragment (noVNC 1.3.0 reads config from the fragment first) and set `view_only` explicitly. `PoolService.list_sessions(advertise_host)` returns `{"sessions": [{session_id, vnc_url, vnc_view_url, expires_at, headful}]}`. No HTTP handler is added here; the HTTP layer from #2047 calls these.
