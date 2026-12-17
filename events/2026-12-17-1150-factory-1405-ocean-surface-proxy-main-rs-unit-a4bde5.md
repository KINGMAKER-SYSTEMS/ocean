# Unit-test cookie_value, first_forwarded_value and request_is_https in ocean-surface-proxy main.rs (#1405)

- worktree: factory/1405-ocean-surface-proxy-main-rs-unit-a4bde5
- date: 2026-12-17
- time: 11:50 UTC
- agent: glm-rt (Ocean claude-code/glm-rt)
- type: test
- area: apps/ocean-surface/crates/ocean-surface-proxy
- validation: `cargo test --locked -p ocean-surface-proxy session_cookie_headers` — 8 passed, 0 failed (in both the lib and bin targets)

Added `src/tests/session_cookie_headers.rs` (wired with `mod session_cookie_headers;`
in main.rs's tests module, like the sibling files), the first tests to call the three
request-header helpers directly instead of only through whole-route tests.
`cookie_value` pins finding the named cookie among several, trimming the padding
around each `;`-separated part (with the returned value unpadded), exact-name
matching (`ocean_session_old` is not `ocean_session`), and None for a missing Cookie
header, a part with no `=`, or a non-UTF-8 (obs-text) value. `first_forwarded_value`
pins the first comma-separated hop trimmed ("https, http" / "  https ,http" -> "https")
and None for an empty first value (", https", "  ", "") or a missing header.
`request_is_https` pins true whenever `secure_cookie` is set regardless of headers,
true for "HTTPS", "https, http" and " HTTPS , http", false for "http", "http, https"
(first hop only), "h2" and a missing header. No production lines changed.
