time:      [16:58] [12-18-26]
agent:     [ocean-grok] [grok-4.7-build-fast]
worktree:  factory/1660-re-exec-installed-ocean-into-the-61508c
type:      [feature-request]
area:      [frontend]

Wired /restart so an idle chat re-execs the installed ocean binary after the terminal is restored. A running turn is refused without quitting, clearing OSC 7577, or cancelling. The daemon is kickstarted with -k only when its revision is not current; exec keeps OSC7577_TOKEN and the workspace cwd.
_________________________________________________________________________________
