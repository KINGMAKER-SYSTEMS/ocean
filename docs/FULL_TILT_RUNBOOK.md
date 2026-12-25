# Full-tilt dev runbook

How the smaths floor (the AgentsWorld agent fleet) drives Ocean at high
parallelism, and how a new operator runs it. Everything below is checked
against files in this repository; the pointers name the owner of each rule.
Fleet-side scheduling (foreman, seat allocation, attempt budgets) lives outside
this repository and is not described here.

## Operating model

- One issue is one small pull request, built by one agent in its own git
  worktree on its own branch (`factory/<issue>-<slug>-<id>`).
- Agents never push, merge or edit workflows. The floor commits the work,
  pushes the branch, opens the pull request, waits for CI and merges.
- A pull request over 600 lines outside tests (additions plus deletions; test
  files and the `events/` entry do not count, lockfiles do) or over 1200 lines
  in all is sent back to be split. Measure before finishing:
  `git diff --numstat $(git merge-base HEAD origin/main)` plus
  `git ls-files -o --exclude-standard -z | xargs -0 wc -l`.
- Work that is really several tasks is split into issues rather than built as
  one pull request.

## Which crates

Ocean OS is the Cargo workspace at `platform/ocean-os/` (Rust pin `1.97.0` in
`rust-toolchain.toml`; MSRV `1.88`). Run every Ocean OS command from there.

| Group | Crates | Notes |
| --- | --- | --- |
| Programs CI also builds by name | `ocean-daemon`, `ocean-tui`, `ocean-cli`, `ocean-acp`, `ocean-mcp` | `--workspace` joins features and can hide a program that does not build alone. |
| Other default members | `ocean-core`, `ocean-protocol`, `ocean-providers`, `ocean-runtime`, `ocean-spawn`, `ocean-store`, `ocean-longhouse`, `ocean-skills`, `ocean-call`, `ocean-lsp`, `ocean-agent`, `ocean-agent-sdk`, `ocean-heartbeat`, `ocean-dap`, `ocean-browser`, `ocean-extension`, `ocean-plugin`, `ocean-hooks`, `ocean-context`, `ocean-memory`, `ocean-hashline`, `ocean-oauth`, `ocean-observatory` | Test one with `-p`; bare `cargo test` covers all default members. |
| Not default | `ocean-ast`, `ocean-minimizer`, `ocean-walker`, `ocean-search`, `ocean-code`, `ocean-hands`, `xtask` | The first four are built through `ocean-runtime`, `ocean-code` through `ocean-agent`. Name them with `-p` to run their own tests. |

Surface is the workspace at `apps/ocean-surface/`:

| Crate | Build and test |
| --- | --- |
| `ocean-surface-proxy` | Native; the default member. `cargo test --locked -p ocean-surface-proxy <filter>`. |
| `ocean-surface-ui` | Browser (wasm) crate built through Trunk; unit tests run with `cargo test -p ocean-surface-ui <filter>`. |
| `crates/ocean-tauri` | Its own workspace; run from that directory. Needs the generated web bundle (`dist/index.html`). |

## The unit-test program

The floor's steady-state backlog is small, single-function test issues, titled
`<crate> <file>: unit-test <function> (#<issue>)`.

1. Add tests to the existing `#[cfg(test)]` module of the named file, calling
   the function directly. Do not change production code unless the issue says so.
2. Run only the narrowest target, from the owning workspace:
   `cargo test --locked -p <crate> <test-name-filter>`.
3. Run the formatter on the changed file (`rustfmt --check <file>`) and, for a
   new test module, `cargo clippy --locked -p <crate> --tests`.
4. Never run workspace-wide or whole-suite commands (`cargo test --workspace`,
   `--all-targets`, repository-wide `npm test`). The machine is shared by many
   agents; CI runs the full suites.

## Running many agents on one machine

- Give each attempt its own scratch tree and point the tools at it, so
  parallel builds never share a lock or a cache:
  `TMPDIR`, `CARGO_HOME`, `CARGO_TARGET_DIR` and `npm_config_cache` under
  `<worktree>/.factory-scratch/`. The directory is untracked; do not commit it.
- Stop only processes the attempt started, by PID. Never `pkill`, `killall` or
  kill by name; other agents and CI runners run as the same user.
- Label every Docker container an attempt starts with
  `--label agentsworld.job=<run id>` (or the Compose label of the same name),
  in local flags or an uncommitted override, never in CI.
- Do not read the root `events.md` or the `events/` history beyond one entry
  for its form.

## CI seats and the CI contract

Routine CI is `.github/workflows/ci.yml`; `.github/AGENTS.md` owns it and lists
its jobs. A pull request that can affect both components occupies up to seven
runners side by side. GitHub runs five Mac jobs at a time for the whole
organization, so the daemon's Mac job runs only for about every fifth change to
Ocean: near code for one system, and for dependencies. The desktop app's runs for
each change to Surface.

Contract:

- Every package of the Ocean workspace is tested on Linux. `ocean-daemon`,
  `ocean-runtime`, `ocean-hands`, `ocean-spawn` and `ocean-walker` are tested on a
  Mac too when a change may differ there, and `ocean-tui` is compiled there. Development profiles, locked dependencies, read-only
  permissions and bounded jobs.
- Scope selection: changes under `platform/ocean-os/` run the Ocean jobs; under
  `apps/ocean-surface/` the Surface jobs; what one compiles from the other, both.
  `.github/`, `.cargo/` and non-Markdown root files run everything.
  Documentation-only changes (repository docs, `AGENTS.md`, `events.md`) run only
  the rules. Markdown that a test reads, or that lies in a source directory,
  counts as code.
- The required checks `Build Ocean` and `Build Surface` judge the other jobs and
  are never skipped.
- No test is skipped to make a pull request pass.
- Release packaging, signing and publishing are separate manual workflows
  (`release.yml`), outside this runbook.

## Operator checklist

1. Pick an issue; confirm the file and function it names still exist on
   `main`. If the work already landed, is blocked by another issue, or needs a
   decision or access you do not have, decline with the matching kind.
2. Read the root `AGENTS.md` and the `AGENTS.md` of each directory you will edit.
3. Make the smallest complete change; add or update tests for new behavior.
4. Run the narrow test, formatter and lint for the changed files only.
5. Add one new `events/YYYY-MM-DD-HHMM-<branch-slug>.md` entry with
   `worktree:`, date, time, agent, type, area and validation. Never edit an
   existing entry or `events.md`.
6. Update the nearest owning `AGENTS.md` and child indexes if a contract changed.
7. Measure the diff against the size limit, then hand the working copy to the
   floor. Do not push or open the pull request yourself.
