# Browser tools click the right thing, say what changed, and fit small models

- worktree: fix/browser-tools-tell-the-truth
- date: 2026-12-22
- time: 06:25 UTC
- agent: Claude Opus 5.6
- type: fix
- area: ocean-os browser tools
- validation: `cargo test --locked -p ocean-browser`; `-p ocean-browser --features legacy-chromium --test smoke -- --ignored a_`; `-p ocean-runtime --features legacy-chromium --lib browser -- --include-ignored`; clippy on both crates with that feature.

Element refs are tied to one page read and never click a different element. Each action reports what changed on the page. Page reads and screenshots are sized to the model's context window. Password field values are no longer read out.
