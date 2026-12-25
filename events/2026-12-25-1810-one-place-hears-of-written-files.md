time:      [18:10] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/safe-edits
type:      [refactor]
area:      [backend]

Made round listeners the only way to hear what a round did to files. Before, edit tools put a file into their result, and the loop passed it on to a mutation sink and to the undo record; the sink had its own kind of note, nobody used it, and a tool that failed half way had to tell the sink itself. Now a tool calls `ToolProgress::wrote` right after it has written a file, and every listener and the undo record hear of it at once, whether the call then succeeds, fails or is stopped. `ast_edit_apply` and a rename by a language server report their files too, so the undo record no longer counts a file that somebody else changed meanwhile as their work. A file whose write failed is reported as well, because a part of it may be there. What a round read is in the history that a listener gets, so nothing reports it a second time. Checked with new tests in ocean-runtime and ocean-lsp for failed and stopped calls, for two listeners in one note and for the undo record of each edit tool.
_________________________________________________________________________________
