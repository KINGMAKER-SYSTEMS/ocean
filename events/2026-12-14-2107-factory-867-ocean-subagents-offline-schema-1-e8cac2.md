time: 2026-12-14 21:07 UTC
agent: codex-rt (codex)
worktree: factory/867-ocean-subagents-offline-schema-1-e8cac2
type: repair
area: Ocean subagents offline state upgrade

Added an offline schema-1 converter for issue #867. The command checks the
daemon port and plugin processes, takes the state transaction lock, writes
a private backup, and atomically preserves the runs in schema 2. The plugin
lists migrated orphans as lost. The upgrade docs record the stop, migrate,
install, and start sequence.

Validation from platform/ocean-os:
- `python3 -B -m unittest plugins/ocean-subagents/test_ocean_subagents.py` — 65 passed, including the active-only list through the plugin and three refusal cases.
- `python3 -B plugins/ocean-subagents/test_wire.py` — passed.
- `python3 -m py_compile plugins/ocean-subagents/ocean-subagents.py` and `sh -n plugins/ocean-subagents/install.sh` — passed.
- `cargo xtask docs-check` — passed.
