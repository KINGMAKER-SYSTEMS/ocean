# Unit tests for ocean-extension id gate and manifest loading

- date: 2026-12-13
- time: 05:11 UTC
- worktree: factory/905-unit-test-ocean-extension-valida-f7ab6d
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: test
- area: platform/ocean-os (crates/ocean-extension)

Issue #905 asked for direct tests of `validate_extension_id` and
`RawOceanExtensionManifest::from_path`, which until now were only exercised
indirectly through full manifest validation. Added five integration tests to
`crates/ocean-extension/tests/manifest.rs`: accept and reject tables for
`validate_extension_id` (empty, trailing/leading dot, empty label, uppercase,
whitespace, embedded `/` and `\` separators inside an otherwise valid
two-label ID, `..`, non-ASCII, embedded space), and
`from_path` cases for a valid temp-file manifest, a missing file (`Read`
error), and a file with unknown fields (`Parse` error).

Validation: `cargo test -p ocean-extension` (18 passed), `cargo clippy -p
ocean-extension --all-targets -- -D warnings`, `cargo fmt -- --check`.
