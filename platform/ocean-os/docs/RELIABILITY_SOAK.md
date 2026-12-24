# Reliability soak

The soak harness (`crates/ocean-daemon/tests/soak/mod.rs`, driven by
`crates/ocean-daemon/tests/soak_faults.rs`) spawns the real `ocean-daemon`
binary on a free loopback port with a disposable state directory, fronted
by a loopback Chat Completions stub behind a controllable loopback proxy. It
makes no network or paid-provider calls and uses no real model. A seeded
`Schedule` injects exactly one fault at a time; after each fault the harness
submits the next turn and classifies what the session did by replaying
`/v1/agent/events` with `Last-Event-ID`.

Needed from a person: the 8-hour run on the Mac Studio with real local models
(LM Studio, Ollama) needs live hardware access. Nothing here has been run
against real models, and no real-model result is claimed. Short mode and the
long mode below use the stub model only.

## Faults

| Fault | How it is injected | Expected outcome |
| --- | --- | --- |
| Daemon restart (`RestartFault`) | SIGKILL the daemon child by PID mid-turn, then respawn it on the same state directory and port. | Resumed: the interrupted turn is continued once (`ocean.turn_continued`) and the reply streams once. Escalated: a second restart during the continuation leaves `daemon_restarted` on the interrupted turn and the next turn completes. |
| Sleep/wake, simulated (`SleepWakeFault`) | Pause the model stub for a window and, on unix, SIGSTOP the daemon child; SIGCONT on wake. The daemon sees a real jump in its own clock. Non-unix runs pause only the stub. | Resumed: the session replays from `Last-Event-ID` after the wake with its transcript intact and no duplicated or lost frames. |
| Model unload/reload (`ModelReloadFault`) | The stub answers as LM Studio/Ollama do for an unloaded model for a window, then serves again. A turn inside the window is probed. | Resumed: the in-window turn fails visibly with a reason and the next turn after the model returns completes on the same session. Escalated: the model never returns and every turn fails with a reason. |
| Network loss (`NetworkLossFault`) | Cut the proxy between the daemon and the stub, either while idle (outage window) or mid-turn. | Resumed: the turn after an idle outage completes. Escalated: an in-flight turn ends with a visible provider failure and the next turn after recovery completes. |

## Outcomes

- Resumed: the expected turn finished, its text arrived exactly once, no frame
  seen before the fault was delivered again, and the session transcript is
  intact.
- Escalated: the turn ended with a non-empty, visible failure reason (for
  example a provider error or `daemon_restarted`), and the next turn completes.
  An alert is a pass.
- Silent stall: anything else. The turn never finishes before the deadline,
  frames are lost or duplicated, or a failed turn carries no reason. A silent
  stall always fails the soak (`SoakReport::assert_no_silent_stall`); there is
  no allowance or retry that turns one into a pass.

In the soak, network loss must be Escalated and the other three faults must be
Resumed.

## Commands

Run from `platform/ocean-os`.

Short mode (stub model, well under a minute): the default schedule has one fault
of each kind and never waits between them.

```bash
cargo test -p ocean-daemon --test soak_faults
```

Narrow it with a name filter, for example
`cargo test -p ocean-daemon --test soak_faults -- restart network`. The
`message_id` filter covers turns sent with a caller's own id: the daemon is
killed or shut down while the turn is at the model, once and twice, with
`on_restart` set to `resume` and to `stop`, and shut down while many turns are
between two model rounds.

Long mode (8 hours or more) runs the `#[ignore]`d `long_soak` test: the same four
faults, with the schedule's seconds in real time:

```bash
OCEAN_SOAK_SECS=28800 OCEAN_SOAK_INTERVAL_SECS=600 \
  cargo test -p ocean-daemon --test soak_faults -- --ignored long_soak --nocapture
```

`long_soak` refuses a duration under 28800 seconds; with `OCEAN_SOAK_SECS` unset
it uses 28800.

| Variable | Default | Meaning |
| --- | --- | --- |
| `OCEAN_SOAK_SECS` | 150 | Schedule length in seconds, which only long mode waits out. |
| `OCEAN_SOAK_INTERVAL_SECS` | 30 | One fault per interval. |
| `OCEAN_SOAK_SEED` | 2199 | Seeds fault order; the same seed repeats the same plan. Every kind comes once before any comes again. |
| `OCEAN_SOAK_REPORT_DIR` | test temp dir | Keeps the JSON report of every fault and outcome. |

## CI

`cargo test` runs every test target of a package, so the existing CI step
`cargo test --locked -p ocean-daemon` in `.github/workflows/ci.yml` already runs
`soak_faults` in short mode. `long_soak` is `#[ignore]`d, so CI does not run it.
No workflow change is needed.
