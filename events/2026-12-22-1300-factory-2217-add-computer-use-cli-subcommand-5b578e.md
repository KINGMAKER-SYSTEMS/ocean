# Add computer-use CLI subcommand, real-model adapter and run doc

- worktree: factory/2217-add-computer-use-cli-subcommand-5b578e
- date: 2026-12-22
- time: 13:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: feature
- area: ocean-os ops ocean_eval computer-use (#2217, part of #2198)
- validation: `python3 -B -m unittest discover -s ops -p test_ocean_eval.py -k ComputerUse` from platform/ocean-os; `python3 ops/ocean_eval.py computer-use --agent stub` prints the table and exits 0.

`ocean_eval.py` gains a `computer-use` subcommand with `--agent stub|daemon`, `--tasks`, `--only`, `--out`, `--daemon`, `--endpoint`, `--model` and `--timeout`. The stub path runs in CI with no model; the daemon adapter drives each task through a disposable daemon session and scores from the turn trace, a page read-back turn and the task working directory. `docs/OCEAN_COMPUTER_USE_EVAL.md` documents both paths. No real-model results are claimed; the browser crate and tools are unchanged. CI workflows are untouched because they do not run the ops Python tests.
