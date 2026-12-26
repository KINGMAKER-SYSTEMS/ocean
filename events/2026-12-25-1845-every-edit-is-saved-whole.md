time:      [18:45] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/safe-edits
type:      [refactor]
area:      [backend]

Gave the five tools that write files one way to do it, `ocean-runtime/src/tools/save.rs`. Before, `write`, `edit`, `hashline_edit` and a rename by a language server wrote straight into each file: a crash left half a file, a change that somebody made in between was lost, and a rename that failed in the middle stayed half done. Now the new text waits beside the file and changes places with it in one step, all files of a call are saved or none, and a file that is no longer as the tool found it is left alone. `edit` tries once more on the new text then, and `write` refuses a file that changed after the chat last saw it. A link that is swapped in between cannot lead a save out of its folder. What a crash leaves beside a file is in no tool's answer and no undo record, and goes later. `edit` also finds its place when only line ends or the spaces before them differ and one place fits, keeps the line ends of the file, names files of the same name when a file is missing, and answers that there is nothing to change instead of failing. The answer warns when an edit breaks the syntax of a file that was fine, when a file is generated, and when a hard link keeps the old text. Checked with tests that interfere at each step of a save, with a full disk, with folders that take no new files, and with processes that are killed while they save.
_________________________________________________________________________________
