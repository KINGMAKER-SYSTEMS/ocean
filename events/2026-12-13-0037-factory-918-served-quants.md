# Local discovery records the quantization actually being served

- date: 2026-12-13
- time: 00:37 EST
- worktree: factory/918-capture-served-quants-from-api-s-e1e790
- agent: codex
- type: fix
- area: platform/ocean-os (ocean-daemon local discovery, ocean-providers labels)

Local model discovery now reads quantization from `/api/show`, ties cached
reports to the current `/api/tags` digest, and carries a valid report across
aliases of the same weights. Discovered model picker labels prefer that
backend-reported quantization over a quantization inferred from the tag.

Validation: the three focused `ocean-daemon` quantization regressions pass.
