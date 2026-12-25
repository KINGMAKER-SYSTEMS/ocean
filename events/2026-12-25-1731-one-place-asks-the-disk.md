time:      [17:31] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/notes-that-are-found
type:      [refactor]
area:      [backend]

What another reader found in the notes of local chats and in the wait for a disk that does not answer. That wait had a limit only where a turn looks for its saved notes. Before that, every turn, the list of chats, one chat and the list of projects looked at the folders of all registered projects without one, and opening a chat did so while it held the list of running requests, so one dead disk could stop the whole daemon. Now one function looks at a folder, on a thread of its own: what says nothing for 3 seconds is left out until it answers, one that has never answered beside one that hangs is not asked, and projects on other disks lose nothing. The notes that an agent with `local_only` saves in a room have the mark as well, so that an agent on a hosted model in the same room does not find them. A voice chat about a chat that stays on the owner's own computers is refused with 409, because its model would be told what the chat says; the web app shows the reason. AGENTS.md of both crates have the rules. Each new test fails without its change.
_________________________________________________________________________________
