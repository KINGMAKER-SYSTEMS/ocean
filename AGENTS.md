# KINGMAKER Ocean — Devlog Root

## Purpose

Public canonical workspace for Ocean runtime, clients, and reusable packages.
All four Kingmaker maintainers work from this repository.

## Ownership

- Canonical repository: `KINGMAKER-SYSTEMS/ocean`. New code, branches, PRs, and releases for public components belong here, not the personal source repositories.
- Maintainers: `Risingtides-dev`, `ecfromthedc`, `jakebalik-bit`, and `jayvespertine`; each retains admin access. Public visibility grants no contributor push or merge rights.
- `KINGMAKER-SYSTEMS/ocean-private` owns private Bedrock implementation, production assistants, SOPs, company research, and historical mixed-repository records.

## Local Contracts

- Read this file and every applicable child `AGENTS.md` before editing.
- Never import `org/`, `services/`, private deployments, production data, credentials, or mixed historical branches into this repository. Port selected public-component diffs onto public `main`.
- Preserve component build systems, licenses, notices, and trademark restrictions. Public use must not require private components.
- Keep runtime authority in Ocean OS; Surface renders state and gathers intent; reusable packages stay organization-neutral.
- Security reporting and support routing live in the root `SECURITY.md` and `SUPPORT.md`; GitHub reads the policy only from the repository root or `.github/`. Do not add a second policy under a component.
- Record meaningful work in one new repository-root `events/YYYY-MM-DD-HHMM-<branch-slug>.md` file, naming the branch/ref in `worktree:`, time, date, agent, type, area, and validation. Commit the entry before final head review and checks.
- Existing event entries and legacy `events.md` are frozen history: never edit, append to, or delete them. The release owner holds the reviewed branch through merge; do not advance frozen heads solely for checkpoint or ledger documentation. Imported historical ledgers remain private.
- After changes, update the nearest owning devlog and affected child indexes.

## Work Guidance

- In an authorized completion cycle, validate and independently review the exact current head, preserve required builds and explicit holds (including issue #54's current-head independent approval), then merge ready routine repairs without routine reauthorization. Source review comments are not maintainer approval. Never bypass protections. Deployment, paid-provider use, and live posting require their own authority.
- Automatic Actions test, lint and check every package a pull request can affect, in jobs that run side by side; the required checks `Build Ocean` and `Build Surface` judge them. The owner's plan of 2026-12-22 replaced the older rule against separate test, lint and audit jobs. Permissions stay read-only and every job is bounded.
- Build Ocean daemon, TUI, CLI, ACP, MCP and their dependencies; Surface builds its real web bundle, proxy, Tauri shell, and editor extension. Release packaging keeps release profiles.
- While you work, run targeted checks for the actual change; the pull request runs the rest. MSRV and compatibility matrices stay local.
- A new tool has to show that it is used. It gets a row in `platform/ocean-os/docs/new-tools.toml` with the day it came, the clients that are offered it from the first request on, and the fewest uses a week that make it worth its place. The weekly count (`ops/ocean_week.py`) says how often it was used. After two weeks below that number change its description or its place, once. After four weeks remove it.
- The longest files only get shorter. `platform/ocean-os/docs/file-size-limits.txt` says how many lines each may have, and its numbers may only fall. Put new code into a file of its own; when a file there needs a line, take one out of it.
- A pull request that only adds tests names the bug that they reproduce. Without one it is closed.
- Keep UI minimal: no emoji, sparkle icons, marketing copy, redundant controls, or instructional labels compensating for unclear interaction.
- Preserve dirty checkouts. Do not archive or delete personal source repositories as part of this migration.

## Verification

- `.github/AGENTS.md` owns workflow and scope verification.
- Each component owns narrow source checks and build commands.
- Scan the publication snapshot for credentials and review private-boundary exclusions before publication.

## Child devlog Index

- `.github/` — conditional build workflow → `.github/AGENTS.md`
- `platform/ocean-os/` — runtime, daemon, and tool contracts → `platform/ocean-os/AGENTS.md`
- `apps/ocean-surface/` — client contracts → `apps/ocean-surface/AGENTS.md`
- `packages/ocean-agents/` — reusable package contracts → `packages/ocean-agents/AGENTS.md`
- `docs/` — canonical repository migration, split boundary and team setup → `docs/AGENTS.md`
