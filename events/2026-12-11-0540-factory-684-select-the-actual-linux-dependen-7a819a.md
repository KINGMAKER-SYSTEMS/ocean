# Select the release license dependency target

- date: 2026-12-11
- time: 05:40 UTC
- worktree: factory/684-select-the-actual-linux-dependen-7a819a
- agent: codex-rt (codex)
- type: fix
- area: ocean-os packaging

Use one selected target for both binary graphs, text and JSON renders, and the
inventory header. Preserve the checked-in license policy and default macOS
selection; no workflow, publication, or service changes.

## Validation

From `platform/ocean-os`:
- `bash -n packaging/generate-license-inventory.sh`: passed.
- `python3 -B packaging/test_license_inventory.py`: 4 tests passed, including
  all four calls for both macOS and Linux, graph-specific notices, malformed
  target rejection, and failure without inventory publication.

Actual Linux release artifact verification remains separate.
