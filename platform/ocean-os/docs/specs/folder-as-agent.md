# Folder-as-Agent — spec

> **Ownership note (2026-07-13, changed 2026-12-23):** folder discovery, named-agent steering, and tool narrowing remain shipped compatibility behavior. The `subagents/` tree and `AgentDef.subagents` field are metadata only; nothing starts them. Letting a session give one of them a task is core, and planned in [`SESSION_MESSAGES.md`](../SESSION_MESSAGES.md). Graphs, joins, and retries belong to extensions.

## Context

Without a folder, all an agent is told besides the compiled `BASE_SYSTEM_PROMPT`
is which **client** it speaks through: `client_type` (TUI/WEB/CLI/voice/…) finds a
row in `ocean_core::clients`, and `crates/ocean-agent/src/client_text.rs` adds that
row's text. A client is not a *named agent* with its own config, tools, skills,
and child agents.

The goal: make an agent a **folder on disk** — the way an eve.dev / Next.js app
is a folder — Rust-native, read by the daemon, with identity derived from the
path. A coworker authors an agent by dropping files in a directory; the daemon
classifies and resolves it when invoked. No `agent.ts`, no TypeScript — Rust
reads `agent.toml` + `instructions.md`.

## Layout

```text
agents/
  <name>/
    agent.toml        runtime config: model, fallback, description, tools, capabilities, yolo, local_only
    instructions.md   base system prompt (the only required slot)
    skills/*.md       on-demand procedures, discovered by filename
    tools/*           tool allowlist entries, discovered by filename stem
    subagents/<id>/   nested agents, same shape, recursive
```

