# Durable interrupted session turns (#634)

date: 2026-12-09
time: 23:11 UTC
agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
worktree: factory/634-persist-and-expose-interrupted-s-6f1583
type: fix
area: ocean-agent session lifecycle; ocean-core detail; ocean-daemon admission/projection

Persist exact admitted request identity, start time, prompt and transcript position
before execution, using the existing last-turn status/error for running and terminal
outcomes. Exact matching terminal publication and lease-drop cleanup cannot settle
a different turn. Daemon startup reconciles only explicit unfinished markers as
interrupted with fixed `daemon_restarted` context, preserving checkpoints. Existing
Room and Observatory restart sweeps remain unchanged and own their own records.
Turn projection preserves recovered identity and never synthesizes idle success for
an interrupted turn, including admission-before-checkpoint crashes.

Agent fixtures cover abrupt boot replacement, partial transcript, restart
idempotence, stale terminal response/duplicate marker, completed-turn preservation,
unmarked historical sessions, and in-process abort cleanup. Daemon fixtures cover
reboot persistence and interrupted detail projection. Two existing Room-tool test
compile defects required narrow fixture-only repairs (Option arguments and move).

Validation: focused agent durable_turn and terminal-outcome tests; daemon
turns_from_detail tests; package formatter and Clippy. Final results are recorded
in the completion summary. Denied-warning Clippy initially encountered existing
unrelated ocean-hashline doc-list warnings; no unrelated production lint repair.

Focused results: agent `durable_turn` 2/2; agent terminal-outcome regression 1/1;
daemon `turns_from_detail` 4/4. The additional `room_tools::tests` module run
passed 2/7; its five unrelated existing failures are the unchanged unique-local
URL assertion and four fixtures refused at pre-execution authority admission with
`room_owner_required`. These paths do not execute the new session marker code.
Formatter and warning-level Clippy are checked separately because that additional
module failure stopped the initial chained validation command.

Final `cargo fmt -p ocean-agent -p ocean-core -p ocean-daemon -- --check` passed;
`cargo clippy --locked -p ocean-agent -p ocean-daemon --all-targets` passed with
existing warnings. `git diff --check` passed. No dependency or lockfile changes,
provider calls, operated daemon restart, push, PR mutation or deployment.
