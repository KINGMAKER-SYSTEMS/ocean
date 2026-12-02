# integrations/ — External Host Adapters

## Purpose

This directory owns small distributable adapters that launch or connect Ocean
through third-party host extension surfaces. These adapters remain clients of
Ocean OS; they do not become alternate agent runtimes.

## Ownership

- **Scope:** `integrations/`
- **Parent contract:** `../AGENTS.md`
- **Runtime authority:** remains in the daemon, `ocean-agent`, and
  `ocean-runtime`

## Local Contracts

- Read the target host's current public extension documentation before changing
  its adapter.
- Keep host manifests and launcher code thin. Provider calls, sessions,
  permissions, tools, and transcripts remain daemon-owned.
- Host lifecycle projections must derive from authoritative Ocean client events,
  fail open, and never block a turn or terminal event loop.
- Never label these packages as Ocean daemon tool plugins; `crates/ocean-plugin`
  owns that separate subprocess ABI.
- After a meaningful change, refresh this index and append the work to the
  canonical monorepo-root `events.md` under the root ledger contract.

## Adapter Index

| Path | Host surface | Entry point | Narrow validation |
|---|---|---|---|
| `coding-engines/` | Bounded foreground native CLI handoff through existing Ocean Bash | `worker.py`, `SKILL.md` | `python3 -m unittest discover -s integrations/coding-engines -p 'test_*.py'` |
| `coding-hosts/` | Grok Build, Cursor, Claude Code and Codex shared Ocean MCP context | `connect.py` | `python3 -m unittest discover -s integrations/coding-hosts -p 'test_*.py'` |
| `grokbot/` | Authenticated Grok Bot control over existing Ocean turns | `run.py` | `python3 -m unittest discover -s integrations/grokbot -p 'test_*.py'` |
| `herdr/` | Herdr workflow plugin and managed Ocean pane | `herdr-plugin.toml`, `start.py`, `run-ocean.sh` | `python3 -m unittest integrations/herdr/test_start.py && sh -n integrations/herdr/run-ocean.sh` |
| `ocean-buddy/` | Native Apple Watch/iPhone foreground Realtime voice apps plus package-level bounded card and sensor-mock logic | `OceanBuddy.xcodeproj`, `Package.swift`, `Sources/OceanBuddyCore/OceanBuddyRealtimeController.swift` | `swift test --package-path integrations/ocean-buddy` plus the iOS/watchOS generic simulator builds in `ocean-buddy/AGENTS.md` |
| `ocean-crew-demo/` | Tangible local dependency-workflow proof over existing daemon agent turns; explicitly not the production Crew engine | `crew.py`, `demo-workflow.json` | `python3 -m unittest integrations/ocean-crew-demo/test_crew.py` |
| `ocean-imessage/` | Operator-managed local macOS iMessage reader/sender for an enrolled team roster, each member on their own session under their role's named agent; metadata-only extension package pending a separately ratified privileged-service boundary | `Package.swift`, `Sources/OceanIMessage/OceanIMessageMain.swift` | `swift test --package-path integrations/ocean-imessage && swift build --package-path integrations/ocean-imessage` |

## Child Devlog Index

- `coding-engines/` — bounded Grok Build/Cursor CLI handoff, native approvals retained → `coding-engines/AGENTS.md`

- `grokbot/` — scoped MCP session/model control inheriting operator daemon policy → `grokbot/AGENTS.md`

- `coding-hosts/` — explicit, config-preserving shared-context connections for coding hosts → `coding-hosts/AGENTS.md`

- `ocean-buddy/` — native Apple device shells and shared bounded Buddy transport → `ocean-buddy/AGENTS.md`
- `ocean-crew-demo/` — local durable workflow demo over existing Ocean turns → `ocean-crew-demo/AGENTS.md`
- `ocean-imessage/` — operator-managed team-roster iMessage adapter, role-to-agent boundary, and privileged-service constraints → `ocean-imessage/AGENTS.md`
