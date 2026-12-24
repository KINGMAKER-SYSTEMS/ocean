# Make native grep safe for a shared daemon after review

- worktree: feat/search-engine-switch
- date: 2026-12-24
- time: 17:30 UTC
- agent: Claude Opus 5.6
- type: review
- area: ocean-os ocean-walker ocean-search ocean-runtime
- validation: the full suites of `ocean-walker`, `ocean-search` and `ocean-runtime` on macOS and Linux; the engine tests of `ocean-agent` on Linux; the suites of `ocean-walker` and `ocean-search` with Rust 1.88; clippy with warnings denied; the format check; `cargo xtask docs-check`; the 54 tests of the evaluation runner with a real daemon. The new tests fail when the old code is put back.

Two reviews of the `native` engine found cases in which one search could disturb others in the same daemon. They are fixed at their cause.

A search now asks whether it may go on before every 64 KiB of text, or longer line. Before, it asked only at a match, so a slow pattern that matched nothing ran on after the call was dropped or its 30 seconds were over. Each search has its own threads. Before, all searches shared four, and one that hung on a dead network folder held up all later ones. One search holds at most 250,000 lines and 32 MiB of found text, a quarter of what it could hold before. Files with more matches than their share are read twice, as before, and nothing is lost.

The walk through the folders no longer calls itself for each level. A very deep folder tree could overflow the stack, which ends the daemon, and each level kept its own read buffer. The open folders now wait in a list and share one buffer. A new test fixes the order of visits and errors around links, loops and closed folders; it passes with the old walk too.

A file that is deleted or replaced while a search runs counts as `vanished` in `details.search` and no longer marks the result incomplete. In a glob, a backslash makes the next character count as itself, so `app/\[id\]/*.tsx` finds a folder named `[id]`. On Windows it still separates folders.
