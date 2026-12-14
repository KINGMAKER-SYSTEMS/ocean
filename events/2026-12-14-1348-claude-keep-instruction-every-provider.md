# A tight window keeps the turn's instruction on every provider

- worktree: `claude/keep-instruction-every-provider`
- date: 2026-12-14
- time: 13:48 UTC
- agent: claude
- type: fix
- area: platform/ocean-os/crates/ocean-runtime (request trim)

## What and why

Before each provider round, the agent loop trims the history to the
model's window by keeping the newest messages that fit. In a long tool loop
the oldest message is the turn's own prompt, so it is the first thing
dropped. The model then reads tool output with no task. Since #219 the loop
has put the latest user instruction back in front of the kept messages, but
only when the provider is `glm`.

Local models on the Studio mesh now get their real windows, and the GGUF
ones serve 32,768 tokens. A mesh session on such a model has the same
problem. Measured on this daemon with
`mesh/glm-4.7-flash-heretic:q4-k-m@studio` (provider `mesh`, window 32,768),
one turn that reads files of about 36 KB each and then answers from the
first:

- four files: the turn completed with the right codeword;
- eight files: the turn completed, but the answer had lost the task. It
  spoke of "three parts", "NATO code phrases" and "a web decoder" instead of
  giving the codeword from part 8. The final round used 32,768 of 32,768
  tokens.

The restore now runs for every provider. The bound is unchanged: the
instruction comes back only when its estimate fits the trimming margin
(window / 20). A larger one is left out, as before; GLM's wire still adds its
continuation then.

The restore changes nothing when the trim keeps the instruction, so a
provider whose window holds the whole loop sends exactly what it sent before.

## Validation

Run on this box with one crate built (`ocean-runtime`):

- New end-to-end tests in `crates/ocean-runtime/tests/agent_loop_e2e.rs`
  drive the real loop with a scripted provider (`mesh`, window 8,000, three
  tool rounds of about 3,000 estimated tokens each):
  - `a_tight_window_keeps_the_turns_instruction_on_every_provider`: the last
    request has trimmed the oldest tool round and still starts with the
    turn's prompt. Every request carries that prompt exactly once.
  - `an_instruction_past_the_trimming_margin_is_not_brought_back`: a prompt
    over window / 20 is not restored.
- Mutation: putting back `provider == "glm"` fails the first test; the
  second still passes, as it should.
- `cargo test -p ocean-runtime --no-fail-fast`: everything passes except five
  tests this change does not touch. Three fail the same way on unchanged main
  (07f4df8f) on this box: `abrupt_eof_without_terminal_event_is_an_error` and
  the two `m2a_characterization` bash envelope tests. The two `capability`
  default-tool tests list an extra `ast_grep` tool because this box has the
  `sg` binary installed.
- `cargo fmt --all -- --check`: clean. `cargo clippy -p ocean-runtime
  --all-targets`: no findings in the changed files.
