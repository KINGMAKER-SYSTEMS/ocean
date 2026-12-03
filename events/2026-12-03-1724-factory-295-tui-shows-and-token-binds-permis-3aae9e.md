time: [17:24 EST] [2026-12-03] America/New_York
agent: [codex] [factory run ocean-295-3aae9e, attempt 1]
worktree: [factory/295-tui-shows-and-token-binds-permis-3aae9e]
type: [fix]
area: [ocean-tui]

For issue #295, App now requires an explicit matching session on permission
requests before tracking them or forwarding them to Chat. App and Herdr share
the same session matcher. The regression covers missing and mismatched session
IDs, permission cards, keyboard decisions, submit-token binding, and skip-all
routing.

Validation from `platform/ocean-os` used a temporary directory source built
from cached registry sources and the existing lockfile.

- `cargo --config target/factory-vendor.toml test --locked --offline -j 4 -p ocean-tui --bin ocean-tui -- shell::app::tests::global_permission shell::app::tests::permission_picker_navigation shell::herdr::tests::permission_for_another_session` passed all five focused tests.
- `cargo --config target/factory-vendor.toml check --locked --offline -j 4 -p ocean-tui` passed.
- `cargo clippy --config target/factory-vendor.toml --locked --offline -j 4 -p ocean-tui --all-targets --no-deps -- -D warnings` passed.
- `cargo --config target/factory-vendor.toml build --locked --offline -j 4 -p ocean-tui --release` passed.
- Rustfmt passed for the three changed Rust files. Package-wide formatting flagged existing differences in `shell/slash.rs`.
