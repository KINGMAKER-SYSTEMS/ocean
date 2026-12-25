time:      [08:44] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/one-worker-per-message
type:      [refactor]
area:      [frontend]

Every message that the web app sends now has one worker that does one thing at a time. Before, Stop, "Try again" and "Remove" started further tasks beside the one that was sending, and in some orders work ran twice, went on although it was stopped, or stood in the chat without a reply. Now these buttons only change what the person wants, and the worker looks at that after everything it has waited for. It saves that a cancel has gone out until the answer is here, gives the same words a new id when Ocean has stopped the old one, and does not start again what was stopped on another screen. The tests run the real worker against a model of Ocean and decide when each answer comes or is lost: the six orders that readers had found, every pair of what the worker waits for and what the person does, the saved states after a reload, and 4,000 random orders; 100,000 passed once. Checked with the tests of the crate, Clippy for the host and for WebAssembly, a trunk build, and the note below a message in a headless browser against a small stand-in for Ocean.
_________________________________________________________________________________
