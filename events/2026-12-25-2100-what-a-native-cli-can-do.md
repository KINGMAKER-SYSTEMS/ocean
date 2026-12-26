time:      [21:00] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/native-runs-in-the-open
type:      [feature-request]
area:      [backend]

Ocean started Grok, Cursor and Antigravity with options that it only hoped the installed version knows, and learned the version only after a failure. It now reads `--version` and `--help` of each program on a thread of its own, once per file and modification time, and `/v1/models` lists in `native_cli_abilities` whether that version can resume a conversation, stop after a number of steps, take an effort, use tool servers, read several messages in one run and ask before it acts. No turn, list or start of the daemon waits for it, and a program that hangs is stopped after five seconds. An option that the installed help does not name is not sent: a run goes on without the effort or the streaming of single words, and any other missing option, the sandbox above all, stops the turn before the program starts and says which option and version it is. An unchanged file is asked again after ten minutes, because the Antigravity program of Homebrew updates itself behind a wrapper that stays the same. The help of Grok 1.0.116 and of Antigravity 1.6.1 are fixtures; Cursor is not installed here, so its help is not measured.
_________________________________________________________________________________
