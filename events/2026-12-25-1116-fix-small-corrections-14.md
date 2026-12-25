time:      [11:16] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  fix/small-corrections-14
type:      [bug-report]
area:      [backend]

Points of the reader who checked how hooks, rules and the terminal's start card fit together. Ctrl+Q quits from the start card again. The rule for a Stop hook whose script is missing is back to what its own reviewers approved: my wider form took a hook's own words for a missing script, and missed Perl; HOOKS.md now says that it holds for a script that is an entry of args by itself. What a hook adds to the result of an edit is no longer read as part of it, so /diff and the folder rules see a structural edit and a rename. HOOKS.md also says how an address such as skill://docker is told, and what to do with on_failure = "block" before going back to an older Ocean.
_________________________________________________________________________________
