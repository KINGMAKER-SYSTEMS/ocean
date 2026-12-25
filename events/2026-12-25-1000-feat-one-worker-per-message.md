time:      [10:00] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/one-worker-per-message
type:      [review]
area:      [frontend]

Corrections after a review of the one worker for each message. When Ocean says that the message of the open chat does not run any more, the app stops waiting at that moment. Before, only the chat load that followed ended it, so a lost load left Stop without effect and every later message in the queue. If a repeated message turns out to be running, the app knows its turn before the load, so Stop and the end of the turn reach it. A message that somebody stopped on another screen while its chat was closed leaves the outbox like one in an open chat, and the chat no longer shows it twice. A message is saved only when something that is saved has changed: twice for an ordinary send, not about four times, which matters with a large photo. The model in the tests now reports an own stop that the app takes for somebody else's; the one rare order where that still happens is accepted and written down in the Surface guide. Each correction has a test that fails without it. Checked with the tests of the crate, Clippy for the host and for WebAssembly, a trunk build, and 100,000 random orders once.
_________________________________________________________________________________
