# Separate web fetch excerpt and body capture

- date: 2026-12-10
- time: 14:27 UTC
- worktree: factory/660-separate-web-fetch-excerpt-range-eaf251
- agent: codex (codex)
- type: fix
- area: ocean-runtime web_fetch

Distinguish decoded-body completion, overflow and interruption at the 2 MiB cap.
Report rendered UTF-8 byte ranges separately and mark previews producer-bounded;
no artifact publication or storage changes.

## Validation

- `cargo test --locked -p ocean-runtime --lib tools::web_fetch::tests`: 8 passed (loopback).
- Library Clippy and changed-file rustfmt passed; broader Clippy with `--tests` hit pre-existing E0382 in hashline_wiring.rs:775.
