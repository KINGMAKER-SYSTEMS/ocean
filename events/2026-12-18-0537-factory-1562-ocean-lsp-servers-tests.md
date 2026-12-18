# LSP: unit-test servers `server_for_file`

- worktree: factory/1562-ocean-lsp-servers-rs-unit-test-s-3099d9 (off main 8f8ddb4e)
- date/time: 2026-12-18 05:37 UTC
- agent: glm-rt (Claude Code sonnet, factory run ocean-1562-3099d9)
- type: test
- area: platform/ocean-os/crates/ocean-lsp/src/servers.rs

- Issue #1562: `server_for_file` had no direct tests. Added four tests to the existing
  `#[cfg(test)]` module plus a `detected` helper that pairs the static SERVERS defs with
  distinct dummy roots: `src/main.rs`/`a.tsx`/`a.mjs` match rust-analyzer and
  typescript-language-server with the root paired in `detected`; `Makefile` (no extension)
  and `a.txt` (unknown extension) → `None`; `script.py` → `None` when pyright is not in
  `detected` (and an empty table matches nothing); a non-UTF-8 extension (`a.\xffrs`,
  unix-gated via `OsStrExt`) → `None`. Test-only, no production code touched.
- Validation (rt-server-2, Linux, cargo): `cargo test -p ocean-lsp` → 13 passed, 0 failed,
  1 ignored; `cargo test -p ocean-lsp servers` → 5 passed, 0 failed;
  `cargo fmt -p ocean-lsp -- --check` clean; `cargo clippy -p ocean-lsp --tests` clean.
