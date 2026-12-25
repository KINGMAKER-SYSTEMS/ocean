time:      [10:35] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/one-worker-per-message
type:      [review]
area:      [frontend]

Second correction after a review of the one worker for each message. When Ocean said that the turn of a message had ended, the app stopped waiting before it had loaded the chat. The end of the waiting is the sign to read the last reply aloud, so the app could read an older reply, and never read the new one. Now the waiting ends with the load, together with the new transcript. If the load fails, the app stops waiting then, and after 30 seconds at the latest, also when a newer load has taken over and fails. The next message that the person sends has a waiting of its own, which this limit does not end. When a message has got no reply, the app reads nothing and sends no "Turn complete" notice. The tests load the chat through the real code now, not through a copy of it.
_________________________________________________________________________________
