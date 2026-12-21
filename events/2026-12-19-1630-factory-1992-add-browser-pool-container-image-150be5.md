worktree: factory/1992-add-browser-pool-container-image-150be5
date: 2026-12-19
time: 16:30 EST
agent: ocean-api
type: fix
area: ocean-os/ops

Fixes Codex review findings on the browser-pool image. The entrypoint now refuses to start unless /tmp is a tmpfs mount, waits (bounded) for the forwarded CDP `/json/version` and noVNC before logging ready, and treats INT/TERM as a clean exit with a single EXIT-trap cleanup. The README documents a per-session user-defined network as the isolation contract for unauthenticated CDP, and its run example is detached with bounded retries. Contract checks extended in `ops/test_browser_pool_image.py`.

Validation: `docker build` succeeded (arm64, 460 MB). A container without `--tmpfs /tmp` printed the tmpfs rejection. A labelled container (`agentsworld.job=ocean-1992-150be5`) on a user-defined network served `/json/version` on 9222 and noVNC `/vnc.html` with HTTP 200, logged ready after both checks, and stopped with exit 0 in under a second. `python3 -B -m unittest test_browser_pool_image` passed (11 tests). The amd64 build was not run on this host.
