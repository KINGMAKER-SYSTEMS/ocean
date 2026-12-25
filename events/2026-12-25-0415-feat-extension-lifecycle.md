# Remove an extension after its daemon was killed, and repair a mixed registry

- worktree: feat/extension-lifecycle
- date: 2026-12-25
- time: 04:15 UTC
- agent: Claude Opus 5.6
- type: review
- area: ocean-os extension registry, extension commands, docs
- validation: on Linux Clippy for all targets of `ocean-daemon` and `ocean-cli`, all their tests, the format check, `cargo xtask docs-check`, and a check of the daemon with `registry-portability-check`; on macOS the daemon tests about extensions. With the old behaviour put back, each new test failed.

A daemon that was killed while a service ran left a temp folder behind, and the removal took that folder for a running service, forever. The supervisor alone decides now whether a package runs, and the removal deletes what is left in `tmp/`. A test kills the real daemon, starts it again and removes the example.

Recovery now finishes the change that was cut off before it retries the cleanup of an older removal. The other order needed four files of one generation, which only the later step could provide, so the registry stayed locked. The test stops an install after each of its renames.

After an update that was refused, the command says that the previous version is still installed only if nobody changed the registry since it read the list. The daemon compiles again with every feature, and the root contract no longer says that update, remove and the commands are missing.
