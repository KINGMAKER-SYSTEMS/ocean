# Validate versioned subagent worker results

- worktree: factory/419-omp-wk01-define-schema-validated-4bbb83
- date: 2026-12-03
- time: 09:34 EST
- agent: codex (codex), studio, factory run ocean-419-4bbb83, attempt 2
- type: feature
- area: Ocean OS / ocean-subagents / OMP WK01 (#419)

The existing plugin collects opt-in v1 success, failure and validation-error results after daemon completion. It retains a bounded raw transcript artifact with each result, and follow-ups clear the old artifact while inheriting the format. The extension-owned contract preserves legacy text output and daemon control over sessions, tools and permissions. The port map and Ocean OS notice record the pinned Oh My Pi design reference.

Validation from `platform/ocean-os` uses `python3 -B -m unittest plugins/ocean-subagents/test_ocean_subagents.py -k structured -k manifest` and `python3 -B plugins/ocean-subagents/test_wire.py`. The unfiltered plugin test module requires loopback sockets, which the factory sandbox denied. Hosted CI and release integration are handled by the factory.
