# Ocean builds

## Purpose

Root GitHub Actions builds for the public Ocean monorepo.

## Ownership

- `workflows/ci.yml` owns root PR, main-push and manual builds.
- `workflows/release.yml` owns manually dispatched release-candidate validation
  and stable-tag validation/publishing. Routine pull requests use the two build
  checks of `ci.yml`; manual validation never publishes. Package paths remain rooted under
  `platform/ocean-os/`, and release secrets stay confined to the tag-publish job.
  Registry authentication, publication and latest-tag reconciliation target
  `@kingmaker-systems/ocean`, linked to this canonical repository.
  Manual `windows_probe` builds daemon/TUI/MCP executables and runs Observatory
  credential, operator-key, guarded skill/package-file, TUI discovery,
  provider profile-default, auth-file/OAuth-store publication and MCP bridge/stdio tests.
  Disposable-daemon fixtures verify startup identity and Room package preview,
  digest changes, missing packages, link refusal and file limits without
  provider requests or real credentials. The probe
  has read-only permissions and never publishes. This probe is separate from routine CI and Mac package validation.
  Both packaging jobs first build the web app and put it inside the daemon.
  `test-release-workflow.py` fails for a release without it.
  The publish job has no source checkout: its first shell starts at the existing
  workspace root, verifies the artifact digest, then creates the component
  staging directory used by subsequent steps.
  Registry convergence reads the complete version list through the verified
  version, so a package without a `latest` tag can finish its first publication.
- Manual `windows_surface_probe` runs the full Surface proxy suite with
  synthetic local credentials/upstreams and builds its release executable.
  It has read-only permissions and does not start Mac packaging or publish.
- The release workflow's manual `windows_native_probe` is a read-only Windows
  Tauri candidate check. It builds the real web bundle, runs native shell/Room-consent tests and
  builds the executable and verifies its Windows GUI subsystem. It does not
  package, publish or install the app.
- Manual `desktop_candidate` builds unsigned installer artifacts on native
  Apple Silicon, Intel Mac and Windows x64 runners. Surface packaging owns
  the matching daemon, legal inventories and artifact-content checks. The job
  has read-only permissions and uploads checked candidates without signing or
  publishing. Windows additionally exercises the actual NSIS installer on its
  disposable hosted account before artifact upload.
- `validate-linux` is a read-only release leg that builds the same binaries the
  macOS `validate` leg packages (`ocean-tui` -> `ocean`, and `ocean-daemon`) on
  `ubuntu-22.04` so the output runs on glibc 2.35 (Ubuntu 22.04+). It assembles
  `ocean-linux-x86_64.tar.gz` plus its `.sha256` under the same nine-file
  contract and uploads a digest-verified artifact. `publish` `needs` both legs,
  downloads and verifies both artifacts, and attaches the macOS and linux
  tarballs to the GitHub Release. A plain `workflow_dispatch` (all probe flags
  off) runs both validate legs and uploads their artifacts without ever
  reaching `publish`; a real release publishes only on a stable
  `vMAJOR.MINOR.PATCH` tag contained in `main`.
- `test-windows-installer.py` refuses non-hosted/non-Windows execution and any
  existing Ocean install, process or profile. It checks silent install, refusal
  for a running app and locked sidecars without killing processes or changing
  installed files, idle reinstall/uninstall, and retained fixture profile markers.
  All processes and profile markers are fixture-owned. This is installer-process
  evidence, not provider inference, interactive GUI or coworker acceptance.
- `build-scope.py` decides which jobs a change can affect: `ocean`, `surface` and
  `installers`. What one component compiles or its tests read from the other's
  folder counts for both: a quoted `../` path, from the file's folder or from
  its package's, and the workspace manifest behind `workspace = true`.
  `test-build-scope.py` checks it, and runs the real step of `ci.yml` on a small
  repository.
- `run-script-tests.py` lists every script test with its folder and command, by
  the job that runs it, and fails when Git holds one that is not listed. Add a
  new `test_*.py`, `test-*.sh` or `*.test.mjs` there.
- `test-ci-contract.py` checks the automatic CI contract: the trigger allowlist
  across `workflows/*.yml` (its `AUTOMATIC_TRIGGERS` table is the single
  authorization source), that the tested packages are the workspace's `members`,
  that a required check needs every job, and what ends green. The job `rules`
  runs it with the other script tests.
- `test-daemon-startup.py` checks actual candidate startup, revision, isolated
  member identity and state-file creation; Unix also checks private file modes.
  Its optional `--mcp` checks the bundled bridge over real stdio against that
  same disposable daemon. All provider credential discovery stays isolated.
  It also saves an initial fixture team origin, restarts only its own child,
  and checks activation, operator gating and replacement refusal. No real
  service is contacted or joined. It does not establish Windows ACLs, provider
  inference, shared membership or installation.
- `test-room-package.py` owns the check that a daemon brings Ocean's own agents
  and the disposable actual-daemon package-preview
  fixture. It verifies child identity before creating fixture Rooms, uses only
  fixture state/auth paths, and stops only its own process. It performs no
  provider inference or live daemon mutation.
- Root CI builds Ocean OS and the active Surface deliverables. Publishing and
  deployment remain owned by their component workflows and installers.

## Local Contracts

