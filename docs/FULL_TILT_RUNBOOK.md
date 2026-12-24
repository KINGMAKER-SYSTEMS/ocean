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
| Built and tested by CI | `ocean-daemon`, `ocean-tui` | `cargo build` plus their full test suites in `Build Ocean`. |
| Built by CI | `ocean-cli`, `ocean-acp`, `ocean-mcp`, and their transitive dependencies | Includes `ocean-core`, `ocean-protocol`, `ocean-runtime`, `ocean-providers`, `ocean-store`, `ocean-longhouse`, `ocean-call` and the rest of the default members. |
| Other default members | `ocean-lsp`, `ocean-agent`, `ocean-agent-sdk`, `ocean-heartbeat`, `ocean-dap`, `ocean-browser`, `ocean-extension`, `ocean-plugin`, `ocean-hooks`, `ocean-context`, `ocean-memory`, `ocean-hashline`, `ocean-oauth`, `ocean-observatory` | Test one with `-p`; bare `cargo test` covers all default members. |
| Not default | `ocean-ast`, `ocean-minimizer`, `ocean-walker`, `ocean-search`, `ocean-hands`, `xtask` | The first four are built through `ocean-runtime`. Name them with `-p` to run their own tests. |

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

Routine CI is `.github/workflows/ci.yml`; `.github/AGENTS.md` owns it. A pull
request occupies at most three seats:

| Seat | Check name | Runner | Timeout | Runs |
| --- | --- | --- | --- | --- |
| Scope | `Build scope` | `ubuntu-latest` | 5 min | `build-scope.py` selects changed components. |
| Ocean | `Build Ocean` | `ubuntu-latest` | 60 min | `cargo build --locked -p ocean-daemon -p ocean-tui -p ocean-cli -p ocean-acp -p ocean-mcp`, then the `ocean-tui`, `ocean-daemon`, `ocean-agent`, `ocean-runtime`, `ocean-protocol`, `ocean-providers`, `ocean-hands` and `ocean-surface-ui` test suites. |
| Surface | `Build Surface` | `macos-latest` | 60 min | Trunk web bundle, proxy, Tauri shell and VSCode extension builds, and the `ocean-surface-ui` and `ocean-surface-proxy` test suites. |

Contract:

- Small: development profiles, locked dependencies, read-only
  permissions, bounded jobs, and same-ref cancellation (a newer push cancels
  the older run). No separate test, lint, audit, MSRV or feature-matrix jobs.
  The only tests are the suites listed above, inside the two build jobs.
- Scope selection: changes under `platform/ocean-os/` build Ocean; under
  `apps/ocean-surface/` build Surface; `.github/`, `.cargo/` and non-Markdown
  root files build both. Documentation-only changes (repository docs, `AGENTS.md`,
  `events.md`) skip both build jobs but keep the required status names.
  Markdown embedded under source directories counts as code.
- The daemon step skips by exact name only tests that failed on its Linux
  runner (issue #687). A name leaves the list when its test passes there and is
  never added to make a pull request pass.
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
