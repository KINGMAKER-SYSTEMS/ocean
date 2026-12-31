time:      [12:00] [12-27-26]
agent:     [ocean-claude] [claude-sonnet-5-5]
worktree:  factory/2803-ocean-eval-count-each-task-s-gre-05fcde
type:      [feature]
area:      [platform/ocean-os/ops]

`ocean_eval.py computer-use` now counts, per task, `grep` tool calls (`grep_calls`) and `bash`/`shell` calls that run a search (`shell_searches`, detected by the new `ops/search_count.py`: grep, egrep, fgrep, rg, ag, ack, find, git grep, also after pipes, `&&`, `;` or `cd ... &&`). `parse_trace` returns both, `result_row` and `summarize` carry them with totals, per-task averages and the `search_engine`, and `render_table` plus `summary.json` show them. `computer-use` gained `--search-engine classic|native`, passed to the daemon as `OCEAN_SEARCH_ENGINE`. The daemon and the default engine are unchanged. Validation: `python3.13 -B -m unittest discover -s ops -p test_ocean_eval.py`.
