time:      [14:48] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/wait-when-nothing-is-free
type:      [refactor]
area:      [backend]

Joined the branch that lets a chat wait for its provider, keeps local chats local and gives the login hub keys of its own with the ones for hooks, jobs, rooms, usage, reopened chats and machines, and fitted them together. A turn that goes on after a wait does not run SessionStart and UserPromptSubmit again: a hook could have refused a message that it had let through hours ago. It takes a turn slot of people if a person had shown that the chat is theirs, so programs do not hold it up. Cancelling a wait, or writing something else, leaves the background commands of the chat alone, as stopping a turn does. The summary that a room gets on its own obeys the mark of a room that stays on its owner's computers. A request that the login hub lends leaves a row with the login that served it. A reopened chat that waits says so in place of "turn failed". The health level for messages is 6 now, because 5 already said something else. From the last review of the branch: a login that was renewed while a stand-in was at work is waited for, and a first turn whose own model is down does not wait out the hours of a stand-in's limit. The router has 211 routes.
_________________________________________________________________________________
