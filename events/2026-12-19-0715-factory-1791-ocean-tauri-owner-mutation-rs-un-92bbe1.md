# Owner mutation route tests (#1791)

worktree: factory/1791-ocean-tauri-owner-mutation-rs-un-92bbe1
date: 2026-12-19
time: 07:15 UTC
agent: codex-rt (codex)
type: test
area: Ocean Surface / ocean-tauri

Expanded the existing owner mutation tests to check the rename variant and method,
both ID positions at the UTF-8 byte limit, encoded routes and rejected kinds.

Validation: rustfmt passed. Cargo stopped at glib-sys because pkg-config could
not find glib-2.0. All four route tests passed in an isolated rustc test harness
using the source parser, request type and segment encoder.
