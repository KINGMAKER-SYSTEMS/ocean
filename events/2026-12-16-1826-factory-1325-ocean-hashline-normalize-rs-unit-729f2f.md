# ocean-hashline normalize.rs utf8_char_len and has_bom unit tests (#1325)

- worktree: factory/1325-ocean-hashline-normalize-rs-unit-729f2f
- date: 2026-12-16
- time: 18:26 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5, AgentsWorld factory run ocean-1325-729f2f)
- type: tests
- area: platform/ocean-os/crates/ocean-hashline/src/normalize.rs

Added direct unit tests for utf8_char_len (known lead bytes for 1-4 byte chars,
agreement with char::len_utf8 across a sample of each width) and has_bom (true
for a leading BOM, false for empty, plain text, and a non-leading BOM). No
production code changed.

Validation: `cargo test -p ocean-hashline normalize::`; rustfmt --check on the changed file.
