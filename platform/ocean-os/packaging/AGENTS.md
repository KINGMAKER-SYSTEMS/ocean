# Packaging — Team Distribution

## Purpose

Distribution artifacts for shipping prebuilt Ocean binaries to teammates.

## Ownership

- `npm/` — the `@kingmaker-systems/ocean` npm wrapper package: prebuilt
  `ocean` (TUI) + `ocean-daemon` binaries for macOS arm64, published to
  GitHub Packages by the active monorepo workflow at
  `../../.github/workflows/release.yml` on stable-tag push or dispatch.
- `about.toml`, `about.hbs`, and `generate-license-inventory.sh` — pinned,
  fail-closed generation of the full-text dependency-license inventory shipped
  in both release formats.
- `build-web-bundle.sh` — the web app that goes inside `ocean-daemon`, for the
  release and for both source installers.

## Local Contracts

- `npm/bin/` is git-ignored; binaries are staged only in CI and shipped
  only in the published tarball. Never commit binaries.
- The package version comes from a stable `vMAJOR.MINOR.PATCH` release tag
  (`v0.2.0` → `0.2.0`); the committed `package.json` version stays a
  `0.0.0-dev` placeholder. Release tags must already be contained in
  `origin/main`; prerelease and branch-only tags fail closed.
- Package scope must remain `@kingmaker-systems` (GitHub Packages requires
  the scope to match the repository owner).
- The `bin` map must keep `ocean` and `ocean-daemon` in the same install
  directory: on machines without launchd supervision, the TUI discovers the
  daemon as a sibling of its own binary
  (`crates/ocean-tui/src/shell/daemon_boot.rs`).
- `npm/ocean-daemon-update-common.sh` owns idle observation and named service
  restart helpers for launchd and named Linux user units (stop proven before
  selection changes). Source-only recovery requires fully unreachable health
  and activity endpoints; package updates still require idle. The source installers deploy it beside the updater and
  restore both on rollback. The npm release ships it beside `ocean-update.sh`.
- The npm updater compares the staged `oceanRevision` with full daemon
  health provenance. It verifies the idle sibling listener or promotes the
  named service under the shared installer lock, restoring the exact previous
  selection on failed health verification. After a new version starts, and only
  then, both updaters call `wait_guard`: `delete_guard.state` in `/health` must
  leave `starting`, `broken` is a failed update, and a missing field passes.
  Keep it out of the "already current" check, where a broken guard would cause
  repeated restarts. For the same reason scheduled package updates skip a
  revision for a day after `wait_guard` rejected it, recorded in
  `update-guard-rejected` beside the update lock. The schedule's `PATH` leaves
  out a delete guard's folder, which an Ocean shell puts first. Release staging
  changes are handed off in `patches/1010-release-stage-helper.patch`.
- `npm/ocean-daemon-update-common.sh` also has `build_daemon`, which only the source
  installers use. It builds the web app with `build-web-bundle.sh` and then the
  daemon with the app inside. Whatever is wrong with the app, the daemon is built
  without it; only the release fails then.
- `build-web-bundle.sh` writes to an empty folder outside the checkout, removes the
  folders of the computer from the app, and exits 3 when a tool is missing. Its Trunk
  version is the one in `ci.yml` and `release.yml`; its test compares them.
- The release workflow must consume the exact `rust-toolchain.toml` pin, build
  with the lockfile, and fail closed unless both the runner and built binaries
  are macOS arm64.
- The npm package declares `MIT OR Apache-2.0`. Both the 13-file npm payload and
  nine-file GitHub binary archive carry byte-identical root `LICENSE`,
  `LICENSE-APACHE`, `LICENSE-MIT`, `NOTICE.md`, `CREDITS.md`, and
  `TRADEMARKS.md`, plus generated `THIRD-PARTY-LICENSES.txt` containing full
  license texts and applicable upstream NOTICE files; do not restore the
  pre-license five-file/binary-only payloads.
