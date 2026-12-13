# Unit tests for ocean-cli extension scaffolding and validation

- date: 2026-12-13
- time: 05:15 UTC
- worktree: factory/911-ocean-cli-extension-author-rs-un-88599a
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: test
- area: platform/ocean-os (ocean-cli `extension_author.rs`)

Issue #911: `init` and `validate` in `crates/ocean-cli/src/extension_author.rs`
had no tests, so `ocean extension init` scaffolding and
`ocean extension validate` could break without CI noticing. Added a
`#[cfg(test)]` module with six tests using `tempfile::TempDir` (already a
dev-dependency, no Cargo.toml or lockfile change): scaffolded files exist and
carry the substituted name and crate name; validate accepts a fresh scaffold
once an executable stands in for the built entry binary; validate rejects a
missing manifest, an unparseable manifest, and a well-formed manifest with no
tools; init refuses an existing non-empty target and rejects invalid names (each
invalid-name case uses a fresh destination and asserts no directory is created
and the error is the name-validation diagnostic; the missing-manifest case
creates the stand-in entry first and asserts the error names `plugin.toml`).
No production code touched — 92 added lines, one file.

Validated on the exact head with
`cargo test -p ocean-cli extension_author` (6 passed, 0 failed) plus
`cargo fmt --check` and `cargo clippy -p ocean-cli`, both clean for this crate.
