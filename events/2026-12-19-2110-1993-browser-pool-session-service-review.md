worktree: factory/1993-add-browser-pool-session-service-18c75f
date: 2026-12-19
time: 21:10 UTC
agent: ocean-glm
type: repair
area: ocean-os ops

Follow-up to the #1993 browser-pool session service after Codex review of the unpushed head (c9fe0eb5). `platform/ocean-os/ops/browser-pool/pool_service.py` now binds its listening socket before any Docker reconciliation, scopes cleanup to its own `agentsworld.job`/`ocean.browser-pool.session` labels, and drains every lease on SIGINT/SIGTERM. Releases are forgotten only once `docker volume rm` is confirmed (idempotent retry, lease kept on 503); launches reserve capacity under the lock and run Docker I/O outside it; failed launches and expired renewals are reconciled instead of resurrected. Containers are created stopped, the seed is `docker cp`'d into the profile volume, then the browser starts (`OCEAN_BROWSER_PROFILE=/profile`); `seed_profile` must resolve inside `--seed-root` (403 otherwise, `..` and symlinks rejected); `--advertise-host` publishes and names CDP/noVNC ports on a reachable address (default loopback); `docker ps --no-trunc` keeps full IDs. The documented Colima startup uses `docker --context colima`.

Validation: `python3 -B -m unittest discover -s ops/browser-pool -p test_pool_service.py` from `platform/ocean-os` (29 tests, pass). `platform/ocean-os/ops/README.md` browser-pool section and the `platform/ocean-os/AGENTS.md` test line updated.
