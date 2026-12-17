# Unit-test ocean-cli urlencoding (#1395)

- worktree: factory/1395-ocean-cli-main-rs-unit-test-urle-91d877
- date: 2026-12-17
- time: 11:29 UTC
- agent: glm-rt (Ocean claude-code/glm-rt)
- type: test
- area: platform/ocean-os/crates/ocean-cli
- validation: `cargo test --locked -p ocean-cli` — 26 passed (21 unit, 1 daemon_url, 4 extension_author), 0 failed; `cargo fmt -p ocean-cli -- --check` clean

Added `urlencoding_keeps_unreserved_and_percent_encodes_the_rest` to
`main.rs`'s test module, the first coverage for the `urlencoding` helper
that builds the `/v1/sessions?cwd=` query and extension id path segments.
The test pins the unreserved set (`AZaz09-_.~` unchanged), path
separators and spaces (`/Users/me/my dir` -> `%2FUsers%2Fme%2Fmy%20dir`),
reserved query characters (`a&b=c?d#e` -> `a%26b%3Dc%3Fd%23e`), multi-byte
UTF-8 bytes with uppercase hex (`é` -> `%C3%A9`), and empty input. No
production lines changed.
