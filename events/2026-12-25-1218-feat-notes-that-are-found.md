time:      [12:18] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/notes-that-are-found
type:      [feature-request]
area:      [frontend]

`/memory` in the terminal finds, adds and forgets saved notes. It had an overlay of its own that filtered the newest 500 notes by one string and could change nothing. It is now a page of the panel that `/context` and its sisters use, and the daemon searches with every letter: any word counts, also a part of one, and notes with more of the words come first. The chosen note is shown whole, with the project it counts in and its age. After ↑ or ↓, `x` asks and then forgets it, unless its text has changed since it was shown. The question is a card like those of `/devices`, so keys typed ahead say no yes. `/memory add` saves a note for the project of the folder, and with `--personal` for every project; one that says nearly the same is shown instead. The daemon has two new routes for this, `POST /v1/memory` and `POST /v1/memory/{id}/forget`. Both need the owner's key, connected devices get neither, and notes of rooms stay out of all of it. An agent is told that the operator wrote such a note. `GET /v1/memory` takes `?q=`, and a store that cannot be read is an error there and no longer an empty list. Checked with the tests of ocean-memory, ocean-agent, ocean-tui and ocean-daemon that this change touches, and Clippy.
_________________________________________________________________________________
