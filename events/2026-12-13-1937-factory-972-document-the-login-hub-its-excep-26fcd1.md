date: 2026-12-14
time: 01:40 UTC
agent: ocean-antigravity-claude (Ocean antigravity/claude-opus-5-5-high)
worktree: factory/972-document-the-login-hub-its-excep-26fcd1
type: docs, ops
area: Ocean OS login hub operations and supervised launcher (#972, part 4 of #958)

Added a Login hub section to platform/ocean-os/docs/OPERATIONS.md: the mini's
daemon as default hub, OCEAN_LOGIN_HUB_URL/OCEAN_LOGIN_HUB_KEY on other hosts,
model-call-only relay with code, files and tests on the job's machine, local
login precedence, unreachable-hub fallback, and the local-CLI exceptions
(Codex, Grok, Cursor, Antigravity). Allowlisted both keys in mesh.env in
deploy/ocean-daemon.sh with the unchanged shared loader and file-mode rules,
documented them in ops/README.md, and extended LauncherEnvFileContract (file
loading, already-set values win, other files and group-writable files ignored).
Updated the ocean-providers, ocean-daemon and docs devlogs.

Review fixes: the launcher loads OCEAN_LOGIN_HUB_KEY only from an owner-only
mesh.env (peers and hub URL keep the existing mode rules); OPERATIONS.md warns
that a supervised hub is not supported yet (the LaunchAgent listens only on
loopback and a direct OCEAN_BIND removes the installer/updater checks) and
describes unreachable-hub fallback to other locally credentialed routes; the
README peer example now updates only the OCEAN_MESH_PEERS line, with or
without an export prefix; the hub example makes mesh.env owner-only before
writing the key.

Validation (from platform/ocean-os):
`python3 -m unittest ops/test_install_ocean_daemon.py -k LauncherEnvFileContract`
and `-k OpsDocContract` pass; `bash -n deploy/ocean-daemon.sh` passes. The
issue's repository-root form fails at import because `platform` shadows the
stdlib module, so the component-local form runs the same class.

Manual fleet acceptance (Claude and Gemini turns on rt-server-2 through the
mini with local logins removed) is pending; no live logins or daemons changed.
