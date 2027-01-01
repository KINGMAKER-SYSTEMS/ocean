---
time:      [05:00] [01-02-27]
date:      2027-01-02
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2896-fix-red-checks-on-main-build-bui-f100b9
type:      [fix]
area:      [platform/ocean-os, apps/ocean-surface] zbus patched for RUSTSEC-2026-0752
---

`platform/ocean-os/Cargo.lock` moves `zbus` and `zbus_macros` from 5.19.2 to 5.19.3 (the first patched version), which turns the `cargo deny check` step of `Lint` green. `apps/ocean-surface/crates/ocean-tauri/Cargo.lock` pinned `zbus` 5.17.0, also affected; it moves to 5.19.3, and `zbus_names`, `zvariant`, `zvariant_derive` and `zvariant_utils` move with it because 5.19.3 requires newer ones (`syn` 3 and `zcheapstr` are added).

Validation: `cargo metadata --locked` succeeds for both manifests.
