# Direct unit tests for `edit_distance` in tool_hints

- worktree: factory/2402-ocean-runtime-tool-hints-rs-unit-98d75c
- date: 2026-12-22
- time: 00:25 UTC
- agent: ocean-glm (Ocean glm/glm-5.3-flash)
- type: test
- area: ocean-os ocean-runtime tool_hints (#2402)
- validation: `cargo test -p ocean-runtime --lib edit_distance` (2 new tests pass); `rustfmt --check` on the file; `cargo clippy -p ocean-runtime --lib` clean.

Issue #2402 reported that `edit_distance` in `crates/ocean-runtime/src/tool_hints.rs` was only exercised indirectly through `closest_tool_names`. Added two tests in the file's existing test module that call `edit_distance` directly: empty/equal strings (`""` vs `""`, `""` vs `"abc"`, `"abc"` vs `""`, `"abc"` vs `"abc"`), symmetry (`kitten`/`sitting` both directions), and char-not-byte counting (`café` vs `cafe` → 1). Test-only change, no production code touched.
