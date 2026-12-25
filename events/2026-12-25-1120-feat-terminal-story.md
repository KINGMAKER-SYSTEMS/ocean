time:      [11:20] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/terminal-story
type:      [feature-request]
area:      [frontend]

The editor of the terminal no longer writes over what an agent changed. A tab remembers size, time and hash of its file. Saving writes a new file beside the old one, reads the old one again and renames, keeping the mode and following links; if the file is not the one that the tab knew, nothing is written and the editor asks: reload, keep mine, or show both. Keys of a person who still types answer nothing, a yes to one text does not cover a later one, and a file that was removed is written again only after a yes. A save that fails says why above the text until it works, and the tab stays unsaved. A tab without changes of its own reloads within a second. `/logout` lists the logins of Claude, Codex and ChatGPT that Ocean has saved, asks once, and says whether the provider confirmed; logins of other programs are named but not offered. The daemon's answer to a failed sign-out now has a sentence. Checked with Clippy and the tests of the terminal, of ocean-oauth and of the daemon's login routes, and with the real program in a terminal: a file that changes while it is open is reloaded, then asked about, shown side by side and saved.
_________________________________________________________________________________
