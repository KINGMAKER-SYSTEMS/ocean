# #721 — daemon skill fixture uses exact-case identity
- date: 2026-12-11
- time: 09:12 UTC
- worktree: factory/721-compose-project-skill-snapshots-b07bfb
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: repair
- area: ocean-daemon Longhouse skill fixture
#721 made the exact case-sensitive frontmatter name the skill identity, so the fixture's `duplicate`/`Duplicate` pair became two distinct skills and its ambiguity assertion failed in CI. The second manifest now repeats `duplicate` exactly; no production code changed.
Validation: exact daemon test (1 passed), six neighboring skills query/fetch and project-command tests, longhouse prepare::tests (50 passed), scoped rustfmt, docs-check and git diff --check passed.
