time:      [12:19] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [testing]

Nineteenth live hard batch of the desktop assistant: 2 of 7 passed (invoices to sheet, reset code on a web page), tally 14 passes in 70 cold runs. The five failures were the planner's choices rather than its hands: it ignored the disk search and trusted Finder's empty list, ended a task with an empty done, typed correct figures into a new document instead of the file the goal named, went to Terminal to compare pictures and re-sent the declined line, and could not see an image. The pilot now thinks a goal of twelve words or more through once before the first step and keeps that plan with the goal, checks an empty done against the goal, answers a search showing in Finder from the disk, and gives one more reply after a declined step is sent again. Offline replay of the recorded first looks shows the plan choosing the right first move on three of the five; live proof is batch 20. Pilot suite 525 OK, bench 74 OK, ordinary-steps tables 0 cards. The read-only Terminal rule stays unmerged on its side branch: it rarely fires on a real window and has two open bypasses.
_________________________________________________________________________________
