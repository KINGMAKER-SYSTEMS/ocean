time:      [01:14] [12-26-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/native-runs-in-the-open
type:      [feature-request]
area:      [backend]

Every turn on Grok or Antigravity started a new conversation of the program and sent the whole chat again. With `[native_cli] resume = true` in `ocean.toml`, a chat that a person leads now goes on with one conversation, and the program gets only the new messages. The setting is off, because nobody has measured what a resumed conversation costs and remembers. Ocean keeps the program's name for the conversation and a hash of route, folder, instructions and all messages as they were sent; if anything of that differs, the program gets the whole chat in a new conversation, so a text that is gone from the chat is in none that goes on. Each turn takes the conversation out of the saved chat before it starts, and only a run that says that it is done leaves one again. A program that refuses before it did anything is started once more with the whole chat; no other run is ever started twice. Jobs and Cursor always start afresh. The ten paid probes are written down as ignored tests with one command, and the operator guide has an empty table for their results; they were only run against scripts. Checked with Clippy, docs-check, the tests of ocean-protocol and ocean-agent, those of ocean-protocol about native programs on macOS too, and a test in which the real daemon talks to a script in the place of Grok.
_________________________________________________________________________________
