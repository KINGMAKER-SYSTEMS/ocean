# Client texts have the same bytes everywhere, and switch lines say something

- worktree: feat/client-texts
- date: 2026-12-24
- time: 18:08 UTC
- agent: claude (opus 5.6)
- type: review
- area: ocean-os client texts and names (ocean-core, ocean-agent, ocean-tui), documents
- validation: `cargo test --locked --no-fail-fast -p ocean-core -p ocean-agent -p ocean-tui`; `cargo test --locked -p ocean-daemon harness_profile`; `cargo test --locked -p ocean-daemon --test soak_faults`; `cargo xtask docs-check`; `cargo clippy --locked --no-deps` on the three changed crates (six findings in ocean-tui, all on lines that are also on main). With the texts turned to CRLF two `clients::` tests fail; a checkout with `core.autocrlf` keeps LF now.

The client texts are compiled in from Markdown files, and a Windows checkout could turn their line ends into CRLF: another text and another `client_profile.hash` than elsewhere. `.gitattributes` pins them to LF and a test says so. The "surface switch" line prints flags only, so it is now left out between two clients with the same flag, such as `factory-console` and `agentsworld-chat`; the new client's text still arrives. The terminal's resume picker takes the number of typed messages from the daemon, where it used to store 0, so a chat that a restart renamed is tagged as in the daemon's list. Four programs of this repository had no row in `ocean_core::clients` and were told that they are new to Ocean: `ocean-subagent`, `ocean-imessage`, `grokbot` and `crew-demo` have one now, with a short text. Their chats stay where they were in the lists. Documents that named the removed profile sources point to the table.
