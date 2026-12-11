# Readable FLOW rail: agent rows, daemon host card, factory line

- date: 2026-12-11
- time: 05:08 UTC
- worktree: feat/flow-readable-rail
- agent: claude-code (claude-opus-5-5)
- type: feature
- area: platform/ocean-os/crates/ocean-tui (FLOW rail), platform/ocean-os/crates/ocean-daemon (GET /v1/host)

The compact FLOW rail drew the Observatory topology as a rotating braille
cloud and said "waiting for execution" when empty. It now draws text
(`ocean-tui/src/shell/flow_panel.rs`): an AGENTS list with one two-line row
per execution (status glyph, label, elapsed; model alias and running tool, or
the status in words), children indented, live and newest work first, finished
rows dim and dropped ten minutes after their last activity; a HOST card with
load against cores, memory and swap of the daemon's box; and an optional
FACTORY line with AgentsWorld working / CI / queued / needs-you counts,
hidden when that API does not answer. The empty rail shows HOST and FACTORY.
The 3D graph is unchanged and is only the expanded (Enter) view.

New credential-free daemon route `GET /v1/host` (`ocean-daemon/src/host.rs`)
reads `/proc` at request time and answers `available: false` with nulls where
there is no `/proc`. Both route lists, the 153-route baseline, the operator
guide quick reference and both crate AGENTS.md files name it.

Ported from Risingtides-dev/ocean-os#542 (legacy repository, closed). Before
porting, canonical main was checked: the FLOW rail was still the dot graph,
no host-metrics route existed, and Observatory `ToolStarted` still carries
only the tool name and model alias, with no arguments or round counts, so
the rail shows neither.

## Validation

- `cargo fmt -p ocean-tui -p ocean-daemon -- --check`: passed.
- `cargo test --locked -j 2 -p ocean-tui -- flow_ workflow_graph`: 22 passed,
  0 failed (flow_panel, workflow_graph and the two app FLOW render tests).
- `cargo test --locked -j 2 -p ocean-daemon --bin ocean-daemon -- host::tests route`:
  67 passed, 0 failed (host tests, route lists, 153-route baseline, operator
  guide and ARCHITECTURE.md parity).
- The first run found two failures, both fixed in this branch: the 28-column
  test expected the tersest factory wording where 26 cells fit a longer one,
  and `docs/ARCHITECTURE.md` still stated 152 routes.
- No release build was made.
