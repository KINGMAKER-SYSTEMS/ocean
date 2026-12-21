worktree: factory/1972-ocean-store-unit-test-sqliteroom-50c934
date: 2026-12-19
time: 20:12 UTC
agent: qwen4
type: test
area: ocean-store

#1972 adds the missing integration coverage for
`SqliteRoomStore::replace_owner_identity`: a new
tests/owner_identity.rs opens an in-memory store (as tests/room_existence.rs
does), seeds owner A via `replace_owner_identity`, asserts `owner_identity`
reads it back, then replaces with owner B and asserts both fields are
overwritten. src/lib.rs is untouched.

Validation: `cargo test --locked -p ocean-store --test owner_identity` passed
(2 tests); `cargo fmt -p ocean-store -- --check` and `cargo clippy --locked
-p ocean-store --test owner_identity` completed clean.
