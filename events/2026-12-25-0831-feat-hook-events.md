time:      [08:31] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/hook-events
type:      [feature-request]
area:      [backend]

See which hooks ran, test one, and read how to write one. When a hook stops something or fails, the terminal and editors show one line about it, from the new event hook_ran. GET /v1/hooks lists the hooks, the mistakes in their settings and the last 200 runs, and ocean hooks log prints those. ocean hooks list shows what is in ocean.toml, and ocean hooks test runs one hook for something made up and says what Ocean would do; --with changes what the hook gets. The event, the route and the log of the daemon name a hook and say in fixed words how it failed, but never have its command, an argument or what it printed. A hook without a name is therefore now called by its event and place, such as Stop#1, and the reason for an action that a failed hook stopped no longer quotes the hook's output. docs/HOOKS.md says how to write a hook, test it and see its runs. Checked with the tests of ocean-hooks, ocean-agent-sdk, ocean-runtime, ocean-agent, ocean-cli, ocean-acp, ocean-tui and ocean-daemon, and with docs-check.
_________________________________________________________________________________
