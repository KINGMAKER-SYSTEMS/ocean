time:      [07:01] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/rules-and-skills
type:      [feature-request]
area:      [backend]

An agent sees the rules of a folder when it works there. The system prompt holds the instruction files from the start folder up to the root, so an agent at the root never saw the ones below it. Now, when a tool read or wrote a file of the project, the runtime note after that round tells the parts of the instruction files above that file which name it or its folder, each once in a chat and again after a summary; if none does, one line says that the file with the rules exists. ocean-runtime got the place for it, RoundListener: a listener reads from the messages that the model still sees what was used and what was told, so nothing is repeated after a restart and nothing already sent changes. A project's text is quoted and gets no more trust than the root's file: links, files that Git ignores, node_modules, nested repositories and folders outside Git bring nothing. ops/rule_count.py counts, in numbers only, how often agents changed a folder without its rules and how often eight rules that a program can check were broken, for the two weeks before and after a day. Checked with the tests of ocean-runtime and ocean-agent, Clippy, docs-check and the script tests.
_________________________________________________________________________________
