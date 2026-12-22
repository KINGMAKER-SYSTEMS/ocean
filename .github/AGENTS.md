# Ocean builds

## Purpose

Root GitHub Actions builds for the public Ocean monorepo.

## Ownership

- `workflows/ci.yml` owns root PR, main-push and manual builds.
- `workflows/release.yml` owns manually dispatched release-candidate validation
  and stable-tag validation/publishing. Routine pull requests use the two build
  checks; manual validation never publishes. Package paths remain rooted under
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
- `build-scope.py` selects changed components; `test-build-scope.py` checks scope decisions, including NUL-terminated Git output. Unknown or unavailable diffs build both.
- `test-ci-contract.py` checks the automatic CI contract: the automatic
  trigger allowlist across `workflows/*.yml`, the scope job plus the two named
  build jobs, locked builds, the exact test suites each job runs, the recorded
  daemon skip list, the 5/60/60-minute timeouts, read-only permissions and
  same-ref cancellation. Its `AUTOMATIC_TRIGGERS` table is the single
  authorization source for automatic triggers. No workflow runs this check;
  run it when changing a workflow or this contract.
- `test-daemon-startup.py` checks actual candidate startup, revision, isolated
  member identity and state-file creation; Unix also checks private file modes.
  Its optional `--mcp` checks the bundled bridge over real stdio against that
  same disposable daemon. All provider credential discovery stays isolated.
  It also saves an initial fixture team origin, restarts only its own child,
  and checks activation, operator gating and replacement refusal. No real
  service is contacted or joined. It does not establish Windows ACLs, provider
  inference, shared membership or installation.
- `test-room-package.py` owns the disposable actual-daemon package-preview
  fixture. It verifies child identity before creating fixture Rooms, uses only
  fixture state/auth paths, and stops only its own process. It performs no
  provider inference or live daemon mutation.
- Root CI builds Ocean OS and the active Surface deliverables. Publishing and
  deployment remain owned by their component workflows and installers.

## Local Contracts

- Keep root CI simple: one inexpensive scope job plus the two
  conditional build jobs `Build Ocean` and `Build Surface`, without separate
  test, lint, dependency audit, MSRV, feature matrix or aggregate jobs. Each
  build job runs its component's test suites after its build, reusing that
  job's compiled dependencies. This replaces the build-only rule recorded on
  issue #712; that issue's trigger allowlist still applies.
- Build Ocean (Linux) runs `cargo test --locked -p ocean-tui`,
  `cargo test --locked -p ocean-daemon` with its recorded skip list,
  `cargo test --locked -p ocean-agent -p ocean-runtime -p ocean-protocol -p ocean-providers`
  and, from `apps/ocean-surface`, `cargo test --locked -p ocean-surface-ui`.
  Build Surface (macOS) runs
  `cargo test --locked -p ocean-surface-ui -p ocean-surface-proxy`.
- Surface's native tests read the daemon's source (event names, browser keys,
  room fixtures), so both jobs run them: a daemon change checks them on Linux
  without the macOS build, and a Surface change checks them in Build Surface.
- A skipped test is named exactly and has a recorded issue. Remove its name
  once it passes on Linux; never add one to make a pull request pass.
- Build with the repository's Rust pin and locked dependencies from explicit
  component working directories; genuine compilation failures must remain visible.
- Routine CI uses development profiles and builds Ocean daemon, TUI, CLI, ACP and MCP with their transitive dependencies; release packaging retains its own release profiles.
- Documentation-only changes skip both build jobs while preserving their required status names. Scope script/workflow or shared root build-input changes build both; embedded source Markdown counts as code.
- Surface builds the real Trunk web bundle, proxy, Tauri executable and VSCode
  extension. The native shell consumes that generated bundle.
- Use read-only workflow permissions, bounded jobs and same-ref cancellation.

## Work Guidance

- Native status checks are `Build Ocean` and `Build Surface`.
- Record history in a new canonical repository-root `events/YYYY-MM-DD-HHMM-<branch-slug>.md` entry before final head review and checks; existing entries and legacy `events.md` remain frozen.

## Verification

- `actionlint .github/workflows/ci.yml`
- `actionlint .github/workflows/release.yml`
- `PYTHONDONTWRITEBYTECODE=1 python3 .github/test-build-scope.py`
- `PYTHONDONTWRITEBYTECODE=1 python3 .github/test-release-workflow.py`
- `PYTHONDONTWRITEBYTECODE=1 python3 .github/test-ci-contract.py`
- The release contract fixtures use local Node/npm and a loopback-only npm
  registry to exercise first publication without credentials or an existing tag.
- Actual hosted builds establish build success. Syntax checking alone does not.

## Child devlog Index

- No child devlogs; root workflow configuration is owned here.
