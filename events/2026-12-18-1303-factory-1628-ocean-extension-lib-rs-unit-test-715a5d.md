# Unit-test validate_resource_path_syntax in ocean-extension lib.rs (#1628)

- worktree: factory/1628-ocean-extension-lib-rs-unit-test-715a5d
- date: 2026-12-18
- time: 13:03 UTC
- agent: ocean-glm (factory run ocean-1628-715a5d, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-extension
- validation: `cargo test -p ocean-extension --lib` (11 passed) from platform/ocean-os;
  `cargo fmt -p ocean-extension --check` and `cargo clippy -p ocean-extension --lib` clean.

Added two tests to the lib.rs test module calling `validate_resource_path_syntax`
directly: relative-path inputs (`skills`, `a/b.md`, `./a`) return the path unchanged,
and lexical escape inputs (``, `/etc/passwd`, `../x`, `a/../../b`) return
`ExtensionManifestError::InvalidResourcePath` carrying the given `kind`, the `id`
(Some and None cases) and the offending path. No production code changed.
