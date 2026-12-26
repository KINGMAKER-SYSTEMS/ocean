time:      [05:20] [12-26-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/native-runs-in-the-open
type:      [review]
area:      [backend]

Corrected what a review of the whole branch found. A turn whose caller hangs up or whose task panics now leaves its half answer, its steps and its pictures in the chat, because the guard of the turn keeps the session's lease until the end is saved. A command-line run that failed after a word but before a tool says why. A turn that goes on after a wait knows from its admission on that its message is saved, so a restart does not add it again. The rounds of a native run are counted by its record in the agent loop too, so a note of an earlier turn no longer ends a later one. Files below a folder with a random name keep their paths in the record. The conversation that Grok or Antigravity goes on with is kept in memory only: a chat that is put back from a copy would have brought an old one back. The help of a program is read while its status is asked, and the log says when Antigravity runs without the chosen effort. The queue test that failed on macOS waited for one quiet moment and then allowed no late end of a turn; it now waits until the dispatcher sleeps for half a second. Tests cover each point.
_________________________________________________________________________________
