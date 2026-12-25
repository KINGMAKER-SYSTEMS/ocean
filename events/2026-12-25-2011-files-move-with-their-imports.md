time:      [20:11] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/safe-edits
type:      [feature-request]
area:      [backend]

Two more things that an agent can ask of a language server (issues #443 and #444). `rename_file` gives a file another name and changes the imports that name it, all of it or nothing: the server says which imports change, and the texts and the move are saved in one call that puts everything back when a part of it fails. A server that cannot say this gets no move, and an answer without imports says that the server may only be unable to tell. `fixes` lists what the server offers as numbered differences: repairs for a line or a symbol, or the imports and the formatting of a file. `apply` writes one of them by its number, only while its files are as they were shown. A command that a server offers is never sent back to it. Every change of a server, the rename of a symbol included, is now counted in the text that is on the disk, because the question is asked again for files that the server had not been sent, and none may reach out of the project. The undo record hears both names of a moved file; before, taking such a turn back would have lost it. Texts for one and the same place are now put in the order in which the server gave them. Checked with the in-repo fake server on Linux and macOS, and once by hand on a Linux build machine with the real rust-analyzer and typescript-language-server.
_________________________________________________________________________________
