time:      [22:11] [12-21-26]
agent:     [claude] [opus 5.6]
worktree:  feat/macos-live-assistant
type:      [bug-report]
area:      [agent-building]

Desktop assistant, first live voice use on a laptop: it spoke its replies, heard them through the laptop's microphone as new instructions, and looped. Fixed: silent unless --speak is given, its own voice and one-word noise are ignored (a stop word is not), and --no-captions keeps the screen clear except for questions, failures and reviews. More spoken phrasings run without the planner. The 2B model tried as planner gave only invalid commands. Pilot suite 631 OK (3 skipped). The fixed version has not been spoken to yet. No Skydive baseline.
_________________________________________________________________________________
