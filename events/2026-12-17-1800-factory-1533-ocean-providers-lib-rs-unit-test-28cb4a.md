# ocean-providers: direct unit tests for account_label_order

- worktree: factory/1533-ocean-providers-lib-rs-unit-test-28cb4a (off main 4f095719)
- date/time: 2026-12-17 18:00 EDT
- agent: qwen4 (codex qwen4-35b-a3b, AgentsWorld factory run ocean-1533-28cb4a)
- type: test
- area: platform/ocean-os/crates/ocean-providers

- Issue #1533: the private `account_label_order` in `crates/ocean-providers/src/lib.rs`, which orders
  backup-login labels for `provider_accounts` (numeric labels by value, numbers before names, otherwise
  lexical), had no direct unit test.
- Added four tests to the existing `backup_account_tests` module in lib.rs: numeric comparison by value
  (`"2"` < `"10"`, equal values Equal), numbers before names (`"9"` < `"alpha"`, `"alpha"` > `"3"`),
  lexical fallback and equality for names, and sorting `["work", "10", "2", "home", "1"]` into
  `["1", "2", "10", "home", "work"]`. Test-only; no production code changed.
- `crates/ocean-providers/AGENTS.md`: noted the direct unit-test coverage in the `provider_accounts` bullet.
- Validation (studio, macOS): from platform/ocean-os, `cargo test -p ocean-providers account_label_order`
  — 4 passed, 0 failed; `cargo test --locked -p ocean-providers --lib backup_account` — 9 passed;
  `cargo fmt -p ocean-providers -- --check` clean.
