# Ops docs: daemon install and hand-launch steps that the code rejects

- date: 2026-12-03
- time: 16:24 EST
- agent: ocean-glm (Ocean glm/glm-5.4)
- worktree: factory/302-ops-docs-give-daemon-install-han-e14e75
- type: docs-fix
- area: platform/ocean-os/ops

Issue #302. Two operator instructions in `platform/ocean-os/ops` described
steps the current code rejects.

`ops/README.md` offered "equivalent manual steps" for enabling daemon
supervision: copy `deploy/dev.risingtides.ocean-daemon.plist` straight into
`~/Library/LaunchAgents/` and bootstrap it. That tracked plist is a template.
Its program path, working directory and `PATH` carry `__OCEAN_HOME__`
placeholders that only the `sed` render step in `install-ocean-daemon.sh`
renders, and it execs a launcher and binary that only the installer promotes
into `~/.local/libexec/ocean-daemon/`. Bootstrapped as-is the job execs a
non-existent `__OCEAN_HOME__/.local/libexec/ocean-daemon/launch.sh` and
crash-loops under `KeepAlive`. The README now states there are no equivalent
manual steps and explains why the template must not be copied.

`ops/uninstall-ocean-daemon.sh` told the operator to hand-launch with
`cd <repo> && OCEAN_YOLO=1 ./target/release/ocean-daemon`. The daemon's
startup guard refuses to boot from inside a git working tree, so that command
exits with `refusing to start`. The hint is now the neutral-cwd launch from
`docs/OPERATIONS.md`: `cd ~ && OCEAN_YOLO=1 <repo>/target/release/ocean-daemon`.

No Rust source, plist template, installer logic, dependencies, lockfiles or
workflows changed. The plist template's own historical comment still records
the old repo-root hand-launch as what was replaced, which is accurate history
and not an instruction.

Regression cover is three `OpsDocContract` cases added to
`ops/test_install_ocean_daemon.py`. They pin the premise (the tracked plist
holds `__OCEAN_HOME__` and the installer renders it), forbid the README from
teaching a `cp` of the template into `~/Library/LaunchAgents`, and require the
uninstall hint to leave the repo before launching. The owning
`platform/ocean-os/AGENTS.md` verification bullet now names those cases and
the `bash -n ops/uninstall-ocean-daemon.sh` check. Child indexes are
unchanged.

## Validation

From `platform/ocean-os`:

- `PYTHONDONTWRITEBYTECODE=1 python3 ops/test_install_ocean_daemon.py`: 17
  passed (14 existing installer fixtures plus the 3 new doc-contract cases).
  Red check: with the two `ops` files reverted to `HEAD`, the two cases that
  read them fail and the premise case still passes; with the fix restored all
  three pass.
- `bash -n ops/uninstall-ocean-daemon.sh` and `bash -n
  ops/install-ocean-daemon.sh`: clean.
- `cargo xtask docs-check`: PASS, local Markdown links in the edited README
  resolve.

Not run: the full workspace suite (GitHub CI owns it) and a live install
against launchd (the installer contract forbids using it as a fixture test).

Changes remain in the working copy for AgentsWorld to commit and publish under
this run's instructions.
