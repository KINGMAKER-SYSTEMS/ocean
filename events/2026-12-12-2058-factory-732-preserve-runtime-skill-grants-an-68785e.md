# Runtime skill grants and complete project listings (#732)

- date: 2026-12-12
- time: 20:58 UTC
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- worktree: factory/732-preserve-runtime-skill-grants-an-68785e
- type: safety repair
- area: ocean-agent project snapshots; ocean-daemon advisory skill adapters

Advisory HTTP adapters receive only the runtime-captured configuration directory;
turn preparation uses that same directory and reloads grants per request. Any
incomplete granted-source listing withholds all combined project candidates,
retaining native definitions and existing fixed diagnostics/lookup semantics.

Validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon project_compat_skill_ -- --test-threads=1`
failed before repairs (9 passed, 3 regressions failed), then passed all 12 tests.
Focused adapter/agent checks, formatter/lint and required builds follow this entry.
No workflow, schema, service, deployment or held-history changes. Independent
final-head approval and upstream reconciliation (including newer #841) remain
with the coordinator; this entry claims neither independent approval nor merge.
