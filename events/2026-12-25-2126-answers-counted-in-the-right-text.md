time:      [21:26] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/safe-edits
type:      [review]
area:      [backend]

Repairs after the review of this branch, and the present main merged. An answer of a language server counts only if the server had the text of the disk when it was asked, not when it answered: all chats share a server, and another one could tell it of a new text in between. A symbol is looked up when the server is ready and again for each try, because the line can be another one after a long start. A question to a language server is no longer recorded as a call that may write, so it holds up no undo record of another chat. A save that is taken back leaves a file alone that somebody has changed since, and says so. `edit` counts two places that overlap as two, and one that had nothing to change is no longer listed as an edit of the chat. `apply` of `lsp` names the file, so that a person, a hook and a rule about paths see it. When a hook asks a person about a call, the question also says that a language server would be started. A file that a crash left beside its target is not listed among the changes of a chat. Each has a test that fails without it.
_________________________________________________________________________________