Identity comes from the path: `agents/researcher/` IS the agent `researcher`.
No `name`/`id` field is ever written in a file (matches eve's naming rule). A
folder with neither `instructions.md` nor `agent.toml` is not an agent.

An `agent.toml` with a key that Ocean does not know is refused, and the error
names the nearest known key. `ocean agents lint` checks every folder.

Implemented in `crates/ocean-agent/src/agentdir.rs`:

- `discover(root) -> Vec<String>` — list agent names under a root
- `resolve(root, name) -> Result<AgentDef, ResolveError>` — the daemon's
  classification entry point; walks one folder into an `AgentDef`
- `AgentDef::system_prompt()` — the agent's `instructions.md`, or `None` →
  caller falls back to the compiled base prompt
- `AgentDef::effective_tools()` — `agent.toml` `tools` merged with `tools/`
  filename stems

Hot-read: the daemon reads the tree live, so editing a prompt is picked up on
the next turn — same contract as today's surface profiles. No build step.

## The capability question: can a crate be sideloaded without a daemon rebuild?

Yes — but **not** by `dlopen`-ing a Rust `rlib`. Rust has no stable ABI, so
loading compiled Rust straight into the daemon process is the unsafe/fragile
path and is rejected. Instead, every source of tools is a
`CapabilityProvider` (`crates/ocean-runtime/src/capability.rs`) folded into the
per-session `CapabilityRegistry`. The daemon binary stays frozen; it just
discovers more providers at runtime. Three sideload tiers, cheapest first:

| Tier | What | Rebuild daemon? | Machinery (exists today) |
| ---- | ---- | --------------- | ------------------------ |
| 0 — data agent | `agent.toml` + `instructions.md`, binds built-in tools by name | No | `agentdir` (this spec) + built-in tools |
| 1 — subprocess capability | a crate-as-binary (or any language) speaking JSON-RPC over stdio; tools fold in via `SubprocessPlugin` | No — separate compilation unit | `ocean-plugin/src/subprocess.rs`, `transport.rs` |
| 1b — subprocess *provider* | a whole agent CLI (`claude -p`, `codex exec`) as a model provider, deep mode | No | `docs/specs/subprocess-provider.md` |
| 2 — WASM skill pack | compiled tools as `.wasm`, run in a `wasmtime` sandbox in-process | No | `ocean-plugin/src/lib.rs` (architected; `wasm` feature pending) |

`agent.toml`'s `capabilities` field limits what the agent's turns may use:

```toml
model = "anthropic/claude-opus-4.8"
description = "deep researcher"
capabilities = [
  "builtin:read",                     # one tool by name; "read" works too
  "mcp:linear",                       # every tool of one configured MCP server
  "subprocess:scrape",                # every tool of one plugin
]
```

A list with entries is the whole set: a tool it does not cover is not offered. The
agent's own `[[subprocess_capability]]` tools need no entry. An omitted or empty
list sets no limit. `tools` narrows as well, so a tool has to pass both. As with
`tools`, a limited turn cannot run on a model that a native command-line tool
serves. The field loads nothing.

Room and device grants, such as `room_post` or `device:studio:status`, belong in the
same list. A Room's owner approves them, and that approval limits the Room turn
instead. They give a direct turn no tool, so a list of nothing else leaves it
without tools. `ocean agents lint` reports such a list, and an entry it does not
recognise.

## Why this split (agents = data, capabilities = crates)

If every agent were literally a compiled Rust crate, adding an agent would mean
`cargo build` + daemon restart — killing the filesystem-first, edit-and-next-turn
hot-read that makes the model good. So: **agents are data** (a folder anyone can
author and download), **capabilities are crates** (the compiled tool surface the
agent binds to). A specialist that genuinely needs compiled Rust ships as a
tier-1 subprocess binary or tier-2 WASM pack — sideloaded, never recompiling the
daemon.

## What's built vs. next

**Built (shipped 2026-06-24):**

- `agentdir` resolver + config + discovery + traversal guard, unit-tested
  (`cargo test -p ocean-agent agentdir`).
- Daemon classification: the `agents/` root (env `OCEAN_AGENTS_DIR`, else
  `<config>/agents`), `GET /v1/agents` (returns summaries —
  `{name, description, model, skills, subagents}` — for a picker) and
  `GET /v1/agents/{name}` (full resolved def).
- The `agent` field on `AgentTurnRequest`: when set, the turn runs as that agent,
  with its `instructions.md` in the system prompt. A name that does not resolve
  refuses the turn with 400 `named_agent_unavailable` before anything is saved. A
  turn that was running when the daemon restarted ends as failed with the same
  reason if its agent is gone. Without `agent`, or with a blank one, plain Ocean
  runs.
- Two agents of Ocean's own, `researcher` and `reviewer`, which the daemon puts into the
  agents root. They are made to be [helpers](../SESSION_MESSAGES.md#helpers), and their
  files are in `crates/ocean-agent/agents/`.
- A tested reference agent at `docs/examples/agents/researcher/` (resolved by the
  `shipped_example_agent_resolves` test) to copy-and-adapt.
- Tool narrowing: a named agent's `tools` allowlist restricts the turn's toolset
  (a name no tool source of the turn provides refuses the turn; it never
  widens). `narrow_tools`, `refuse_unknown_tools` and the `tool_allowlist`
  channel on `PromptControl`.

- Permissions: `yolo = false` keeps the agent's turns out of skip-all; they run in
  automatic mode at most. `yolo = true` gives nothing, because only the daemon's
  own permission mode can skip approvals, and `ocean agents lint` reports it.

- Model-honoring: a named agent's `agent.toml` `model` drives the turn when the
  request didn't pin a `model_id`. A package model that does not resolve stops
  the turn with that reason, whatever `fallback` says. Model selection accepts Ocean's aliases and qualified picker IDs
  (see `GET /v1/models`).
- Model fallback: omit `fallback` to use the daemon's normal fallback order.
  Set `fallback = "none"` to forbid stand-ins, or set a list such as
  `fallback = ["claude-opus-5-5", "ollama/qwen4:35b"]` to allow only matching
  candidates from that order. A bare model ID matches any provider. A
  qualified ID matches one route. Matches are exact, including the peer suffix
  for mesh models. An empty list allows no stand-ins. The same rule applies
  before the turn and to every model round that failed before it showed
  anything, including local/mesh fallback. Explicit per-turn model selection and retries with
  another login on the selected route still work normally. If no allowed
  stand-in is ready, the turn reports the requested model and why it failed.

- Capability binding — **tier 1 (subprocess), shipped (A2):** an agent folder's
  declared `[[subprocess_capability]]` entries are launched per-turn as
  `ocean-plugin` `SubprocessPlugin`s and merged into that turn's
  `CapabilityRegistry`, so the agent's declared tools become callable alongside
  the built-ins (namespaced `plugin__<name>__<tool>`, permission-gated). Each
  entry is a concrete, launchable spec:

  ```toml
  [[subprocess_capability]]
  name = "scrape"                  # namespaces its tools; defaults to command stem
  command = "./tools/scrape"       # relative entries resolve against the agent folder
  args = ["--stdio"]
  cwd = "."                        # optional
  env = { API_BASE = "https://…" } # optional extra child env
  ```

  Fail-soft: a spec whose command can't spawn is logged and skipped — it never
  kills the turn (mirrors the model-honoring fail-soft path). Reuses
  `ocean-plugin`'s subprocess JSON-RPC wholesale. Bound at the `ocean-agent` turn
  layer via `PromptControl::with_agent_capabilities`; the daemon reads the caps
  off the resolved `AgentDef` and threads them onto the turn.

**Next (separate PRs):**

1. Capability binding, remaining tier: tier-2 WASM skill packs, sideloaded as that
   `ocean-plugin` lane lands.
2. Map eve-style gateway model ids (`anthropic/claude-opus-4.8`) to Ocean aliases
   so `agent.toml` `model` can accept either format.
