time: [09:44] [11-12-26] EST
agent: codex (codex), local factory run ocean-721-b07bfb, attempt 4
worktree: factory/721-compose-project-skill-snapshots-b07bfb
type: [bug report]: Fixed PR #735's valid collision finding by filtering cached home and project definitions together for supplied exact names, preserving Ocean/repo precedence and native-cache contents.
area: [backend], [testing]: Reproduced the regression before fixing it; covered Codex/Spawner/triple collisions, case identity and cold/warm replacement/removal. Updated crates/AGENTS.md; parent devlogs unchanged because ownership and hierarchy are unchanged. Independent review found no further issues.
validation: `cargo test --locked --offline -p ocean-longhouse --lib prepare::tests` — 50 passed, 1 host-dependent ignored; `cargo check --locked -p ocean-daemon --tests` — passed with existing warnings.
checks: `cargo clippy --locked --offline --no-deps -p ocean-longhouse --lib --tests -- -D warnings`, scoped rustfmt, `cargo xtask docs-check`, and `git diff --check` passed.
