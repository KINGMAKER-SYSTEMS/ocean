time:      [10:36] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/terminal-story
type:      [feature-request]
area:      [frontend]

A chat that is opened again in the terminal shows what the live one showed, and not only its words: a closed card for every tool call with its result, the change of every edit, the error or stop that ended the last turn, and one grey line each for a switch to another login or model, for a job that ended, for changes that were taken back and for a summary. The daemon says these lines in the bounded read of a session, worded by the same functions as in the live chat, and saves a switch of login or model with the session, because no message tells of it; an older version ignores that field. GET /v1/sessions/{id}/sync?limit= sends the newest messages with their calls together with the place in the events that they belong to, and with running=true also while a turn runs, so that a running chat opens with what it has finished and shows no call twice. The terminal asks the daemon first and reads the text of the session file only when none answers. The first line says how many earlier messages there are, and PageUp loads them. A chat of more than 65,535 rows ends with its newest line again. Checked with Clippy and the tests of the terminal, the daemon, ocean-agent, ocean-runtime, ocean-core and ocean-agent-sdk.
_________________________________________________________________________________
