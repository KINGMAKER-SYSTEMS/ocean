# Unit-test xml_escape in ocean-heartbeat main.rs (#1455)

- worktree: factory/1455-ocean-heartbeat-main-rs-unit-tes-aceb12
- date: 2026-12-17
- time: 15:00 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-heartbeat
- validation: `cargo test --locked -p ocean-heartbeat xml_escape` (1 passed),
  run from platform/ocean-os; `cargo fmt --check -p ocean-heartbeat` clean;
  `cargo clippy --locked -p ocean-heartbeat --tests` clean.

Added `xml_escape_escapes_all_five_entities_ampersand_first` to the existing
`#[cfg(test)]` module of `ocean-heartbeat/src/main.rs`, calling `xml_escape`
directly: a plain path stays unchanged; `&`, `<`, `>`, `"` and `'` each map to
their entity; pre-escaped input `&lt;` becomes `&amp;lt;` (pinning the
ampersand-first replace order so entity text is never double-decoded); a URL
query `?a=1&b=2` escapes only the `&`; and multibyte `ü&` escapes to `ü&amp;`.
No production lines changed.
