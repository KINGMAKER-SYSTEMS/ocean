# Test TurnMetrics::record_observer_token_rotation_failure running total

- worktree: factory/2101-ocean-daemon-metrics-rs-unit-tes-90e4bc
- date: 2026-12-20
- time: 13:00 EST
- agent: ocean-claude
- type: test
- area: ocean-daemon metrics (#2101)
- validation: `cargo test -p ocean-daemon metrics::tests` in platform/ocean-os.

New metrics::tests test calls record_observer_token_rotation_failure directly (returns 1, 2, 3) and checks the rendered Prometheus counter and its HELP/TYPE lines.
