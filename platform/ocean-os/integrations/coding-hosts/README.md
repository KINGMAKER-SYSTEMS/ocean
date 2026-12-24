# Coding hosts sharing Ocean

Grok Build, Cursor, Claude Code and Codex can read the same Ocean rooms, session
metadata and authorized project resource metadata through `ocean-mcp`. Native
Claude, Codex and GLM model selection remains in Ocean: use the current daemon's
`GET /v1/models` rather than duplicating model aliases or credentials here.

This is the shared-context connection, **not native coding-worker dispatch**.
Ocean still owns its sessions, membership and permissions. Each external host
retains its own transcript and tool policy. Connecting MCP does not make Ocean
mediate that host's native shell/edit tools or share its subscription.

## Connect

Build the current bridge from an authorized source checkout:

```sh
cargo build --locked -p ocean-mcp --bin ocean-mcp
python3 integrations/coding-hosts/connect.py \
  --host grok --host cursor --mcp /absolute/path/to/ocean-mcp
# Inspect the preview, then repeat with --apply to write.
```

`--host` is repeatable; omitting it selects all four hosts. Configuration targets:

- Grok Build: `~/.grok/config.toml`, `[mcp_servers.ocean]`
- Cursor editor/Agent: `~/.cursor/mcp.json`, `mcpServers.ocean`
- Claude Code: `~/.claude.json`, `mcpServers.ocean`
- Codex: `~/.codex/config.toml`, `[mcp_servers.ocean]`

The adapter requires Python 3.11+ on macOS/Linux, validates bridge discovery without inference,
and rejects legacy bridges exposing direct `ocean_prompt`. It never overwrites
an existing differing Ocean definition. Review existing entries separately;
settings carrying environment, approval or disabled state are not normalized.
Other servers and settings remain intact; existing TOML bytes remain a prefix.

Apply writes owner-only files and, for each existing file, an owner-only sibling
`.ocean-backup-*`. Keep those backups private: they can contain the host's other
settings. Preflight precedes writes, but multiple host files are not one atomic
transaction; successful writes are reported individually. Reload the affected
host to discover its server. This does not auto-approve the server or its tools.

## Working together

1. Read the authorized project room and relevant resource metadata before work.
   A read without a cursor holds the newest messages: pass its `prev_seq` as
   `before_seq` for older ones. To read on from a message you know, pass its
   `seq` as `after_seq`, then `next_seq`.
2. Assign one builder per branch/worktree. Other engines review the exact commit;
   sharing context is not permission for concurrent edits in one dirty checkout.
3. After an explicitly authorized handoff, post the branch, commit, changed paths,
   verification and next action to the existing project thread. Label the source
   engine in the body; that label is provenance, not an authenticated identity.
4. Keep credentials out of prompts and handoffs. Do not auto-join rooms, widen
   membership, or retry a mutation whose acknowledgement is unknown.

Only the daemon decides access and author attribution. Current MCP discovery
omits direct prompt execution; room posts are not a replacement for a bounded,
submitter-owned worker execution and permission bridge.

## Host references

- [Grok Build headless/ACP](https://docs.grok.com/build/cli/headless-scripting)
- [Cursor/Grok Build MCP](https://cursor.com/docs/context/mcp)
- [Claude Code MCP](https://code.claude.com/docs/en/mcp)
- [Codex MCP](https://developers.openai.com/codex/mcp/)
