time: [02:25 EST] [2026-12-03]
agent: [ocean-glm (Ocean glm/glm-5.4) on local, factory run ocean-330-c77a5e, attempt 2]
worktree: [codex/issue327-tab-target @ df7e8a7a]
type: [ci repair] [dependency lockfile] [ledger correction]
area: [surface] [build] [devlog]

# Move the PR #330 Build Surface repair receipt out of legacy events.md

Attempt 1 repaired the Build Surface failure on PR #330 (run 47043041395):
`cargo build --locked` in apps/ocean-surface/crates/ocean-tauri refused the
standalone shell's Cargo.lock. The branch's merge of main (1200b3cd) brought
#320's `libc.workspace = true` dependency on ocean-providers, which the Tauri
shell consumes by path, but the shell's separate lockfile still listed
ocean-providers without libc. Only the missing `libc` edge was added to the
ocean-providers dependency list in that lockfile; no other resolution changed
(`libc` 0.2.186 was already in the lock, so no package versions moved).
Cargo.toml, CI and workflow files were untouched. That lockfile content is on
main today (via #334, recorded in events/2026-12-03-0145-issue332-tauri-lock.md),
and this branch's Tauri Cargo.lock is byte-identical to main.

Attempt 1 also wrote that receipt as an append to legacy `events.md`, which
root AGENTS.md freezes against edits and appends. Codex review flagged it (P1).
This attempt removes that appended block so `events.md` is byte-identical to
main (blob cecbbf54), and records the repair here in the required location
instead. No source, style, lockfile or workflow file changed in this attempt.

validation: `git diff origin/main -- events.md` is empty (blob cecbbf54 both
sides). In apps/ocean-surface/crates/ocean-tauri, `cargo metadata --locked`
exit 0. In apps/ocean-surface, `trunk build --locked` then, in
crates/ocean-tauri, `cargo build --locked` (the exact command that failed in CI)
both finished the dev profile with rustc 1.100.1 (CI pins 1.97.0).
`python3 .github/test-build-scope.py` passed (7 tests); run the way CI runs
it on this change set, `.github/build-scope.py` selects surface only, and a
change set of only events.md and events/*.md selects neither build component.
Hosted Build Surface run 47056756086 already passed on this head's content
(df7e8a7a) and Build Ocean was skipped by scope. No push, PR edit, merge or
deployment performed.
