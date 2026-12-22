# Room agent `tools = []` means no tools (#2513)

- Agent: claude (claude-sonnet)
- Branch: factory/2513-make-an-explicit-tools-mean-no-t-6b5653
- `ocean-daemon/src/room_agent_authority.rs`: `ResolvedPackage.tool_allowlist` is now `Option<Vec<String>>`, carried from `effective_tools()` without flattening. `Some(empty)` calls `control.without_tools()`; a non-empty list calls `with_tool_allowlist`; `None` leaves the control unchanged.
- Test added: `explicit_empty_tools_admit_as_some_empty_and_missing_key_as_none`.
