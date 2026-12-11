# #721 — resolve `crates/AGENTS.md` merge conflict with main (#734)

- date: 2026-12-11
- time: 09:48 UTC
- worktree: factory/721-compose-project-skill-snapshots-b07bfb
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: repair
- area: platform/ocean-os/crates (workspace index)

The #721 branch conflicted in `platform/ocean-os/crates/AGENTS.md` because
#734 landed first: both sides replaced the final paragraph of the project skill
compatibility bullet. The resolution keeps #721's index description (strict
bounded frontmatter, exact case-sensitive names, native precedence, fixed
diagnostics, composition over the native TTL cache) and keeps main's new
confined `project_skill_files` snapshot API bullet, which #734 appended below
it. Main's other index edits (the `ocean-agent` ownership row and the
`web_fetch` validation line) merged cleanly and are retained. No conflict
markers remain and no source code changed.

Validation: `cargo xtask docs-check` (PASS, 32 packages, 182 Markdown files,
257 local links); `cargo test --locked -p ocean-longhouse --lib prepare::tests`
(50 passed, 1 ignored); `cargo test --locked -p ocean-agent --lib project_skill`
(3 passed); six daemon skill query/fetch, project-compat, route-wiring and
Longhouse call-site tests (6 passed); rustfmt 1.97.0 `--check` on the three
touched Rust files and `git diff --check` passed.
