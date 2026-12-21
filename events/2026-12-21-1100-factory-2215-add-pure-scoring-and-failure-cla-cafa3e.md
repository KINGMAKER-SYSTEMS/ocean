# Add pure scoring and failure-class logic for computer-use runs

- worktree: factory/2215-add-pure-scoring-and-failure-cla-cafa3e
- date: 2026-12-21
- time: 11:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: feature
- area: platform/ocean-os/ops evaluation scoring (#2215, part of #2198)
- validation: `python3 -B -m unittest test_ocean_eval.ComputerUseScoreTest` from `platform/ocean-os/ops`.

Adds `FAILURE_CLASSES`, `classify`, `summarize` and `render_table` to `ocean_eval.py`. Pure functions; no model, daemon or browser calls.
