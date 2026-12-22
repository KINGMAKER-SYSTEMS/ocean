# Render choice components in the TUI transcript

- worktree: factory/2503-render-choice-components-as-a-li-ecce35
- date: 2026-12-22
- time: 07:51 UTC
- agent: claude (claude sonnet)
- type: feat
- area: ocean-os ocean-tui src/shell/components/chat.rs (#2503)
- validation: `cargo test -p ocean-tui choice` (4 passed); `cargo test -p ocean-tui confirm` (29 passed); `rustfmt --edition 2021 --check` clean

Added a `choice` arm to the component kind dispatch in `component_lines`. Unanswered cards show the question and a numbered option list (label, plus description when present), with a focus marker and `[x]`/`[ ]` selection markers when `multi` is set. Settled choices collapse to one `→ <labels>` line. Focus, selected ids and settled answers live in `ChatComponent` keyed by component id, reset on each mount. No key handling yet.
