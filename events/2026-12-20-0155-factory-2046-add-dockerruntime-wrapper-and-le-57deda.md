# Add DockerRuntime wrapper and lease model for the browser pool

- worktree: factory/2046-add-dockerruntime-wrapper-and-le-57deda
- date: 2026-12-20
- time: 01:55 EST
- agent: ocean-glm
- type: feature
- area: ocean-os (#2046)
- validation: `cd platform/ocean-os && python3 -B -m unittest discover -s ops/browser-pool -p test_pool_service.py` passed (41 tests); no Docker required.

`ops/browser-pool/pool_service.py` (Python std-lib only, no HTTP layer yet) adds the browser pool's runtime abstraction and in-memory lease model. `DockerRuntime` wraps a `docker` argv prefix so `--context colima` works, pins the image contract (`ocean-browser:latest`, `--memory 2g --cpus 1.5`, CDP 9222 and noVNC 6080 on ephemeral loopback ports, `agentsworld.job` and `ocean.browser-pool.session` labels, `OCEAN_BROWSER_PROFILE=/profile`), copies seed profiles into a named volume instead of mounting host paths, and discards the container and volume when a launch fails. `PoolService` leases against any runtime exposing create/remove/list_containers/disk_free_gb: bearer auth via `hmac.compare_digest`, seeds confined to the seed root, cap and disk-floor refusals that fail closed, renew, release, idle expiry, reconcile, drain and health.

`ops/browser-pool/test_pool_service.py` covers the lease model with a fake runtime and asserts the exact `docker run` argument list. `ops/README.md` gains a "Browser pool" section and `AGENTS.md` records the verification command.
