time:      [22:15] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/native-runs-in-the-open
type:      [feature-request]
area:      [backend]

What Grok, Cursor or Antigravity did in a turn was visible while it ran and gone afterwards: the saved answer held only text, and a run that failed or was stopped left no sign of the files it had changed. The answer now holds a record of the run: the version, the effort, how the program ended, its last 200 steps with the one argument that says what each is about, and what a failed program said. The record is written while the program works, so a stopped run has it too; if no word came, the chat says that the reply was cut off. A chat that is opened again shows the steps like the calls of any other model, in the terminal and in the web app, without new code there, and after a failed run a line with the exit code and the first words of the error. Later turns on any route read which files were changed and which commands ran, at most 40 lines, and never the exit code or the error. Keys are hidden before anything is cut or saved, with the function that ocean-hands had; it now lives in ocean-core. The launch of a program is an event of its own and no longer counts as a step. A wake that ended before it began leaves no message in the chat. Checked with Clippy for the workspace and the tests of ocean-core, ocean-hands, ocean-protocol, ocean-runtime, ocean-agent, ocean-tui, ocean-daemon and ocean-cli.
_________________________________________________________________________________
