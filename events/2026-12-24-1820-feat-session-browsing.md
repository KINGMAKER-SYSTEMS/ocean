time:      [18:20] [12-24-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/session-browsing
type:      [review]
area:      [backend]

Corrected what /diff and /handoff say about long and compacted sessions. An ordinary session keeps its newest 200 rows, and both had read the session's edits from those rows only, so an early edit was listed as somebody else's, or not at all where Git does not compare. The session record now counts the edits of each file by its whole path as each round is saved, which also keeps a relative path right after the session moves to another folder. Where the text of an edit is gone, /diff says how many cannot be shown. A session stored by an earlier version gets the record from the rows it has left, and the answer says that it may have a gap. The handover no longer takes the first row left by the limit for a summary, writes the request of a turn whose own row was dropped instead of refusing, and says when older messages are gone. The guide for coding hosts describes how a room is read now. main is merged, with its agent-name change. Validation on Linux: the full suites of ocean-core, ocean-runtime, ocean-agent, ocean-tui and ocean-daemon, clippy for these, which reports nothing on a changed line, and docs-check. The new tests fail when each correction is taken out again.
_________________________________________________________________________________
