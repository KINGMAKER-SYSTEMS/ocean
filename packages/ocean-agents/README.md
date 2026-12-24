# ocean-agents

Provider-agnostic agent packages and package tooling for
[Ocean OS](https://github.com/Risingtides-dev/ocean-os).

This public repository contains reusable mechanisms only: package conventions,
generic delivery transport, and reference packages. Credentials, destinations,
organization-specific agents, production workflows, campaign material, and the
private shared knowledge plane are not part of it.

Ocean OS is provider-neutral by design. Package protocols here do not depend on
a specific model provider, while deterministic transport and I/O stay in narrow
harnesses that any runtime can drive.

**Start with [`AGENTS.md`](AGENTS.md)** for the package index and repository
contracts.

## Package families

| Group | Purpose | Included references |
| --- | --- | --- |
| [`assistants/`](assistants) | Named specialists | The Bonzai git-hygiene specialist |
| [`couriers/`](couriers) | Manifest-discovered delivery packages over shared transport | Generic `file-courier` with `/ship`, `/say`, and `/resolve` |

The live courier registry comes from the manifests:

```bash
python3 couriers/hub/router.py list
```

## Layout

```text
ocean-agents/
├── assistants/
│   └── bonzai/               # public named-specialist reference
├── couriers/
│   ├── hub/router.py         # manifest discovery and dispatch
│   ├── transport/            # shared delivery transport
│   └── file-courier/         # generic reference package
├── docs/                     # package/runtime architecture
└── README.md
```

## Courier example

```bash
python3 couriers/hub/router.py resolve /ship
python3 couriers/hub/router.py run --dry-run /ship --channel C0123ABCD
```

To run the reference package directly:

```bash
cd couriers/file-courier
cp courier.env.example courier.env
bin/courier resolve "https://workspace.slack.com/archives/C0123ABCD"
bin/courier send --channel C0123ABCD
```

Always confirm a destination before sending. Never hardcode tokens or channel
IDs; use runtime environment/configuration.

## Repository boundary

This repository is intentionally reusable and organization-neutral. Private
agent deployments may consume these packages and conventions, but their SOPs,
media, destinations, operational ledgers, and company knowledge remain in
private repositories and services.

The public Ocean repositories are:

- [`ocean-os`](https://github.com/Risingtides-dev/ocean-os) — Rust runtime,
  daemon, tools, and TUI;
- [`ocean-surface`](https://github.com/Risingtides-dev/ocean-surface) — thin
  client surfaces; and
- **`ocean-agents`** — reusable package conventions and reference packages.

`ocean-bedrock` is a private, optional authenticated knowledge/data plane for
team deployments. Ocean OS and every public package must remain useful without
it. See [`docs/OCEAN_PROJECT_MAP.md`](docs/OCEAN_PROJECT_MAP.md).

## License status

No repository-wide license has been granted yet. A license and contribution
policy will be added after the provenance and governance review is complete.
