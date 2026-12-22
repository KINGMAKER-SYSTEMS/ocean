# Validate temporary-profile seeds against everyday Chrome roots before mutation

- worktree: factory/2040-validate-temporary-profile-seeds-f66db8
- date: 2026-12-21
- time: 05:33 UTC
- agent: ocean-glm
- type: feature
- area: ocean-browser launch::prepare_isolated_profile seed validation (#2040, part of #2017)
- validation: `cargo test -p ocean-browser --features legacy-chromium` (30 passed); `cargo test -p ocean-browser`; `cargo clippy -p ocean-browser --features legacy-chromium -- -D warnings` (clean); `cargo check --workspace` (clean).

`prepare_isolated_profile` now validates an optional seed profile before the
destination directory is created: `chrome_user_data_roots(env)` lists macOS,
Linux and Windows everyday Chrome user-data roots (release channels, Chromium,
plus `CHROME_CONFIG_HOME`, `XDG_CONFIG_HOME`, `LOCALAPPDATA`), with an injected
env lookup so tests never touch the process environment; `canonical_existing`
resolves existing paths through symlinks; and `validate_seed(seed, temp_root)`
rejects missing seeds, file paths, seeds inside or equal to any everyday root or
its canonical/symlink alias, and a temporary root located inside the seed. The
seed copy itself remains unimplemented (#2017 follow-up); a validated seed
leaves the session directory empty.
