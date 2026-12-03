time: [16:48 EST] [2026-12-03] America/New_York
agent: [ocean-glm] [factory run ocean-304-8da4af, attempt 3]
worktree: [factory/304-longhouse-skill-loader-reads-blo-8da4af]
type: [fix]
area: [ocean-longhouse]

Issue #304, PR #577. Review follow-up to the block-scalar skill loader fix
(attempts 1–2). The malformed-`skill.yaml` recovery sliced the document at
`Location::index()`, but libyaml reports that number as a count of characters
before the error, so on a document with multi-byte text it is not a byte
offset: a wide `name:` line pushed the cut above the whole header and the
skill vanished from the index. Recovery now cuts by the error's 1-based line
number (`Location::line()`), which is character-width independent. Added a
regression case with a multi-byte name ahead of a body-level YAML error.

Validation from `platform/ocean-os`:

- `cargo test -p ocean-longhouse --lib prepare::` passed 38 tests, 1 ignored.
- `cargo clippy -p ocean-longhouse --all-targets --no-deps -- -D warnings` and
  `cargo fmt -p ocean-longhouse -- --check` passed for the changed crate.
  Workspace-wide `cargo fmt --all -- --check` and clippy flag pre-existing
  drift in `ocean-daemon/src/main.rs` and `ocean-hashline` that this change
  does not touch.
