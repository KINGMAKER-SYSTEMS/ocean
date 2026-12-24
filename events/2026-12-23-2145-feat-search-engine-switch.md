# Give grep a file filter, context lines, ignore case, and output by file or count

- worktree: feat/search-engine-switch
- date: 2026-12-23
- time: 21:45 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-runtime ocean-agent ocean-search
- validation: on macOS: `cargo test --locked -p ocean-search -p ocean-runtime -p ocean-agent` (1,376 passed, 3 ignored); clippy with warnings denied for these crates, except the tests of `ocean-agent`, which have six older findings; the format check; `cargo xtask docs-check`; the 54 tests of the evaluation runner with a real daemon. Each of 27 faults planted in the new code failed a test. A real daemon ran each new option on this repository, and the rows it showed were the same as those of ripgrep.

With `OCEAN_SEARCH_ENGINE=native`, the agent's `grep` has four new options. `glob` searches only the files that match it, `context` shows up to 20 lines before and after each match, `ignore_case` ignores case, and `output` lists files or counts matching lines. The description asks the agent to use the tool instead of `rg` or `grep` in the shell. Without the setting nothing changes. Tests now freeze both tool definitions, and check that a running daemon keeps the one it started with, so the start of a prompt changes only at a restart.

A match with its context is one record, so pages still count matches. A line near two matches is shown once, with the first. A record takes at most 10,000 bytes, half a page. A larger one loses the lines farthest from its match and says so, and the saved output keeps them. Without that limit, a large match would fit on no page and hide the matches after it.

Paths inside the session folder are shown relative to it, and `read` opens them. One line below the matches counts the links, binary files and files over 4 MiB that were skipped. When no file matches the glob, the result says so, because "(no matches)" alone reads as if the text were absent. A new option with a value that cannot be used is an error; ignoring it would give a wrong answer.

Two changes came out of measurements, with a release build on a busy Mac. `ResultWindow` now asks for the text that a page shows only when the record can still go there: 20 lines of context over 40 large logs took 0.3 s instead of 2.6 s. And the number of matches that a file may have before `native` reads it a second time now follows the context. A search of 256 logs with 146 matches each took 0.1 s instead of 0.25 to 0.37 s; `classic` takes 0.15 to 0.25 s.

A glob error of `ocean-search` now names the glob as it was given.
