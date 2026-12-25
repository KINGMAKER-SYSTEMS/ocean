time:      [20:41] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/native-runs-in-the-open
type:      [bug-report]
area:      [backend]

A turn that failed or was stopped in the middle of a reply lost the text that everybody had watched appear, and the next message went out without it. Its last 16,000 characters now stay in the chat as an answer that says it was cut off, also when a Room or an old route drops the turn; a reply that the provider declined is still dropped. A turn that ended before its first request, because its disk or its model was still asleep, no provider was ready or a hook refused it, could leave out the person's own message. Every ended turn now saves it once, with its pictures, in a new chat too. A model reads it later only if no hook would have had to look at it first and the chat's mark for the owner's own computers is settled; otherwise people see it and no request holds it. What Antigravity, Grok and Cursor say about a spent quota, a balance or a missing sign-in now rests that route in the one health file until the stated reset, so it is no longer offered as ready. User messages in a row go as one to a server of the operator, because some chat templates refuse two. A voice call's turn is admitted like every other and is not continued after a restart. Checked with Clippy and the tests of the five crates.
_________________________________________________________________________________
