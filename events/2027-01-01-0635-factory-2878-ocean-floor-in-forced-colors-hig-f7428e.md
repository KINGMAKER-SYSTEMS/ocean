---
time:      [06:35] [01-01-27]
date:      2027-01-01
agent:     glm-rt (claude-code/claude-sonnet)
worktree:  factory/2878-ocean-floor-in-forced-colors-hig-f7428e
type:      [fix]
area:      [apps/ocean-surface/styles/observatory.css] forced-colors Ocean Floor (reducer contract §9.4)
---

The `@media (forced-colors: active)` block in `styles/observatory.css` no longer only hides the canvas scene. Each `.ocean-floor__attention-item.is-<priority>` now states its priority word ("Critical", "High", "Medium", "Low", "Info") through a `::before` so it reads before the reason, attention items drop the elevation shadow for a 1px `CanvasText` border, and `.ocean-floor__priority-shape` keeps its icon colors via `forced-colors-adjust: none`. Phase labels and attention items use borders instead of color tints, and the selected execution row (`.ocean-floor__execution-row.is-selected`, plus its children) renders in the system `Highlight`/`HighlightText` pair. CSS only; no markup changes. New `scripts/observatory-forced-colors.test.mjs` source-checks the block and is documented in `scripts/README.md`.

Validation: `node --test scripts/observatory-forced-colors.test.mjs` from `apps/ocean-surface` (4 passed).
