# ocean-hands — Computer-Control Parts

## Purpose

Own the parts Ocean needs to act on a native app: today, the grammar of the
command lines a model writes, the safety rules for them, short
commands that need no model, and hiding keys in text. Web pages stay with
`ocean-browser`.

## Ownership

- **Scope:** `crates/ocean-hands/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Does not own:** screen reading, mouse or keyboard input, asking a person,
  model calls or tool wiring. None of those exist here yet.

## Local Contracts

- `src/gate/`, `src/lines/` and `src/pycompat/` are copies of Freefall's Rust. Keep them close to
  their source (the local `rustfmt.toml` keeps its line length) so a later fix can be
  compared and carried over.
- A line that does not parse is refused. Never guess or fill in a missing argument.
- `src/gate/` may only get stricter. A text it cannot finish checking is denied.
- `src/instant.rs` only writes a command line. The caller must send it through the
  safety rules like any other line.
- `src/instant.rs` and `src/redact.rs` are ports of Freefall's Python. In `redact` the caller passes the secrets it
  holds; a pattern that cannot finish hides the rest of the text.
- `src/pycompat/pyclass.rs` and `src/gate/pypatterns.rs` are generated. Do not edit
  them by hand.
- Keep the MIT notice in `LICENSE` and `NOTICE`.
- Standalone and outside `default-members` until something in Ocean uses it.

## Verification

- `cargo test --locked -p ocean-hands` (four test files replay
  answers recorded from Freefall in `tests/fixtures/`)
- `cargo clippy --locked -p ocean-hands --all-targets -- -D warnings`
