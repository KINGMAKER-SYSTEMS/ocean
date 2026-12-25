# Update and remove extensions through the daemon

- worktree: feat/extension-lifecycle
- date: 2026-12-25
- time: 01:34 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-daemon extension registry and change routes, operator guide and Stage A manifest
- validation: on Linux `cargo test --locked -p ocean-daemon` (1,869 unit and 88 integration tests passed, 1 ignored), clippy for all daemon targets, `cargo xtask docs-check` and the format check; on macOS `cargo test --locked -p ocean-daemon extension_` (227 unit tests and 1 integration test). Seven deliberate faults each failed the test meant for them. The guard that keeps a reinstalled package's data has two independent parts; the test fails once both are gone.

`POST /v1/extensions/{id}/update` and `DELETE /v1/extensions/{id}` complete the changes of an extension. They follow the rules of the other change routes: the operator key, the loopback address, one tracked task per change, and an answer that states proven facts only. Both refuse a package that is enabled somewhere or not proven stopped with `extension_active`, and a running supervisor pass with the retryable `reconciliation_in_progress`.

An update installs the new version untrusted, so trust and enable are separate steps again. One that fails before its commit point leaves the old version, its trust and its data as they were; tests force that at each step before the commit and then run the old version. There is no automatic way back from a version that installs but does not run: disable it, update to the old folder, then trust and enable.

A removal takes the package's trust, scopes and files. Its data goes only with `purge_state`, which has no default. When files are left after the commit the answer is 202 with `reap: pending`, and the next change or start tries again, but not after the package was installed again. A link in the place of one of the package's folders is now deleted itself in the package store too, and a state folder that cannot be opened is left alone instead of being deleted with the data in it.
