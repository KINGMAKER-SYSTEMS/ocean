# Unit-test render_hover and render_symbols in ocean-lsp tool.rs (#1450)

- worktree: factory/1450-ocean-lsp-tool-rs-unit-test-rend-d74bf2
- date: 2026-12-17
- time: 14:49 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-lsp
- validation: `cargo test --locked -p ocean-lsp render_` (6 passed, 5 new), run
  from platform/ocean-os; `cargo fmt --check -p ocean-lsp` clean;
  `cargo clippy --locked -p ocean-lsp --tests` clean.

Added five unit tests to the existing `#[cfg(test)]` module of
`ocean-lsp/src/tool.rs`, calling `render_hover` and `render_symbols` directly:
hover contents in all shapes (bare string; `{kind,value}` object keeps only
`value`; array joins strings and objects line-wise); missing/null/whitespace
contents report "(no hover info)"; 5000 ASCII chars cut at 4000 + "…"; text
whose byte 4000 falls inside the two-byte "é" backs up to the previous char
boundary (cut at 3999 + "…") with no panic; symbols: non-array and empty
results report "(no results)", kind 12 maps to "function" with
`name\t/path:line` columns, kinds 0/99/missing and missing name render "?",
missing location renders an empty column, and 51 symbols cap at 50 rows +
"[+1 more]". No production lines changed.