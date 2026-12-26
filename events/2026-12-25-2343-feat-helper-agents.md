time:      [23:43] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/helper-agents
type:      [refactor]
area:      [agent-building]

The older ways to start a helper are gone: the plugin `ocean-subagents`, the crew demo, and `POST /v1/subagents/spec` with `subagent.rs`, which described a helper that nothing started. No program in `platform/`, `apps/`, `packages/` or `tools/` called them. When the daemon starts, before it starts any plugin, it removes the installed plugin and its agent `ocean-subagent-worker`, so every way to update Ocean does it. A file goes only if its SHA-256 is one of a version that main once had; one that somebody changed stays with its folder, and the log names it. The results of the old helpers in `runs.json` are not touched. A person can run `ops/archive_subagent_runs.py`, which writes them to a second file without the secret of each run and prints counts only. Helpers that change files are gone with the plugin until Ocean's own may do that. Checked with a real daemon in a temporary home, with the real files of the plugin, and with the tests of the daemon, the agent, Longhouse and the scripts.
_________________________________________________________________________________
