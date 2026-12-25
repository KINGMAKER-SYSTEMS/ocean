time:      [11:38] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/status-and-space
type:      [feature-request]
area:      [backend]

Ocean now says whether everything is all right and what takes up the disk space. `ocean doctor` has one line for each kind of data with its size, its folder and what deletes it, and `GET /v1/status` answers with the same without folders, next to the codes for what is wrong. Everything that Ocean deletes by itself (copies, undo record, output of jobs, downloads and private folders of browsers, long tool results, programs and build of the updater, logs) has one limit together, 10 GB or `[storage] limit_gb`. Above it the build of the updater goes first, then the oldest of everything, step by step. Never the newest copy, what the last day changed, a job that runs or that its chat has not read, or a file that Ocean did not make; chats, notes and rooms do not count. The daemon looks once an hour, off the async threads and with a break after each folder. Below 5 GB of free space it makes one copy a day. New codes in `problems`: `disk-low`, `storage-limit` and `delete-guard-broken`. The weekly clean-up of jobs now leaves folders alone that only look like one of its own. 208 routes. Checked: Clippy with and without `legacy-chromium`, docs-check, the tests of ocean-store, ocean-cli, ocean-runtime, ocean-agent and ocean-daemon on Linux, one of them on a small disk that was really full, and the new ones on a Mac.
_________________________________________________________________________________
