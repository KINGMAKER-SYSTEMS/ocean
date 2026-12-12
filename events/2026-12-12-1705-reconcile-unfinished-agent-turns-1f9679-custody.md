date: 2026-12-12
time: 17:05 UTC
agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol), studio, attempt 6
type: review-fix
area: agent recovery and daemon startup
worktree: factory/829-reconcile-unfinished-agent-turns-1f9679
validation: recovery (3), resume (9), startup (2), custody (1 plus child), and projection (6) tests passed; `cargo fmt -p ocean-agent -p ocean-daemon -- --check` and `cargo clippy --locked -p ocean-agent -p ocean-daemon --all-targets --no-deps` passed (existing warnings).

Accepted all four distinct findings: lock inside the resolved store; no-clobber legacy migration; ID-named regular recovery candidates only. Regressions cover two symlinked config roots, pre-construction conflicting copies, a newer misnamed backup, and FIFO/symlink entries. Room/Observatory authority and event publication are unchanged.
