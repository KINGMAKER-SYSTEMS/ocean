# @kingmaker-systems/ocean

Prebuilt Ocean binaries (`ocean` TUI + `ocean-daemon`) for macOS arm64,
published to GitHub Packages by the tag-triggered release workflow. The daemon has the
web app for connected devices inside: type `/connect` in `ocean` to use it from a phone
or another laptop
([how](../../docs/OCEAN_RUNTIME_OPERATOR_GUIDE.md#connect-a-phone-or-laptop)).

## One-time setup (each teammate)

1. Install [bun](https://bun.com) and the GitHub CLI, then log in:

   ```sh
   brew install oven-sh/bun/bun gh
   gh auth login
   gh auth refresh -s read:packages
   ```

2. Point the `@kingmaker-systems` scope at GitHub Packages:

   ```sh
   printf '%s\n' \
     "@kingmaker-systems:registry=https://npm.pkg.github.com" \
     "//npm.pkg.github.com/:_authToken=$(gh auth token)" >> ~/.npmrc
   ```

3. Install:

   ```sh
   bun add -g @kingmaker-systems/ocean
   ocean-update
   ```

This puts `ocean`, `ocean-daemon`, and `ocean-update` on PATH. The TUI
discovers `ocean-daemon` as a sibling binary automatically. The updater sets up
the schedule described under [Updating](#updating).

## Moving from the personal package

Configure the `@kingmaker-systems` registry mapping and install the org package
using the commands above. For an existing **npm** install, the two packages
claim the same command names and cannot be installed together. Finish active
turns, then download the org package before removing the old one:

```sh
npm pack @kingmaker-systems/ocean@latest
npm uninstall -g @risingtides-dev/ocean
npm install -g ./kingmaker-systems-ocean-VERSION.tgz
```

Use the actual tarball name printed by `npm pack` in the last command. Stop if
the download fails; leave the personal install intact. The final install uses
the downloaded archive rather than relying on another registry download.
Onboarding refuses this collision before reading credentials or changing
configuration; rerun it after the transition. An older `ocean-update` still targets the personal
package until the org package replaces it. This is a new package namespace;
existing personal releases are not moved or republished. Verify org package
access before removing an existing working installation.

## Updating

```sh
ocean-update
```

Run this once after installing the package to set up automatic updates.
Teammate onboarding runs it for you. The command installs or replaces a single
per-user schedule: the `dev.risingtides.ocean-update` LaunchAgent on macOS
(runs at load and every 30 minutes), or the `ocean-update.timer` systemd user
timer on Linux (runs on the hour and half hour). Linux requires a running
systemd user manager. The schedule uses the PATH from setup to find Bun or npm.

Scheduled runs use `ocean-update --auto` with no prompts. They log to
`~/Library/Logs/ocean-update.log` on macOS or
`~/.local/state/ocean/update.log` on Linux. A current package and daemon
produce no output. Use `ocean-update --unschedule` to remove the schedule or
`ocean-update --no-schedule` for a one-time update without changing it.

When the `dev.risingtides.ocean-daemon-update` macOS LaunchAgent or the Linux
`ocean-daemon-update.timer` source updater is installed (or active/loaded),
package updates are TUI-only. The source updater keeps managing the running
daemon, including when its schedule is installed but currently stopped.
See [source updater setup](../../ops/README.md#the-updater-agent-devrisingtidesocean-daemon-update).

The command updates the package via Bun or npm and compares the
installed build's full revision with the local daemon's `/health` response.
A match prints `already current`. Otherwise it waits up to 15 minutes for
zero executing turns and only terminal requests, then checks again before
restarting. If work is still active, it prints `daemon busy, will retry`.
The next scheduled run retries, or you can run `ocean-update` again.

For an unsupervised daemon, it restarts the verified package sibling
listening on the daemon port. With the `dev.risingtides.ocean-daemon`
LaunchAgent or `ocean-daemon.service` systemd user unit, it promotes the
release under `~/.local/libexec/ocean-daemon` with the installer lock held.
On Linux it first stops the named unit, proves it inactive, and clears only its
failure/start-limit counters; it never enables a disabled daemon service.
If the new revision fails its health check, or its delete guard does not work,
it restores the previous selection. After its delete guard failed, scheduled
runs try a revision again only once a day; `ocean-update` run by hand does so at
once. If the shared helper is unavailable, the package install still finishes
and reports that the daemon could not be restarted.

## Publishing a release (maintainers)

Patch releases run automatically every two hours when main passes CI and has
changes beyond documentation since the latest stable tag. Maintainers can
dispatch `auto-release.yml` on main with `dry_run` to preview the next tag.

Only stable `vMAJOR.MINOR.PATCH` tags are accepted, and the tagged commit must
already be contained in `origin/main`. The active, no-bypass **Ocean immutable
release tags** ruleset (selected by `OCEAN_RELEASE_TAG_RULESET_ID`) allows tag
creation and blocks updates, deletion, and non-fast-forward changes for
`refs/tags/v*`. The Auto release workflow uses the repository's
`GITHUB_TOKEN` with `contents: write` to create the tag and `actions: write`
to dispatch `release.yml` on that tag.

The monorepo-root `.github/workflows/release.yml` validates and publishes on
stable-tag pushes and plain stable-tag dispatches. Branch dispatches validate
release candidates. It reads
the exact Rust version from the component's
`rust-toolchain.toml`, builds `ocean-tui` + `ocean-daemon` with `--locked` on a
verified macOS arm64 runner, stages them into this package as `bin/ocean` and
`bin/ocean-daemon`, and derives the package version from the tag. It downloads
the official cargo-about 0.9.1 arm64 asset only after matching the repository-
pinned SHA-256, then generates the TUI and daemon dependency-license graphs
with `--frozen --fail`, reproduces applicable Moka and LiveKit protocol NOTICE
files from those exact graphs, and requires byte-identical consecutive output.

Release staging sets `oceanRevision` in `package.json` to the same full
commit used for the binary build and sets the release version from the tag.
The package smoke check verifies the staged revision against the build commit.

The npm package uses the SPDX expression `MIT OR Apache-2.0`. Its exact
13-file payload is the two binaries, updater, shared helper, README, package
metadata, root
`LICENSE`, `LICENSE-APACHE`, `LICENSE-MIT`, `NOTICE.md`, `CREDITS.md`,
`TRADEMARKS.md`, and generated `THIRD-PARTY-LICENSES.txt`. `test-package.sh`
byte-compares the project legal files to the current source tree, checks the
full-text license and upstream-NOTICE inventory, packs the wrapper, and installs it under temporary npm and
Bun prefixes to verify executable links, dependency-free metadata, and sibling
binary layout. The GitHub `ocean-macos-arm64.tar.gz` carries the same legal and
inventory files beside `ocean` and `ocean-daemon`, for an exact nine-file
binary-archive payload.

The read-only validation job uploads one exact artifact. A separate
write-permitted job downloads its ZIP by immutable artifact id, verifies the
upload SHA-256 before extraction, verifies the immutable-tag ruleset, and
re-peels the live tag to the event commit immediately before both release and
package mutation. It then attaches the verified binary archive plus its
checksum to the GitHub Release and publishes the npm package. Reruns accept an
existing version only when its npm integrity matches the validated payload.
Every successfully completing publish converges `latest` to the greatest stable
registry version and confirms that state twice, so concurrent or older tag jobs
cannot leave teammate updates pointing backward. GitHub Release assets remain
tag-addressed and deliberately do not mutate the repository-wide **Latest
Release** pointer, whose value would otherwise depend on job completion order.

`bin/` is git-ignored: binaries exist only in CI staging and in the published
tarball, never in the repo.

## Auth and package-access notes

- `gh auth token` tokens can expire/rotate. If installs start failing with
  401s, rerun step 2 to refresh `~/.npmrc`.
- GitHub's npm registry does not infer public package visibility merely because
  the source repository is public. Publishing with this repository's
  `GITHUB_TOKEN` links repository access, but after the first publish an owner
  must verify the intended visibility and inherited repository access in the
  package settings before giving teammates the install instructions.
