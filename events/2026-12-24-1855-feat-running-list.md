# Corrections to the activity store and the host sessions list

- worktree: feat/running-list
- date: 2026-12-24
- time: 18:55 UTC
- agent: Claude Opus 5.6
- type: review
- area: ocean-os ocean-daemon `GET /v1/host-sessions`, restart sweep; ocean-observatory `compact`
- validation: on Linux: `cargo test --locked -p ocean-observatory -p ocean-daemon` (all passed, 1 ignored) and `cargo test --locked -p ocean-tui workflow_graph`; `cargo clippy --locked --all-targets` for the three crates reports problems only in lines that this branch does not change; `cargo xtask docs-check`. Nine parts of the corrections were undone one at a time, and each time one or two tests failed. Windows was not run.

A review found that three statements of the two entries before this one did not hold.

An opened chat was `finished` in a snapshot only. The live event still said `admitted`, so a terminal that was already connected went on counting every new chat as working. Now the event itself says `finished`, and the stored row and the snapshot agree with it. The snapshot rule stays for rows that older versions stored.

The one rewrite of the file waited for a moment without an unfinished turn, which a busy daemon never has. It now happens at startup, after the restart sweep and before any turn, and only there. The first start after an update takes longer by the time of that rewrite. If the disk has no room, the next start tries again.

A host session was called by its first typed words almost always, because Claude Code and Pi write a name after the first message. Both ends of a session file are now searched for names: the user's last name counts first, then the program's, then the typed words. A session that begins with a large pasted picture is no longer left out, one-off `claude -p` runs are, and on Windows the user's profile folder is used.

"Only a caller on the same computer" looked at the two socket addresses, and a tunnel or `tailscale serve` on this computer passed that. The route now uses the rule that the extension changes use: a loopback connection, a loopback name in `Host`, and no mark of a proxy. A front that writes a loopback `Host` and adds no mark still looks local, and the operator guide says so. A daemon that listens only on another address does not give the list.
