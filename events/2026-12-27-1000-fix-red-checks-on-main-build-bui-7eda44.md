time:      [10:00] [12-27-26]
agent:     [ocean-claude] [claude-sonnet-5-5]
worktree:  factory/2783-fix-red-checks-on-main-build-bui-7eda44
type:      [fix]
area:      [ci, platform/ocean-os]

The Lint job failed on four security advisories. `cargo update -p zbus -p zvariant` moves zbus to 5.19.2, zbus_macros to 5.19.2, zvariant to 5.15.2 and zvariant_utils to 4.2.1, which clears RUSTSEC-2026-0724, -0740 and -0741. RUSTSEC-2026-0733 (eventsource-stream 0.2.3, panic on a leading byte order mark) has no patched release, so `platform/ocean-os/deny.toml` ignores it with the reason and the condition for removal. Validation: `cargo deny check` in `platform/ocean-os` (0.22.3): advisories ok, bans ok, licenses ok, sources ok; `cargo check --locked -p ocean-hands`.
_________________________________________________________________________________
