# File preview refuses private credential folders under home

- worktree: factory/2510-file-preview-refuse-private-cred-650e04
- date: 2026-12-22
- time: 20:00 UTC
- agent: claude (claude sonnet)
- type: fix
- area: ocean-os ocean-daemon src/filesystem.rs (#2510)
- validation: `cargo test -p ocean-daemon filesystem`; `cargo clippy -p ocean-daemon`

`GET /v1/fs/file` now answers the private-file 403 for anything in `~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.config/{gcloud,gh,anthropic}`, `~/.codex`, `~/.claude`, `~/.kube`, `~/.docker` and `~/Library/Keychains`, whether or not the path exists. `GET /v1/fs/dirs?files=1` omits those files and symlinks into them. Matching ignores case and follows symlinks, including a listed folder that is one. Response shapes are unchanged.
