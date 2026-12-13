# Refuse project commands when a granted catalog is incomplete

- date: 2026-12-12
- time: 18:27 EST
- agent: ocean-luna (Ocean openai-codex/gpt-6-luna)
- worktree: factory/747-refuse-project-command-invocatio-e8a437
- type: fix
- area: ocean-agent project command admission (#747)

Codex review required the repository event and owning crate devlog to record the
existing fail-closed behavior. Updated `platform/ocean-os/crates/ocean-agent/AGENTS.md`:
all granted command sources must be completely enumerated before any combined
catalog command can be invoked; optional missing directories remain compatible.

Validation: not run in this follow-up; the attempt's reported targeted test failed
before execution because sccache rejected the socket path length. The prior source
diff already includes the behavioral implementation and tests; daemon admission
verification and independent approval remain outstanding.
