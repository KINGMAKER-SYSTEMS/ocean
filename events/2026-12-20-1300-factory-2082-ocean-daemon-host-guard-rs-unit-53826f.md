# Unit-test AllowedHosts::any_ip

- worktree: factory/2082-ocean-daemon-host-guard-rs-unit-53826f
- date: 2026-12-20
- time: 13:00 EST
- agent: ocean-claude
- type: test
- area: ocean-daemon host_guard (#2082)
- validation: `cargo test -p ocean-daemon host_guard::` passed including `any_ip_is_true_only_for_unspecified_binds`; rustfmt check clean.

New test in host_guard.rs calls AllowedHosts::any_ip for 0.0.0.0, [::] (true) and 127.0.0.1, [::1], 192.168.1.5 (false) and checks summary()["any_ip"] agrees.