- The dependency inventory is generated separately for the `ocean-tui` and
  `ocean-daemon` normal/build/transitive graphs, excluding dev-only dependencies,
  and for `ocean-surface-ui` on `wasm32-unknown-unknown`, the web app inside the
  daemon, with the notices of its fonts and images.
  For both text and JSON renders, a temporary copy of the shared license policy
  selects `OCEAN_LICENSE_TARGET` (default `aarch64-apple-darwin`, Linux leg
  `x86_64-unknown-linux-gnu`); the same target labels the inventory. Cargo-about
  lists third-party graph packages; the workspace
  roots are `publish=false` and intentionally absent because the six project
  legal files ship separately beside the generated inventory. The validation job first runs `cargo fetch --locked` so a clean
  runner hydrates every locked source Cargo metadata may require; inventory
  generation itself remains frozen and offline. Generation uses cargo-about
  0.9.1 from the official arm64 asset pinned to SHA-256
  `6a38fe166d17a674269d4373256c0b6bd93acc2553e12de0517cb9ecc73c9c02`,
  runs `--frozen --fail`, reproduces the graph's Moka and LiveKit protocol
  NOTICE files, and must produce byte-identical consecutive outputs.
- Every external GitHub Action in the release lane is pinned to a reviewed full
  commit SHA. Validation runs read-only with checkout credentials removed;
  release/package write permissions exist only in the no-checkout publish job.
  That job downloads the artifact ZIP by immutable id and compares it to the
  upload SHA-256 before extraction. Publication also requires the active,
  no-bypass `Ocean immutable release tags` repository ruleset (repository
  variable `OCEAN_RELEASE_TAG_RULESET_ID`) for `refs/tags/v*` with update,
  deletion, and non-fast-forward protection; the workflow verifies the policy
  and re-peels the live tag to the event commit before both GitHub Release and
  npm mutations.
- Publication is retry-safe: an existing npm version is accepted only when its
  integrity equals the validated artifact. Every completing publish converges
  npm `latest` to the greatest stable registry version with two observations;
  GitHub Releases stay tag-addressed and must not mutate the repository-wide
  Latest Release pointer based on completion order.
  The GitHub Release remains a draft until npm integrity and latest-tag
  reconciliation have succeeded.
- `ocean-update` maintains one per-user launchd or systemd schedule. Automatic
  runs leave schedule management to explicit invocations and defer daemon
  ownership to the source updater when its LaunchAgent is installed or loaded
  or its Linux source timer is installed or active.
- Teammate setup and update flow is documented in `npm/README.md`; keep it
  accurate when the workflow or package layout changes, including package
  access settings and daemon restart behavior.

## Work Guidance

- Keep the wrapper dependency-free: no install scripts, no runtime JS.
- Cut releases by tagging `main`: `git tag vX.Y.Z && git push origin vX.Y.Z`.

## Verification

- `node -e "JSON.parse(require('fs').readFileSync('packaging/npm/package.json','utf8'))"`
- `bash -n packaging/generate-license-inventory.sh packaging/npm/test-package.sh`
- `bash -n packaging/npm/ocean-update.sh` and `bash -n packaging/npm/ocean-daemon-update-common.sh`
- `python3 -B ops/test_ocean_update.py` and `python3 -B ops/test_update_ocean_daemon.py`
- `python3 -B packaging/test_build_web_bundle.py` runs the script with a stand-in
  for Trunk.
- `python3 -B packaging/test_license_inventory.py` checks all six cargo-about
  invocations for default and Linux targets with an executable fixture (Python
  3.11+), including
  the unchanged license policy and fail-closed behavior. Real release artifact
  verification remains separate.
- With the checksum-verified cargo-about 0.9.1 binary, generate twice and
  `cmp` the results:
  `packaging/generate-license-inventory.sh /path/to/cargo-about /tmp/licenses.txt`.
- With executable binaries plus the six project legal files and generated
  inventory assembled as the workflow's 13-file staging package:
  `RUN_BUN_SMOKE=1 EXPECTED_VERSION=0.0.0-dev EXPECTED_REVISION=<full-build-revision> packaging/npm/test-package.sh /path/to/staged/npm`.
- After a tag push: confirm the Release workflow is green, verify the release
  tarball checksum, and confirm
  `bun add -g @kingmaker-systems/ocean@latest` resolves the new version.

## Child devlog Index
