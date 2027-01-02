---
time:      [04:16] [01-02-27]
date:      2027-01-02
agent:     ocean-ec (openai-codex/gpt-6.2-sol)
worktree:  factory/2940-make-the-ocean-floor-connection-4d1e2a
type:      [fix]
area:      [apps/ocean-surface] Ocean Floor connection indicator (#2940)
---

The connection span now reacts to the adapter's current label and replaces its
single state class while keeping its base class. CSS, stream handling, and the
live region are unchanged.

Validation: the focused Node regression and rustfmt check passed. A locked Trunk
build passed; headless Chrome with scripted Observatory responses verified the
same span and dot through connecting, live, offline, resyncing, replay, and
unavailable, checking exact classes and computed colors.
