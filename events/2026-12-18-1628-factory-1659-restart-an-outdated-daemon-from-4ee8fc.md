time:      [16:28] [12-18-26]
agent:     [ocean-grok]
worktree:  factory/1659-restart-an-outdated-daemon-from-4ee8fc
type:      [feature-request]
area:      [backend]

Added a live-daemon restart beside autostart in ocean-tui. A current daemon is left alone. Launchd uses kickstart -k with the current uid. An unsupervised daemon SIGTERMs one listener on port 4780 and direct-spawns only after that port is free. Autostart still kickstarts without -k. No /restart command.
_________________________________________________________________________________
