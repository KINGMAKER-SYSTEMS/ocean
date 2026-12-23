# Count a picture at its real cost in history compaction

- worktree: factory/2635-count-a-picture-at-its-real-size-b142cb
- date: 2026-12-23
- time: 15:00 UTC
- agent: claude (Claude Haiku 5.5)
- type: fix
- area: ocean-os ocean-agent history compaction; ocean-runtime image cost rule (#2635)
- validation: `cd platform/ocean-os && cargo fmt -p ocean-agent -p ocean-runtime -- --check`; `cargo clippy --locked -p ocean-agent -p ocean-runtime` (clean); `cargo test --locked -p ocean-agent compact_` (27 passed, including the two new image tests); `cargo test --locked -p ocean-runtime a_local_route_counts_an_image` (passed). The fairly-counted-picture test fails with the plain JSON count.

`compact_history` and `compact_protected_split` now count history messages through `estimate_message_tokens`, which calls the runtime's `estimate_with_images(message, true, true)`. A sent picture costs its base64 length / 64, held between 1,500 and 4,096, instead of its base64 length / 4. The runtime's `image_tokens` and `estimate_with_images` are now public and re-exported. The plain JSON `estimate_tokens` remains only for tests.
