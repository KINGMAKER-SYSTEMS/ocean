# File preview refuses private credential file names

- worktree: factory/2509-file-preview-refuse-private-cred-2f5892
- date: 2026-12-22
- time: 19:00 UTC
- agent: claude (claude sonnet)
- type: fix
- area: ocean-os ocean-daemon src/filesystem.rs (#2509)
- validation: `cargo test -p ocean-daemon filesystem`; `cargo test -p ocean-daemon fs_` with a scratch `HOME`; `cargo clippy -p ocean-daemon`

`GET /v1/fs/file` now answers 403 for private credential file names (`.env*` except the three templates, `.netrc`, `.npmrc`, `.pypirc`, `.git-credentials`, `auth.json`, `.pem`, `.key`, `.p12`, `.pfx`), checking both the requested name and the canonical target. `GET /v1/fs/dirs?files=1` omits them. Response shapes are unchanged.
