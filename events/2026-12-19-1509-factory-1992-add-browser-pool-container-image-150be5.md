worktree: factory/1992-add-browser-pool-container-image-150be5
date: 2026-12-19
time: 15:09 EST
agent: ocean-api
type: feat
area: ocean-os/ops

Adds `platform/ocean-os/ops/browser-pool/` (Dockerfile and entrypoint) for the per-session browser computer: headful Chromium on Xvfb with openbox, x11vnc on loopback, noVNC on 6080, and CDP on 9222. The entrypoint forwards the container's non-loopback address to Chromium's loopback DevTools socket, since headful Chromium ignores `--remote-debugging-address`. Adds `ops/test_browser_pool_image.py` contract checks and an ops README section.

Validation: `docker build` succeeded (arm64, 460 MB image). A labelled test container (`agentsworld.job=ocean-1992-150be5`) served `/json/version` on 9222, served noVNC `/vnc.html` on 6080 with HTTP 200, and a CDP `Page.navigate` to a data: URL followed by `document.title` returned the expected title. `cd platform/ocean-os/ops && python3 -B -m unittest test_browser_pool_image` passed (7 tests). The amd64 build was not run on this host.
