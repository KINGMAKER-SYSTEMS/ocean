time:      [01:48] [12-26-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/ocean-week
type:      [feature-request]
area:      [backend]

Nothing said how much of the owner's work runs in Ocean. `ops/ocean_week.py` now counts each day that is over: what the owner typed in Ocean, Claude Code, Codex and Pi, the work that was started from there, and the turns, rounds, tokens and tools of the owner's chats, of factory jobs and of all others. It reads the saved chats, `usage.db`, `observatory.db` and `rooms.db` without changing them, uses the databases for the days that they have in full, and keeps the numbers in a file per week, because their rows disappear. It prints and saves numbers, dates, versions and the names of Ocean's own tools, nothing else. `observatory.db` now names the revision of a build beside its version, so that a day has the Ocean that wrote it. Nothing runs the script by itself; `ops/README.md` has a launchd job and a systemd timer as examples. Checked with invented homes, and with a real daemon whose chats and databases have to give the same numbers.
_________________________________________________________________________________
