worktree: factory/1993-add-browser-pool-session-service-18c75f
date: 2026-12-19
time: 20:36 UTC
agent: ocean-glm
type: feature
area: ocean-os ops

#1993 adds `platform/ocean-os/ops/browser-pool/pool_service.py`, a std-lib pool server the daemon's remote-browser backend can lease browser containers from. `POST /sessions` returns the CDP WebSocket URL and noVNC URL of one `ocean-browser:latest` container per session (`--memory 2g --cpus 1.5`, no host mounts, labelled `agentsworld.job=<job>`); `DELETE /sessions/{id}` and `POST /sessions/{id}/renew` release and extend leases; `GET /health` reports occupancy. Idle leases expire after 30 minutes. The service refuses new sessions at 20 (409 `pool_full`), when the runtime reports under 30 GB free (503 `low_disk`), and when Docker fails (it never leases blind). Every endpoint, including `/health`, requires a bearer token compared in constant time. Docker is reached only through `DockerRuntime`; a `FakeRuntime` with the same interface drives the tests, so CI needs no Docker.

Validation: `python3 -B -m unittest discover -s ops/browser-pool -p test_pool_service.py` (18 tests, pass; see run result). `platform/ocean-os/ops/README.md` gains the browser-pool section and `platform/ocean-os/AGENTS.md` its test command.
