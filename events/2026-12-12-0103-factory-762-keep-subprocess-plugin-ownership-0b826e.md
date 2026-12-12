# Observable subprocess plugin exit

- date: 2026-12-12
- time: 01:03 UTC
- agent: codex-rt (codex)
- worktree: factory/762-keep-subprocess-plugin-ownership-0b826e
- type: fix
- area: Ocean OS subprocess plugins (#762)

Global and per-turn plugins retain their child handles through exit observation.
Release closes stdin, waits 500 ms for EOF-driven exit, and kills and reaps a
lingering child. The daemon releases all owned plugins after its turn drain.
Per-turn capability discovery checks occupied namespaces before spawn.

Validation passed for the plugin library and stub binary integration tests, the
named-agent capability tests, and the global discovery and shutdown test.
The fixtures verified PID disappearance after normal exit and SIGKILL, receipt
reuse, and the absence of a startup marker for a duplicate tool.
