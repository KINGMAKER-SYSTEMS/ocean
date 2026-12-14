# Automatic patch release handoff (#1009)

- worktree: factory/1009-cut-a-patch-release-automaticall-ad1db2
- date: 2026-12-14
- time: 21:03 UTC
- agent: codex-rt (codex)
- type: feature
- area: Ocean OS release operations

Evaluate the latest stable tag, changed paths, and main-push CI results.
Provide a Foreman patch for the schedule and stable-tag release dispatch,
and document the automatic release and token requirements.

Validation: `python3 -B -m unittest discover -s platform/ocean-os/ops -p test_auto_release.py`
and `git apply --check platform/ocean-os/ops/patches/1009-auto-release.patch`.
