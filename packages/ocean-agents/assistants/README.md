# Assistants

Assistants are named, provider-neutral specialists: a folder with instructions
for the agent and, where the work needs it, a harness with deterministic tools.

| Package | Purpose |
| --- | --- |
| [`bonzai`](bonzai) | Generic Git branch and worktree hygiene |

The texts that tell an agent who reads its chat and on what screen are part of
Ocean OS. An operator can replace one of them with a file in Ocean's
configuration folder; see
[`docs/DAEMON_INTERACTION.md`](../docs/DAEMON_INTERACTION.md).

## Adding a specialist

A public package must be reusable without organization-specific accounts,
knowledge, destinations, media, or operating procedures. Add its folder, update
the indexes, and run the package's checks.
