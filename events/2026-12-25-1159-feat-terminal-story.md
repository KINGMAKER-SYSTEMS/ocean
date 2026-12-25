time:      [11:59] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/terminal-story
type:      [feature-request]
area:      [frontend]

A question for a permission says what the call does, "Run in ~/dev/app", "Change src/a.rs, +12 −3" or "Open example.com", and shows all of it, an edit as one diff. The terminal offers three answers: Ctrl-Y once, Ctrl-R for every call of that tool until the run ends, where that counts, and Ctrl-N, after which a sentence for the agent can be typed. Every yes now counts only when the whole card has been on screen for a second, not only for the calls that need a person. Editors get the same title, diff and three answers. While its window is not in front, the terminal that started the turn calls once for each question, with the bell and, in terminals known to show it, a desktop alert with the title of the chat; `[alerts]` switches each off. One question makes one alert: where the hook of `ocean hooks add tell-me` hears of it on the same computer, the hook speaks and the terminal is silent. Checked with Clippy and the tests of the crates, with the bridge over stdio against a stub daemon, and with the real program in a terminal: a command of 60 lines has to be scrolled before a yes, the bell rings once, and each of the three answers reaches the daemon.
_________________________________________________________________________________
