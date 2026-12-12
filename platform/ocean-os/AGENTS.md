# Ocean OS — Devlog Root

## Room profile GitHub pin review (#820)

- Pinned repository remotes now use the strict GitHub remote parser; legacy unpinned remote acceptance is unchanged.
- Profiles reject a second complete repository pin, while still allowing multiple unpinned repositories.
- Profile projections retain the logical pin and slot name but omit resolver configuration for pinned repos. Unpinned repo projection remains unchanged.
- Validation: `cargo test --locked -p ocean-daemon room_profile::tests` passed (7 tests). Workspace-wide `cargo fmt --all -- --check` reports pre-existing formatting differences in unrelated ocean-hashline and ocean-oauth files; no unrelated formatting changes were made.
