# ocean-hands — Computer-Control Parts

## Purpose

Own the parts Ocean needs to act on a native app: today, the grammar of the
command lines a model writes, the safety rules for them, short
commands that need no model, saved tasks, hiding keys in text, running checked lines on a
fake screen, a real X11 one (feature `linux`) or a real macOS one (feature `macos`), and the four agent tools for that. Web pages stay with `ocean-browser`.

## Ownership

- **Scope:** `crates/ocean-hands/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Does not own:** a Windows or Wayland screen, signing or the macOS permission prompts, the window that asks a
  person, or model calls. None of those exist here yet, and nothing registers
  `src/tools.rs::HandsProvider` or calls `open` in `src/backend/linux/mod.rs` or `src/backend/macos/mod.rs`;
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
- On macOS `open` refuses when the program lacks Screen Recording or Accessibility, and
  never prompts for them. Background mode acts through controls only.
- `src/backend/macos/layout.rs` finds the key for a letter from the user's saved keyboard
  setting. Do not use the system's "current layout" or a key event's text: both stay at
  an old layout in a program without an event loop, and cmd+a becomes cmd+q.
- `src/tools.rs` implements the `ocean-runtime` capability seam; the runtime never
  depends back. A tool cannot change the mode, the app, the consent or who is asked:
  the code that builds `Hands` sets those. Looking and acting need permission,
  stopping never does. A dropped call interrupts the batch, a call ends with nothing
  held, and a batch with a line that did not run is returned as an error.
- A look sends the list of controls; a picture goes only to a model that asked for one, or
  when there is no list. On macOS it is not even taken otherwise (`Hands::glance`): it is
  nine tenths of the time a look needs. A batch that ran in full ends with a new look. That look must never undo
  a stop, and when it fails the answer still says the lines ran, or an agent does them twice.
- `src/instant.rs` only writes a command line. The caller must send it through the
  safety rules like any other line.
- `src/routines.rs` keeps names and word numbers, never a point, a key press or text a
  model wrote. One thing that may not be kept means the whole task is not saved. A replay
  goes through `Hands::act` like any line, never repeats a step that may have been sent,
  and hands over to a model only when nothing was sent for that step.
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
- `scripts/macos-e2e.sh`, on macOS, after any change in `src/backend/macos/`: the same
  with two AppKit windows. It takes over the mouse and keyboard, so it refuses to run
  outside CI unless `OCEAN_HANDS_E2E_THIS_MAC=1` is set on a Mac nobody is using. CI does
  not run it. Add `--features macos` to the test and clippy lines above too.
  `scripts/macos-e2e.sh --ignored` prints how long each part of a step takes there.
- `cargo bench --locked -p ocean-hands --bench steps` times each part of a step on a
  pretend app; add `-- --model URL=NAME` to time a model. Measured tables are in
  `benches/results/`. `--no-instant` sends plain commands to the model
  too. It fails when a line in its safety list is judged differently: keep it
  failing then, a faster step that skips a question is not faster.
  `cargo test` runs it too and fails above `LIMIT_MS`: look for a new wait, a call out of
  the process or work done again every time before raising the limit.
