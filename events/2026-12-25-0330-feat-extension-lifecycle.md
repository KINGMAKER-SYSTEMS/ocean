# Prove the whole life of an extension, with one small example

- worktree: feat/extension-lifecycle
- date: 2026-12-25
- time: 03:30 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os extension example, daemon extension tests, Stage A evidence
- validation: on Linux Clippy for all targets of the workspace, the format check, all tests of `ocean-daemon`, `ocean-tui`, `ocean-cli` and `ocean-extension`, and `cargo xtask docs-check`; on macOS the daemon tests about extensions and permissions. Fifteen deliberate faults each failed the test that is meant for them.

`docs/examples/extensions/turn-counter/` is the first extension that people can install: a service in `sh` that counts finished turns and counts none twice after a crash. A test takes that folder from its install to its removal with the real daemon and the commands of `ocean`: a crash, a failed update, a good one, the next start of the daemon, and a removal with and without its data.

Further tests run ordinary turns beside a service that keeps every frame it gets. A turn looks the same with, beside and without it. It hears which tool asked and how that ended, but nothing that anybody wrote, and nothing from the time when it was off. A service that stops reading holds up no turn. A bound secret is in no file and no log, also at the finest log level. The rest covers rules of the Stage A acceptance matrix that no test showed yet, and `docs/specs/2026-12-25-ocean-extension-stage-a-evidence.md` names the test for each rule.

All of these run in the required check. None is ignored, although the plan had asked for that: the measured times in the old tests are gone, and what happens after a failure is one function of given moments now, so nobody has to wait five minutes for it. Installs from Git have no tests yet, because the daemon refuses them.
