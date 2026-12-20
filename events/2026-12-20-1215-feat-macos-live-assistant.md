time:      [12:15] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [testing]

Eighteenth live hard batch of the desktop assistant: 4 of 6 passed (web table to sheet, PDF form, combined memos, hex colours), tally 12 passes in 63 cold runs, and the three fixes from the batch before held on the tasks they were written for. The invoice task lost the first invoice's figures because a short PDF's text was not kept between windows and the planner then invented them; a window on a file is now kept however short. The collect-by-content task found nothing because Finder's content search needs the Spotlight index, which is off on this Mac, so the pilot gained a general search command that reads names and plain-document text from the disk and touches nothing. Pilot suite 518 OK. A narrower risk tier for read-only Terminal commands is being built on a side branch and is not merged.
_________________________________________________________________________________
