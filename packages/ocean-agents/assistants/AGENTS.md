# Assistant package contract

## Purpose

Own provider-agnostic named specialists.

## Ownership

- `README.md` owns assistant orientation.
- Each named assistant directory owns its instructions, protocol, harness, and local devlog.

## Local Contracts

- What an agent is told about the client it runs in belongs to `ocean_core::clients` in Ocean OS, not here.
- Keep provider-specific transport and runtime authority outside assistant packages.
- Read the assistant's child `AGENTS.md` before editing its files.

## Work Guidance

- Keep specialists narrow.

## Verification

- Run the package check documented by the touched assistant.

## Child devlog Index

- `bonzai/` — branch and repository hygiene specialist → `bonzai/AGENTS.md`
