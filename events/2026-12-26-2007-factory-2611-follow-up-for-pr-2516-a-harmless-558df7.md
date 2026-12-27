time:      [20:07] [12-26-26]
agent:     [ocean-ec] [gpt-6.2-sol]
worktree:  factory/2611-follow-up-for-pr-2516-a-harmless-558df7
type:      [bug-report]
area:      [backend]

PR #2776 CI failed while linking the daemon with a full disk. Reduce development and inherited test profile disk use with line-table debug information and no incremental caches, keeping release builds and CI test coverage unchanged. Validation: cargo fmt --check -p ocean-daemon -p ocean-runtime passed; cargo test --locked -p ocean-daemon --bin ocean-daemon filesystem passed all 22 tests. Local Clippy on Rust 1.98.1 stopped on a chunks_exact lint in ocean-runtime; hosted CI uses Rust 1.97.0.
_________________________________________________________________________________
