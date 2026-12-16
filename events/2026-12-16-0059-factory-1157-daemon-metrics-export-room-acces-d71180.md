worktree: factory/1157-daemon-metrics-export-room-acces-d71180
date: 2026-12-16
time: 00:59 UTC
agent: codex-rt (codex) on rt-server-1
type: feature
area: ocean-daemon /metrics (#1157)

Sample open room access states and per-room pending and failed outbox depths
at scrape time. Count projection failures without emitting misleading gauges.

Validation: cargo test --locked -p ocean-daemon --bin ocean-daemon room_metrics
passed both tests with Rust 1.97.1. Changed Rust files passed rustfmt.
