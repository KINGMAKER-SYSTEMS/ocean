worktree: factory/1992-add-browser-pool-container-image-150be5
time: 18:00 UTC
date: 2026-12-19
agent: ocean-api
type: fix
area: platform/ocean-os/ops/browser-pool
validation: python3 -B -m unittest test_browser_pool_image (13 tests OK); docker build of browser-pool arm64 OK; labelled test container reached ready only after CDP /json/version, RFB banner on 127.0.0.1:5900, and noVNC /vnc.html answered; CDP Page.navigate to a data: URL returned a result and the page URL changed.
notes: readiness now probes the VNC backend with an RFB banner check and requires all started children alive before ready; container-local HTTP probes bypass proxy env. Measured image: 459 MB content, 1.74 GB disk; 1.5 GB disk target not met, documented in ops README.
