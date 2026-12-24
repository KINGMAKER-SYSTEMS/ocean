# ocean-agents — public package index

This repository owns reusable agent package conventions for Ocean OS and their
public reference packages. It is public and organization-neutral.

## Boundary

Public content may define reusable mechanisms, schemas, transports, and
examples. It must not contain organization-specific assistants, campaigns,
artists, destinations, operational workflows, private repository paths, or
company knowledge.

Credentials and destinations are always runtime configuration and are never
committed.

## Assistants

| Package | Purpose |
| --- | --- |
| `bonzai` | Generic Git branch/worktree hygiene specialist |

What an agent is told about the client it runs in, such as who reads the chat
and on what screen, is not package content. Ocean OS owns those texts in
`platform/ocean-os/crates/ocean-core/src/clients/`; see
[`docs/DAEMON_INTERACTION.md`](docs/DAEMON_INTERACTION.md).

## Couriers

The router discovers `courier.toml` manifests dynamically.

| Command | Package | Mode | Purpose |
| --- | --- | --- | --- |
| `/ship` | `file-courier` | deterministic | Upload files to a confirmed Slack destination |
| `/say` | `file-courier` | deterministic | Send a message to a confirmed Slack destination |
| `/resolve` | `file-courier` | deterministic | Resolve and verify a destination |

The manifest registry is authoritative:

```bash
python3 couriers/hub/router.py list
```

## Repository contracts

- Read the nearest child `AGENTS.md` before editing.
- Add packages through manifests, not router conditionals.
- Confirm destinations before delivery; do not bypass package harnesses.
- Keep provider credentials and daemon authority outside package content.
- After meaningful changes, add one new file to the repository's root `events/`
  folder that names the worktree and the verification performed.

## Verification

- `python3 couriers/hub/router.py list`
- `python3 -m py_compile` for changed Python files
- validate changed Markdown links
- run a secret scan before public release

## Child index

- `assistants/` — named public specialists → `assistants/AGENTS.md`
- `couriers/` — manifest router, transport, and reference package →
  `couriers/AGENTS.md`
- `docs/` — public architecture and daemon contracts → `docs/AGENTS.md`
