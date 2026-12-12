# Refresh the Kimi Code model menu

- date: 2026-12-12
- time: 04:25 UTC
- agent: codex-rt (codex)
- worktree: factory/788-offer-the-current-kimi-coding-pl-048899
- type: fix
- area: Ocean OS provider catalog and routing (#788)

The Kimi Code menu lists K3.1 Pro, K3.1 Pro Highspeed, K2.8 Preview and
K2.7 Code Highspeed. The provider aliases select K3.1 Pro, and K3 and K3-256k
remain routable for pinned sessions. The December 11 subscription catalog
confirmed the ids and context windows. Live turns remain unverified because
the lapsed subscription returned HTTP 403.

Validation: `cargo test -p ocean-providers --locked --quiet` passed all 106
tests with an isolated Codex home, including menu membership, wire ids,
context windows and legacy pins. The package formatter check passed. Package
Clippy completed with four pre-existing needless-borrow warnings.
