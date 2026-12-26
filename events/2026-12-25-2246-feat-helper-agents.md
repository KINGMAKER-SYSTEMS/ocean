time:      [22:46] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/helper-agents
type:      [feature-request]
area:      [agent-building]

Every Ocean now has two agents that a chat can give work to: `researcher` finds things out, `reviewer` looks for mistakes in a change or a plan. The daemon has their files inside and puts them into the agents folder when it starts, so the source installer, the packages, the updaters and the desktop app all bring them without knowing them. A copy that somebody changed or deleted stays so, and `ocean agents install` brings back what was deleted. Both only read and have no shell. Where no installed agent can be a helper, `session_send` now says so and what to do, instead of being absent. `helper` under `[roles]` in `ocean.toml` names one model, for example a cheaper one, for all helpers whose agent has none; a chat that stays on its owner's computers does not use it if it runs elsewhere. Checked with the real daemon and a stand-in model in a new home: both agents worked for one chat, one of them asked a question, and the daemon was killed in the middle.
_________________________________________________________________________________
