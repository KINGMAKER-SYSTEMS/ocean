# Install, trust, enable and disable extensions through the daemon

- worktree: feat/extension-reconcile
- date: 2026-12-23
- time: 21:29 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-daemon extension registry, change routes, shutdown and Stage A manifest
- validation: on macOS with an empty home folder: `cargo test --locked -p ocean-daemon extension_` (214 unit tests and 1 integration test passed); `cargo test --locked -p ocean-daemon` with three test threads (1,666 unit and 63 integration tests passed, 1 ignored); `cargo clippy --locked -p ocean-daemon --all-targets` (one warning, in `browser_stream_stub.rs`, which main has too); the format check; `cargo xtask docs-check`. 24 deliberate faults, among them no loopback check, no key check, no stop at shutdown and an unproven outcome reported as proven, each failed at least one new test. The commands of the new operator guide section ran as written against a throwaway daemon. The Windows portability harness builds, with the same temporary stub for `ocean-protocol` as in the previous entry. The full daemon was not built for Windows, and the tests were not run on Linux here.

Four routes change extensions: `POST /v1/extensions/install`, and `/trust`, `/enable` and `/disable` under `/v1/extensions/{id}`. By the operator's decision only a terminal on the daemon's own machine may use them. A change needs a loopback caller, a loopback host name and the existing operator key, and that is checked before the path or the body is read. The web client, other machines and a front that relays under its own name are refused. Reads stay as they were.

Installing copies a local folder and runs nothing; an id that is already installed and a Git source are refused. Trust first shows what would be added and removed, and applies only with the hash of that preview. It never enables a package, but where the package is already enabled it takes effect at once, as ruled on 2026-12-15. A commit is followed by the supervisor before the answer goes out: 200 means that nothing is left to do and a disabled service is gone, 202 that something still has to start or stop.

A refusal says what is proven. A fact that nobody can prove is `null`, and an unknown commit is 503. A proven revision 0 is now reported as 0. The writer first finishes what an earlier change left behind, so a refusal can come from a registry that has just moved; the supervisor follows that too, and the refusal does not mention it. A change that failed after its commit point still ends the old activation of its package.

A change runs on when its client hangs up. Once shutdown begins, a change is refused until its journal is written, or until a first install is renamed into place, and a long copy stops by itself. After that point a change always finishes. Shutdown stops the services and waits at most ten seconds for such changes side by side, and the next start finishes what is left.

The Stage A manifest now carries the two rulings on unproven facts and on trust under existing enablement. Stage A stays not accepted. The writer's update and remove have no route yet, and there are no commands or Git installs.
