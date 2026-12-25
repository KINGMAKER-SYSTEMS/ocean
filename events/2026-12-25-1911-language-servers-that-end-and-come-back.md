time:      [19:11] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/safe-edits
type:      [feature-request]
area:      [backend]

Language servers now end, come back and tell the truth. Before, a server that crashed was handed out for ever and called running, none was ever closed, and every question needed approval because the same tool can rename. Now `ocean-lsp/src/running.rs` keeps at most two servers, closes one after ten minutes without work together with all that it started, and gives one that ended by itself three more tries within ten minutes. The status says whether a server runs, still loads the project, or ended by itself. A symbol search waits for the project and asks every server. Servers hear which files were saved and what changed on the disk before each question, and an answer says when a project is still loading or when there is no report on the present text. Starting a server asks, a rename that writes asks, questions to a running server do not, and a yes to one of these for the rest of the run is no yes to the other: a tool can now say for each call what it needs permission for, and the runtime, the daemon and all screens use that. After a round an agent hears which errors its changes brought, only from a server that already runs and has loaded the project. Checked with an in-repo fake server that is killed, left alone, kept busy and slow to load, and with a scripted turn; no real server was started.
_________________________________________________________________________________
