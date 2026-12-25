time:      [12:48] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/terminal-story
type:      [review]
area:      [frontend]

Corrections after a review of this branch. An approval card names the folder of the turn that asks: the folder now stays with the secret of its turn, so a message sent in another chat no longer changes the card of a question that waits, and a question of a turn that started elsewhere names no folder. The line about a move to another model is saved once and no longer again for every continuation by a Stop hook. /compact waits until a chat has opened, because it used to drop the answer that the opening waited for. The line about /rewind says "taken back or put back", since it can stand for both. The editor writes in place where the folder takes no new file, or where the file has another owner or a second name, still after the same last look at what is there; a full disk is no such case. The README of the editor bridge names the three answers. Checked with Clippy and the tests of ocean-tui, ocean-agent and ocean-agent-sdk, and the docs check.
_________________________________________________________________________________
