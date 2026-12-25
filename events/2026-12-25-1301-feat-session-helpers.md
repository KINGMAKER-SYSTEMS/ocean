time:      [13:01] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/session-helpers
type:      [review]
area:      [backend]

Corrected what the readers and the macOS build found in wakes, helpers and questions. A wake of a chat no longer takes a task on which its session also works. The number of wakes in a row is kept with the turn, so the message of a Stop hook no longer sets it back. A program's message that has asked something goes on with everything its request asked for, among it exact_model, max_turns, the thinking level and guidance, and with an agent that only require_named_agent refuses. The wake of a helper runs as the helper also after a person has written to its session, so it keeps session_ask. A wake has the thinking level of the turn before it, and so has a turn that goes on after a restart. A report without line breaks keeps its end and says how much is missing, and short ones leave their room to the longer ones. An older Ocean gives the helpers it finds no shell, because their saved lists name it in a way it does not know. A wake that had begun when Ocean ended, but had no turn yet, comes at the next start and not a minute later; the test that failed on macOS had met that moment.
_________________________________________________________________________________
