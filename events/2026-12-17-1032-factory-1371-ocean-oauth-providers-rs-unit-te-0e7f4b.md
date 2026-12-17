# Unit-test split_code_fragment (#1371)

- worktree: factory/1371-ocean-oauth-providers-rs-unit-te-0e7f4b
- date: 2026-12-17
- time: 10:32 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-oauth
- validation: `cargo test -p ocean-oauth providers::tests::split_code_fragment --locked`

Added five tests to `providers.rs`'s test module covering the manual-paste
`code#state` splitter `split_code_fragment`: fragment present (`abc#xyz`),
no fragment (`abc`, original state kept), empty fragment (`abc#`, original
state kept), leading hash (`#xyz` → empty code), and only the first `#`
splitting (`a#b#c`). No production lines changed. One unrelated pre-existing
failure (`chatgpt_id_token_array_audience_without_client_is_rejected`) was
confirmed to fail on the clean base tree as well.
