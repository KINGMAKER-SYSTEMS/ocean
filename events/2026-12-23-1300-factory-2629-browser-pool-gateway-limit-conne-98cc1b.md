# Limit unproven gateway connections per address

- worktree: factory/2629-browser-pool-gateway-limit-conne-98cc1b
- date: 2026-12-23
- time: 13:00 UTC
- agent: claude (Claude claude-haiku-5-5)
- type: fix
- area: ocean-os ops/browser-pool gateway (#2629)
- validation: `cd platform/ocean-os && python3 -B -m unittest discover -s ops/browser-pool -p test_gateway.py` (28 tests, 1 skipped on hosts without a 127.0.0.2 loopback alias)

The gateway now counts connections from one address that have not yet shown a valid capability and refuses past `MAX_UNPROVEN_PER_ADDRESS` (16) with a 503. Proven connections are not counted, and the total `MAX_CONNECTIONS` cap is unchanged. A refused connection frees its slot at once, and a closed unproven connection frees its place for that address.
