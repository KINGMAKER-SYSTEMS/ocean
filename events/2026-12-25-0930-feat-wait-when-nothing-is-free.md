time:      [09:30] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/wait-when-nothing-is-free
type:      [feature-request]
area:      [backend]

A chat in the terminal, the web app or on a connected device now waits when no provider can serve it because of a limit, and goes on by itself at the first reset, if that is less than a day away. The turn ends and its message becomes a waiting row in the message queue. The next turn asks only the round that nobody answered, adds no text to the chat and repeats no tool. The person sees until when it waits and can cancel it, let it go on now, choose another model, or write something else, which takes its place. The wait outlives a restart. It ends early when another chat got an answer from that provider or the person signed in with another account, and it does not depend on a clock that nobody sets or a computer that never sleeps. Repeated refusals wait longer each time, for a day in all. Programs get the refusal at once, now with the time at which to try again. Validation is in the pull request.
_________________________________________________________________________________
