# ocean-hands — Computer-Control Parts

## Purpose

Own the parts Ocean needs to act on a native app: today, the grammar of the
command lines a model writes, the safety rules for them, short
commands that need no model, hiding keys in text, running checked lines on a
fake screen or (feature `linux`) a real X11 one, and the four agent tools for that. Web pages stay with `ocean-browser`.

## Ownership

- **Scope:** `crates/ocean-hands/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Does not own:** a real macOS, Windows or Wayland screen, the window that asks a
  person, or model calls. None of those exist here yet, and nothing registers
  `src/tools.rs::HandsProvider` or calls `src/backend/linux/mod.rs::open`;
  `src/core/backend.rs` and the callbacks in `src/core/run.rs` are where they join.

## Local Contracts

- `src/gate/`, `src/lines/` and `src/pycompat/` are copies of Freefall's Rust. Keep them close to
  their source (the local `rustfmt.toml` keeps its line length) so a later fix can be
  compared and carried over.
- A line that does not parse is refused. Never guess or fill in a missing argument.
- `src/gate/` may only get stricter. A text it cannot finish checking is denied.
- `src/core/run.rs` is the only way to a backend. The order there is fixed: the user's
  own input, the parser, the mode, the safety rules, a person's yes, then the backend.
  With no one to ask, the answer is no. The first line that does not run ends the batch.
- No frame is captured before the user accepted who receives it, and a session bound to
  one app never falls back to the whole screen.
- `src/backend/` is off unless its feature is on. On Linux, one app's frame holds only
  pixels that app drew: the X server fills a new or resized window from the screen, so it
  is blacked out first and counts only once the app has drawn again. Real input goes out only while the bound app's own window would
  get it. A mode that acts does not start without a way for the user to stop it.
- `src/tools.rs` implements the `ocean-runtime` capability seam; the runtime never
  depends back. A tool cannot change the mode, the app, the consent or who is asked:
  the code that builds `Hands` sets those. Looking and acting need permission,
  stopping never does. A dropped call interrupts the batch, a call ends with nothing
  held, and a batch with a line that did not run is returned as an error.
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
- `scripts/linux-e2e.sh`, on Linux, after any change in `src/backend/linux/`: a virtual
  screen with two GTK windows, real clicks, typing and frames. CI does not run it. Add
  `--features linux` to the test and clippy lines above too.
- `cargo bench --locked -p ocean-hands --bench steps` times each part of a step on a
  pretend app; add `-- --model URL=NAME` to time a model. Measured tables are in
  `benches/results/`.
