# Test RawOceanExtensionManifest::validate_metadata rejections

- worktree: factory/2102-ocean-extension-unit-test-rawoce-953cab
- date: 2026-12-20
- time: 13:00 EST
- agent: ocean-claude
- type: test
- area: ocean-extension (#2102)
- validation: `rustfmt --check` on the new file and `cargo test -p ocean-extension --test validate_metadata` passed (5 tests).

New tests/validate_metadata.rs calls validate_metadata directly: UnsupportedSchemaVersion, IncompatibleHost (and host == min accepted), cross-kind DuplicateResourceId, and InvalidResourcePath for `..` and absolute paths with no filesystem access.
