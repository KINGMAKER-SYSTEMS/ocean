# Coding Hosts — shared Ocean context

## Purpose

Connect Grok Build, Cursor Agent/editor, Claude Code and Codex to the same local
Ocean daemon using its existing bounded MCP bridge. Native model routing,
including GLM, remains in Ocean's provider layer.

## Contracts

- `connect.py` prepares host configuration, not an agent runtime or scheduler.
- Preview by default. Only `--apply` writes. Preflight all selected hosts; writes
  are individually atomic, not a cross-file transaction. Report partial success.
- Preserve unrelated config and existing Ocean entries. Never silently replace
  an entry, change trust/approval settings, read provider auth, or start inference.
- Require owned, non-symlink, single-link, non-group/world-writable regular config files, safe parent
  directories and owner-only staged writes/backups. Bound config reads.
- Verify bridge discovery first; reject legacy direct `ocean_prompt` execution.
- Numeric loopback only. Never auto-join or post to a room, or infer host identity
  from a display label. The daemon owns attribution and permission decisions.
- This slice does not implement Ocean-to-native-worker dispatch, shared native
  transcripts, credential sharing, or third-party tool permission mediation.

## Verification

From `platform/ocean-os/`:

- `python3 -m unittest discover -s integrations/coding-hosts -p 'test_*.py'`
- `python3 -m py_compile integrations/coding-hosts/connect.py`
- `cargo test --locked -p ocean-mcp` when validating the bridge used for rollout.

Tests use disposable config roots, synthetic secrets and mocked discovery. Never
run `--apply` against live host configs as a fixture.
