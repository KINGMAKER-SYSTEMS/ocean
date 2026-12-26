time:      [06:31] [12-26-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/ocean-week
type:      [review]
area:      [infra]

Corrections after the review of this branch. The replay of a saved chat minimizes command output again, with the same step as the turn (`capability::show_again`), so its requests are the ones that the model got; before, long output of a job counted in full. A result that bash had cut already stays as it is. In the daily count, what the voice of a live chat says and the tasks that Oh My Pi gives to its helpers no longer count as typed by the owner, a turn that goes on after a restart counts once also when midnight lies between, and a chat of `ocean` with one command stands with the owner's chats as in Ocean's own lists. Two specs name the new place of `harness_profile`. Tests: a live turn and its replay give the same four numbers for every request, and each correction of the count has a case that failed before.
_________________________________________________________________________________
