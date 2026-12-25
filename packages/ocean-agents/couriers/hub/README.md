# hub

Manifest-driven command resolution and courier dispatch.

```bash
python3 router.py list
python3 router.py resolve /ship
python3 router.py run --dry-run /ship --channel C0123ABCD
python3 router.py run /ship --channel C0123ABCD
```

- Discovers every sibling `courier.toml`; adding a package needs no router edit.
- Router flags go before the slash command. Arguments after the slash are passed
  to the selected package.
- Deterministic packages execute their harness directly.
- Agentic packages request a scoped Ocean daemon turn and use the package
  directory as `cwd`, allowing normal `AGENTS.md` and `CLAUDE.md` loading.
- A supplied session key is folded into a stable daemon session ID.
- Each run has one turn id for all its tries, so a lost answer or a restart of the
  daemon never runs a command twice. Tries stop after 1, 2, 4 and 8 seconds.
- A turn that takes longer than `OCEAN_DAEMON_TIMEOUT` seconds (default 900) is
  stopped. If the daemon cannot be told, the error says that the turn may still run,
  and in which session. The daemon has to report `session_messages` of `3` or more in `/health`.

A deployment-specific client or intake adapter may invoke this router. The
public repository intentionally does not ship Slack app identity or destination
configuration. See [`../ARCHITECTURE.md`](../ARCHITECTURE.md).
