# ocean-hands — Computer-Control Parts

## Purpose

Own the parts Ocean needs to act on a native app: today, only the grammar of the
command lines a model writes. Web pages stay with `ocean-browser`.

## Ownership

- **Scope:** `crates/ocean-hands/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Does not own:** screen reading, mouse or keyboard input, permission prompts,
  model calls or tool wiring. None of those exist here yet.

## Local Contracts

- `src/lines/` and `src/pycompat/` are copies of Freefall's Rust. Keep them close to
  their source (the local `rustfmt.toml` keeps its line length) so a later fix can be
  compared and carried over.
- A line that does not parse is refused. Never guess or fill in a missing argument.
- `src/pycompat/pyclass.rs` is generated. Do not edit it by hand.
- Keep the MIT notice in `LICENSE` and `NOTICE`.
- Standalone and outside `default-members` until something in Ocean uses it.

## Verification

- `cargo test --locked -p ocean-hands` (31 tests; two files replay the answers
  recorded in `tests/fixtures/lines_cases.json`)
- `cargo clippy --locked -p ocean-hands --all-targets -- -D warnings`
