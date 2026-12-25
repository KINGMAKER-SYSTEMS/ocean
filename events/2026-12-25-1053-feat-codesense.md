time:      [10:53] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/codesense
type:      [feature-request]
area:      [backend]

First step of giving a task its code before the agent starts to look. The new crate ocean-code knows every definition of a Git repository, stored once per file content in an SQLite file, so all worktrees share it and it is never out of date. For a task it picks the functions it names, the outline of the files it names, the tests that mention them and the files that usually change with them, up to about 5,000 tokens. Only files that Git tracks can appear, and none whose name says that it holds a credential; that rule moved to ocean-core. No turn uses a pack yet: the new program ocean-code-replay first counts, on saved factory jobs, how often a pack holds a file that the job changed. It prints counts only. ocean-context now takes its symbols from the same parser, and the hashes in saved handoff claims stay the same: before the old code went, both gave the same answer for 36,972 names in the 1,032 Rust and TypeScript files of this repository. On 461 made-up jobs from this repository's own commit messages, 247 got a pack, 77% of those held a changed file, and a pack took 0.1 seconds; messages written after a change flatter the pack, so only the count on real jobs decides.
_________________________________________________________________________________
