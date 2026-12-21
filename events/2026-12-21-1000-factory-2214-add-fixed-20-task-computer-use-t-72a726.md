# Add fixed 20-task computer-use task set and schema validator

- worktree: factory/2214-add-fixed-20-task-computer-use-t-72a726
- date: 2026-12-21
- time: 10:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: feature
- area: platform/ocean-os/ops evaluation fixtures (#2214, part of #2198)
- validation: `python3 -B -m unittest test_ocean_eval.ComputerUseTasksTest` from `platform/ocean-os/ops`.

Adds `eval-fixtures/computer-use/tasks.json` (20 tasks: 10 browser against static pages, 10 file tasks), the static `pages/` fixtures, and `validate_computer_use_tasks` in `ocean_eval.py`. No runner.
