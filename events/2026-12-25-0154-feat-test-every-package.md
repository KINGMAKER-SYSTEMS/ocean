time:      [01:54] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/test-every-package
type:      [gh-actions]
area:      [infra]

Two repairs before this lands, both found by an independent reader of the joined changes. The daemon's Mac job ran for every change to Ocean. GitHub gives the organization five Macs at a time and the job takes 17 minutes, so on days with more than 400 runs every pull request would have waited for hours. The scope step now asks for a Mac only where one may differ: the Swift integrations, ocean-hands, ocean-spawn, dependencies, and Rust code within 30 lines of a line for one system; 26 of the last 138 merges into Ocean by that rule. The verdict accepts the skipped job only when the scope step said so. The tests of the door for connected devices had never run on a Mac in CI and turned one run red: a program that is being started has a copy of every open socket for a moment, so a port that was just closed still takes connections. The tests ask for an answer now, and the door itself waits up to a second for its port, because turning access off and on again could fail the same way. The Mac job tests ocean-spawn too, which has code of its own for macOS.
_________________________________________________________________________________
