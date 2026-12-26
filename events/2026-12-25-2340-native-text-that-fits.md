time:      [23:40] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/native-runs-in-the-open
type:      [feature-request]
area:      [backend]

Grok, Cursor and Antigravity got the system text of any other model: tools of Ocean that they do not have, and all the `AGENTS.md` files above the folder, which could take most of the 98,000 bytes that such a program reads. They now get a short text of their own that names no tool of Ocean. Instructions take at most half of the limit; a file without room is named by its path with "Read this first", and the files nearest to the folder stay. When older messages did not fit, only the log knew. A new event `notice` now tells the terminal, the web app and editors how many were left out, and a chat that is opened again has the same line, read from the record of the run. Antigravity gets the effort as `--effort` as well, when its help names that, beside the model name that holds it. In a made-up chat of 79 messages with 61,000 bytes of rules, the instructions went from 67,605 to 21,566 bytes and the messages that were sent from 20 to 50, in 97,142 and 97,303 bytes. Checked with Clippy, the tests of the crates that changed, those of the web app, and a test in which the real daemon talks to a script in the place of Grok.
_________________________________________________________________________________
