# Example folder-as-agent

A working reference agent for Ocean's folder-as-agent system — copy it, rename
the folder, edit the files. Full convention: [`docs/specs/folder-as-agent.md`](../../specs/folder-as-agent.md).

## Layout

```
researcher/                      the agent name IS the folder name
├── agent.toml                   model, fallback, description, tools, capabilities
├── instructions.md              the system prompt (the only required slot)
├── skills/
│   └── summarize.md             an on-demand procedure
└── subagents/
    └── fact-checker/            a specialist child, same shape
        ├── agent.toml           must declare a `description`
        └── instructions.md
```

Identity comes from the path — you never write a `name`/`id` field. The nested `subagents/` entry is metadata for the resolver and the picker only; nothing starts it. Tasks from one agent to another are [built](../../SESSION_MESSAGES.md#tools-for-agents), but only to top-level folder agents: nothing sends a task to a `subagents/` entry yet.

## Use it

1. Copy `researcher/` into your agents root — `$OCEAN_AGENTS_DIR`, else
   `<ocean-config>/agents/` (sibling of `assistants/`) — under a name of your own,
   such as `my-researcher`: Ocean brings a `researcher` itself.
2. `GET /v1/agents` — the daemon discovers it (returns name, description, model,
   skill count, subagents).
3. Run it on a turn: `POST /v1/agent/turns` with `"agent": "my-researcher"` — the
   agent's `instructions.md` drives the turn. A wrong name is refused. Omit
   `agent` for the default surface profile (unchanged).

Set `fallback = "none"` in an agent's `agent.toml` to forbid model
substitutions. A list of exact model IDs or `provider/model` routes limits
substitutions to those entries. Omit the key to inherit daemon-wide fallback.

Hot-read: edit a file, the next turn picks it up — no rebuild.

This example is resolved by a unit test (`shipped_example_agent_resolves`), so it
stays valid as the resolver evolves.
