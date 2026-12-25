time:      [02:50] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/saved-queue
type:      [feature-request]
area:      [backend]

Work for a busy session or a full daemon was refused, and every part of Ocean retried in its own way. Messages can wait in the table now. One task, the dispatcher, starts the oldest one of each session that has nothing else to do, through the admission of every other turn and with the settings and the tool list that were saved with it. It leaves four turn slots to people, lets a person who is faster have the session, and ends a message with the reason when it can never start. A message can have a deadline and an earliest start. A cancel, a deadline and an interruption take everything beneath a message along, saved in one transaction, and POST /v1/messages/{id}/cancel and POST /v1/messages/cancel do that for programs. No route queues anything: a busy session still answers 409 and a full daemon 429. Nothing in Ocean queues work yet either; helpers and room mentions will.

Nothing polls. The dispatcher sleeps until a message is queued, stopped or over, until the nearest deadline or start, and, while a message waits for one, until a session or a turn slot is free. A session can be busy without a turn, for example while it is compacted, so the lease itself tells when it is given up, and the turn limiter does the same for its slots. Tests count how often the dispatcher looks at the table and fail when it wakes without a reason. Three choices are not in the plan: a queued turn is unattended like a resumed one, so nothing in it waits for an approval that nobody can give; a chat that a restart cut off goes on with its own turn before a queued message; and removing a connected device stops only what it sent, not all that the chat waits for.

Checked on Linux with Clippy for ocean-store, ocean-agent and ocean-daemon, their tests, and soak_faults with a real daemon: kills with queued messages, a deadline that passes while no daemon runs, and cancels that race the end of a turn.
_________________________________________________________________________________
