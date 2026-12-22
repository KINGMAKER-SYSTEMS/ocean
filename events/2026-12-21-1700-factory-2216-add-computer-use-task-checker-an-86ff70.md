# Computer-use task checker and stub-model task driver

- worktree: factory/2216-add-computer-use-task-checker-an-86ff70
- date: 2026-12-21
- time: 17:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: feature
- area: platform/ocean-os/ops ocean_eval.py, test_ocean_eval.py, README.md (#2216, part of #2198)
- validation: `python3 -B -m unittest test_ocean_eval.ComputerUseDriverTest` in platform/ocean-os/ops.

Adds `check_task`, the `Agent`/`StubAgent` interface, an in-memory `StubEnvironment` and `run_task`, which enforces the step budget and a per-task deadline and returns the outcome dict `classify` consumes. The real-daemon agent adapter is left to the next task.
