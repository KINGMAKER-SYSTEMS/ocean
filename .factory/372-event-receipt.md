# Pending canonical ledger receipt — PR #372 / issue #370

Canonical append deferred: this factory run permits changes only inside this
isolated working copy and prohibits a worktree-local `events.md`. Append the
lifecycle implementation evidence below to the canonical root ledger when its
owner permits it, preserving existing ledger bytes and locks.

- date: 2026-12-03
- time: 03:52 UTC
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- worktree: codex/issue370-lsp-cleanup
- type: review correction
- area: LSP lifecycle audit receipt (#372)
- change: Move the newly introduced dated event into task scratch, as required
  by root AGENTS.md when canonical ledger ownership is unavailable. Correct the
  earlier claim that the root ledger policy was stale. No runtime changes.
- validation: `cd platform/ocean-os && cargo xtask docs-check`;
  `git diff --check`; focused receipt-policy assertions (canonical ledger bytes
  unchanged, new dated receipt absent, implementation evidence retained).

## Original implementation evidence (prior builder, not re-run in this attempt)

_________________________________________________________________________________

time: [01:11 EST] [12-02-26] (2026-12-02 06:11 UTC)
agent: [Codex] [issue370 builder]
worktree: [codex/issue370-lsp-cleanup]
type: [bug report], [handoff]: issue #370, follow-up to merged PR #369
area: [backend], [testing]: LSP lifecycle cleanup

Pinned canonical parent: ce12c9c6dc124d7b20014b6f0835fbb07430e4ec.
Four new deterministic regressions failed before production changes: EOF and
malformed framing from fake servers that remain alive, cancellation of shutdown
with a retained client, and cancellation of a removed-client batch with both
current and not-yet-visited clients retained. The baseline batch fixture mirrored
reload's existing loop; the final fixture exercises the same shutdown_all helper
that reload now invokes.

Private shared lifecycle control owns the child, stopped state, pending-request
registry and task abort handles. Client drop or terminal I/O cleanup signals
child kill, hands reaping to Tokio, aborts tasks and settles pending requests.
Tasks retain only weak lifecycle references; handles registered after an early
terminal stop are aborted immediately. Shutdown drop guards cover direct
cancellation and every removed batch client before the first await. The existing
two-second shutdown request plus two-second exit grace remains bounded. No
global process kill, protocol redesign or diagnostic-version integration was
added. Registry locking still ends before graceful shutdown begins.

Validation on Mac mini, CARGO_BUILD_JOBS=1, previously idle PR342 target:
- Baseline cargo test --locked -p ocean-lsp --test lsp_e2e retained: 4 failures.
- Fixed focused retained-client checks: 4 passed.
- cargo test --locked -p ocean-lsp: 21 unit + 13 integration tests passed;
  1 real rust-analyzer smoke test intentionally remained ignored.
- Coverage includes pending terminal request failure, immediate stopped-client
  rejection, late abort-handle registration, retained-client process exit/reap,
  failed/timed-out/cancelled initialization, graceful shutdown and kill fallback.
- cargo fmt -p ocean-lsp --check and git diff --check passed.
- Logs: /tmp/ocean-issue370-baseline.log, /tmp/ocean-issue370-retained.log,
  /tmp/ocean-issue370-final.log.
- Synthetic local fake_lsp processes and temporary roots only. HOME and
  auth/config/XDG settings were unchanged; no credential files or paid providers
  were used. Process assertions are Unix-only and run with Tokio still active.

Devlog pass: ocean-lsp/AGENTS.md records terminal/cancel cleanup custody and
bounded batch shutdown. Parent guides and child indexes remain unchanged because
ownership and directory structure did not change. Receipt publication is pending
canonical ledger ownership; this task scratch is not a canonical event entry.
Prior historical event files and events.md remain untouched.

This is local implementation evidence, not independent review, hosted required
checks, approval, merge, deployment or live verification. Root receives exclusive
release custody at exact-head handoff. Issue368's independently owned frozen
diagnostic-version work and all other checkouts remain untouched.
_________________________________________________________________________________
