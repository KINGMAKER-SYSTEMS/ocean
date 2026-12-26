time:      [23:10] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/what-was-put-off
type:      [feature-request]
area:      [frontend]

What was put off in the clients. GET /v1/status has a sentence for each problem; the terminal counts them in its bottom row and shows them with /status, together with what takes up the disk, and the web app shows one line that can be dismissed. Commands in the background are listed and stopped in the web app, below the chat and among the running work, and in an editor over ACP with /jobs; GET /v1/jobs takes running=true. A room message goes out under one id until the room shows it, so leaving the page before the answer no longer leads to a second one, and a refused message says why. The web app had no way at all to take back a turn, only the routes were known to be missing in the proxy: it has /rewind now, with the plan of the daemon. Coding plans adds and signs out backup logins by name, also in the desktop app. A connected device asks for none of this, because the door refuses it. Validation: Clippy for the whole runtime workspace and the web app, also for wasm32; the tests of ocean-tui, ocean-acp, ocean-agent-sdk, ocean-surface-ui and ocean-surface-proxy; those of the daemon for jobs and status; the desktop crate on macOS; docs-check; and a real Chrome against the real daemon with the fake provider and the real proxy, where the answers for a running command, a plan and the providers were made up.
_________________________________________________________________________________
