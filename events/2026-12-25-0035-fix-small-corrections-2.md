time:      [00:35] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  fix/small-corrections-2
type:      [bug-report]
area:      [backend]

What an independent reader found after chats began to keep every message. A picture counts as about 4,000 tokens now, whatever its size, so nothing limited the bytes of a request any more: eight photos of 1.4 MB made one of 11 MB, a login hub refuses more than 8 MiB, and every later turn of that chat would have failed the same way. The pictures of one request now have 15 MB together, and 5 MB through a login hub. Above that the oldest ones get a note in their place, in one step down to half the limit, so that the start of the request, and a provider's cache of it, stays the same between two steps. The chat keeps them, and the newest is always sent. A picture that is left out is not copied for it either. The helper plugin asks for the newest 200 messages of a chat instead of the whole record. The operator guide and OPERATIONS say that chats only grow, how to see and free the room, and what a large chat costs in the copies. The tests of ocean-agent compile when they are built alone.
_________________________________________________________________________________
