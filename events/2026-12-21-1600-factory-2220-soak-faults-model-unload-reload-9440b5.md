# Soak faults: model unload/reload and simulated sleep/wake

- worktree: factory/2220-soak-faults-model-unload-reload-9440b5
- date: 2026-12-21
- time: 16:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-daemon/tests/soak, tests/soak_faults.rs (#2220, part of #2199)
- validation: `cargo test -p ocean-daemon --test soak_faults model_reload` and `... sleep_wake` (3 tests each, pass); `cargo fmt -p ocean-daemon --check`.

Adds `ModelReloadFault` (stub answers HTTP 404 `model_not_found`, the LM Studio/Ollama unloaded-model shape, then serves again) and `SleepWakeFault` (stub paused; daemon child SIGSTOP/SIGCONT on unix, stub-only fallback elsewhere) to the soak harness, with `Fault` hooks for an in-fault probe turn, a window and a restore step. No daemon stall was found: an unloaded model fails the turn visibly (404 is terminal, not retried). The daemon's clock is not injectable from outside the process (`AppState.now_ms` lives in rt-console), so sleep/wake relies on the real process pause.
