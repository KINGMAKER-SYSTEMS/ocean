# Bring running extensions to a saved revision without restarting the others

- worktree: feat/extension-reconcile
- date: 2026-12-23
- time: 19:45 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-daemon extension supervisor and registry writer
- validation: on macOS with an empty home folder: `cargo test --locked -p ocean-daemon extension_` (191 unit tests and 1 integration test passed); `cargo test --locked -p ocean-daemon` with three test threads (1,643 unit and 62 integration tests passed, 1 ignored); `cargo clippy --locked -p ocean-daemon --all-targets` (one warning, in `browser_stream_stub.rs`, which main has too); the format check; `cargo xtask docs-check`. Twelve deliberate faults in the supervisor each failed at least one new test. In a throwaway daemon with three extensions, a saved change that switched one off, followed by renaming a project, restarted the other two before this change and leaves their processes alone now. The Windows portability harness does not build on main, because `ocean-protocol` does not compile for Windows; with the missing function stubbed in a temporary copy, it builds with this change.

The supervisor compared the registry revision when it decided whether a running extension was still the right one, so any saved change restarted every extension at the next pass. It now compares only what belongs to the extension's own package. `reconcile_registry` brings the running services to a saved revision and answers for one package: finished, cleanup not proved, no answer yet, or registry not readable. Project and registry changes share one queue and one task, and a pass reports the revision it read even when nothing is enabled there.

A disable, trust change, update or removal is recorded for its package before the pass is queued. A disable and enable in quick succession therefore still end the old process and clear its restart history, also when no pass saw the disabled state or the queue was full.

Before an update or removal the registry writer asks the supervisor once, while it holds the registry lock, whether the package still has a process or temp folder and whether a pass is running. A service counts for its package from its start until its cleanup is proved; if its task died or its cleanup never succeeds, the package stays refused until the daemon restarts. A running pass is refused with the new code `reconciliation_in_progress`, which can be retried.

No route or command calls `reconcile_registry` or the writer's changes yet.
