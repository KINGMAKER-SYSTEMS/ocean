time: [04:53 EST] [03-12-26] America/New_York (09:53 UTC)
agent: [codex] [factory run ocean-434-763833, attempt 1]
worktree: [factory/434-omp-ui01-stabilize-streaming-mar-763833]
type: [implementation]
area: [ocean-tui] [OMP UI01]

Issue #434. The original renderer scanned the complete source and cached
pre-tail blocks by hash. Each historical entry's last block was parsed again
on redraw. The chat now keeps the styled output and link and image metadata
per Markdown entry. A complete blank line outside a matched backtick fence
advances the settled prefix. An unchanged entry skips parsing through EOF.
Ratatui wraps that output for the active viewport and the workbench handles
scrollback and selection as before.

Provenance: Ocean's existing W2 prefix-freeze implementation and the Oh My Pi
`markdown.ts` pattern in the port map, MIT, audited revision
`03c48d073bd4849726cc14750b5aecfa310bdf26` per Ocean OS `NOTICE.md`.
This change uses Ocean Rust code throughout and adds zero dependencies.

Validation from `platform/ocean-os`:

- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo test --offline --locked -j 2 -p ocean-tui -- shell::markdown::tests streaming_markdown_reuses_history_through_scrollback_and_resize detached_scrollback_stays_on_same_wrapped_row_during_growth doc_link stable_chat_selection_keeps_rows_seen_before_and_after_scroll preview_renders_unsaved_markdown_without_control_sequences` passed 30 focused tests.
- An instrumented comparison with the renderer from `72a2e720` replayed 12 post-warm redraws with 16 historical assistant entries and one growing entry. Markdown splitter input fell from 10,068 to 176 bytes and block renders from 204 to 8. The rendered lines matched on the fixture. These counts cover splitter and block-render work. Source comparison, cached span cloning and viewport wrapping also run.
- `cargo build --offline --locked -j 2 -p ocean-tui --release` passed. Locked
  package check, strict TUI Clippy, changed-file rustfmt, `xtask docs-check`,
  and `git diff --check` passed. The crate-wide formatter flagged existing
  formatting in `shell/slash.rs`.
- Fresh independent review covered chunk boundaries, cache invalidation, links, images and the chat and editor draw paths. It found no blocking issue.

AgentsWorld owns commit and PR integration. The post-merge TUI install and real
terminal smoke remain release steps.
