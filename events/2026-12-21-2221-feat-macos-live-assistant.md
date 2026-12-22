time:      [22:21] [12-21-26]
agent:     [claude] [opus 5.6]
worktree:  feat/macos-live-assistant
type:      [bug-report]
area:      [agent-building]

Desktop assistant, second voice try on a laptop: "open Chrome" failed slowly. Fixed three general causes: apps are found by the words people use for them, an impossible command sent twice ends the task at once, and noise is never taken as an answer to a question. A short app name is also rated for risk as the app it opens. The planner's API key now goes only to the planner's server. Pilot suite 633 OK (3 skipped). Not yet tried by voice. A hosted planner is proposed to the owner and waits on their answer.
_________________________________________________________________________________