- Every pull request is tested, linted and checked against the repository's
  rules, for every package it can affect. The owner's plan of 2026-12-22 asks for
  this; it replaces the rule of two build jobs without separate test, lint or
  audit jobs. The trigger allowlist of issue #712 still applies.
- The jobs of `ci.yml` run side by side:

  | Job | Runs on | Runs when | Does |
  | --- | --- | --- | --- |
  | `scope` | Linux | always | selects the jobs below |
  | `rules` | Linux | always | rustfmt, `cargo xtask docs-check`, the script tests |
  | `daemon` | Linux | Ocean | builds the five programs by name, reports a score, tests ocean-daemon |
  | `packages` | Linux | Ocean | tests every other package of the workspace |
  | `mac-daemon` | macOS | Ocean, where a Mac may differ | tests ocean-daemon, ocean-runtime, ocean-hands, ocean-spawn, ocean-walker and both Swift integrations, compiles ocean-tui |
  | `lint` | Linux | Ocean | Clippy with denied warnings, `cargo deny`, the feature `legacy-chromium` |
  | `surface-linux` | Linux | either | tests the web client and the proxy, builds the Chrome and VSCode extensions |
  | `surface` | macOS | Surface | web bundle, proxy and desktop app |
  | `build-ocean`, `build-surface` | Linux | always | the required checks `Build Ocean` and `Build Surface` |

- `daemon` and `packages` install `bubblewrap`: the tests of ocean-spawn's walls build
  real sandboxes. Their attacks run only where `GITHUB_ACTIONS` is set. `bindfs` is for
  `dead_disk.rs` of ocean-daemon, which fails there without it.
- GitHub runs five Mac jobs at a time for the whole organization, and this one
  takes about 17 minutes. So `scope` asks for it only when a change touches the
  Swift integrations, ocean-hands, ocean-spawn, ocean-walker or the workspace's
  dependencies, or is within 30 lines of Rust code for one system (`target_os`).
  That was one in five of the last 138 merges into Ocean. A pull request with another reason to
  need a Mac can be run by hand with `gh workflow run ci.yml --ref <branch>`, which
  leaves nothing out.
- `rules` checks out two commits, so that docs-check can compare the limits of file
  sizes with main (`--main HEAD^1`): the first parent of a pull request's merge is main.
- The two required checks do nothing but judge the other jobs. They are green
  only when `rules` and every job they need succeeded; a job may be left out only
  when `scope` succeeded and said the change cannot affect it. They always run,
  because GitHub takes a skipped required check for a passed one.
- `scope` runs the base commit's copy of `build-scope.py`, so a pull request
  cannot excuse itself. On main the base is the last commit with a green run, so
  what a red run left unproven is built again. Any error builds everything.
- Each commit on main keeps its own run. Elsewhere a newer push cancels the run
  before it.
- Only main saves build caches. A pull request restores them.
- `lint` fails on every Clippy warning. Repair the finding, or put a narrow
  `#[allow]` with its reason on the item. `cargo deny` checks licenses, bans and
  sources everywhere, and advisories on main and in manual runs: a new advisory
  appears without any commit. A red main then says what to update;
  `platform/ocean-os/deny.toml` holds the exceptions and why. Do it at once:
  until main is green again there is no automatic release, no daemon updates
  itself, and each push to main builds everything since the last green commit.
- Surface's native tests read the daemon's source (event names, browser keys,
  room fixtures), so `surface-linux` runs for a change on either side.
- `daemon` takes the score of its build on the old faults
  (`platform/ocean-os/ops/README.md`) before the tests, which play the same cases, so that a
  build that loses one has a score too. Its two steps are the only ones that may fail without
  failing their job, and they take three minutes at most. What must hold is in the tests.
- No suite filters or skips a test, and a failure does not hide the next one
  (`--no-fail-fast`). Fix a failing test; never skip it to make a
  pull request pass. `platform/ocean-os/docs/ignored-tests.txt` names each
  ignored one.
- Build with the repository's Rust pin and locked dependencies from explicit
  component working directories; genuine compilation failures must remain visible.
- Routine CI uses development profiles and builds Ocean daemon, TUI, CLI, ACP and MCP with their transitive dependencies; release packaging retains its own release profiles.
- Documentation-only changes run only `rules`, except a document that Rust code names (`docs/<name>.md"`, or a folder below `docs`): a test compares it with the code, so it counts as code. Changes to `.github/` or shared root build inputs run everything; embedded source Markdown counts as code.
- The installer and updater tests take minutes, so they run on main and for changes under `platform/ocean-os/` in `ops/`, `deploy/` or `packaging/`.
- Surface builds the real Trunk web bundle, proxy, Tauri executable and VSCode
  extension. The native shell consumes that generated bundle.
- Use read-only workflow permissions and bounded jobs.

## Work Guidance

- Native status checks are `Build Ocean` and `Build Surface`.
- Record history in a new canonical repository-root `events/YYYY-MM-DD-HHMM-<branch-slug>.md` entry before final head review and checks; existing entries and legacy `events.md` remain frozen.

## Verification

- `actionlint .github/workflows/ci.yml`
- `actionlint .github/workflows/release.yml`
- `python3 .github/run-script-tests.py rules`, or one of its commands alone
- The release contract fixtures use local Node/npm and a loopback-only npm
  registry to exercise first publication without credentials or an existing tag.
- Actual hosted builds establish build success. Syntax checking alone does not.

## Child devlog Index

- No child devlogs; root workflow configuration is owned here.
