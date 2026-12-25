time:      [13:02] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/notes-that-are-found
type:      [feature-request]
area:      [backend]

What a job learned is offered to other chats only after its work was merged. The text for factory jobs now asks for up to three lines that begin with `lesson:` at the end of the last message. Ocean keeps them as notes of the job's project that nobody finds, no search, no list and no older Ocean, because their rows say that they are deleted. A new route with the owner's key, `POST /v1/memory/outcome`, says what became of the work. Merged, they are found like other notes and name the job and the commit; one that says what a note says already stays hidden. Dropped or taken back, nobody is told of them, or no longer. The job's own chat gets a note of the outcome at its end, which the model reads and no person sees. A lesson that somebody has edited or forgotten is left alone. `ingest.rs`, which nothing called and which wrote rows that no search finds, is gone, and with it the dependency on regex. Nothing sends the outcome yet: AgentsWorld has to. No model is called for any of this.
_________________________________________________________________________________
