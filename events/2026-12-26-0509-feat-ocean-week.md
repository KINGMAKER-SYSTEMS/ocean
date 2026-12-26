time:      [05:09] [12-26-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/ocean-week
type:      [feature-request]
area:      [testing]

A saving in what Ocean sends could only be judged live. `ocean-turn-replay`, a program in ocean-agent that needs `test-observe` and so is in no release, draws saved chats and factory jobs into a private folder once and plays them through the turns of any build. The recorded replies stand in for the model and the recorded results for the tools: every tool that a turn has is wrapped after the last one was added, so nothing recorded runs, whatever its name. It measures each request as the provider would get it: its size, the tool definitions, the tool results and how much of its start equals the request before. The result has the format of a score, so `ocean_eval.py compare` compares two of them, prints the table that a pull request can quote, and fails when a chat takes over a tenth more requests, bytes or bytes that no cache can have. The program runs without the owner's settings and logins and prints no word of a chat. `harness_profile` moved from the daemon to ocean-agent, so that both choose the tools of a client in one place. Checked with invented chats only.
_________________________________________________________________________________
