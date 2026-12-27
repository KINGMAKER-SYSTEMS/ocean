#!/usr/bin/env python3
"""Offline contract checks for the root Ocean OS release workflow."""

from pathlib import Path
import json
import hashlib
import os
import shutil
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


ROOT = Path(__file__).resolve().parent.parent
WORKFLOW = ROOT / ".github/workflows/release.yml"
source = WORKFLOW.read_text()
package = json.loads((ROOT / "platform/ocean-os/packaging/npm/package.json").read_text())


def require(condition: bool, message: str) -> None:
    if not condition:
        raise SystemExit(f"release workflow contract failed: {message}")


require(WORKFLOW.is_file(), "GitHub-discoverable root workflow exists")
require(package["name"] == "@kingmaker-systems/ocean", "release package belongs to the canonical organization")
require(package["repository"] == {
    "type": "git",
    "url": "git+https://github.com/KINGMAKER-SYSTEMS/ocean.git",
    "directory": "platform/ocean-os/packaging/npm",
}, "package links to its canonical monorepo component")
require('scope: "@kingmaker-systems"' in source, "registry authentication uses the organization scope")
require(source.count('package="@kingmaker-systems/ocean"') == 2, "publication and latest-tag reconciliation target the same org package")
require("@risingtides-dev" not in source, "active publisher cannot target the personal package")
require("workflow_dispatch:" in source, "manual release-candidate validation is available")
require("pull_request:" not in source, "routine pull requests do not run release packaging")
require('tags: ["v*"]' in source, "stable tag pattern invokes release validation")
require(
    source.index("workflow_dispatch:") < source.index("  push:") < source.index('tags: ["v*"]'),
    "manual dispatch and stable tag are the only events",
)
require("working-directory: platform/ocean-os" in source, "component commands use monorepo component root")
require('SOURCE_ROOT="$GITHUB_WORKSPACE/platform/ocean-os"' in source, "package smoke test reads component licenses")
require("path: platform/ocean-os/release-staging/" in source, "artifact upload path is repository-root-relative")
require(
    "platform/ocean-os/release-staging/ocean-macos-arm64.tar.gz" in source,
    "release asset paths are repository-root-relative",
)
require("RELEASE_TAG_RULESET_ID:" in source and "OCEAN_RELEASE_TAG_RULESET_ID" in source, "tag policy uses provisioned repository variable")
require('gh api "repos/$GITHUB_REPOSITORY/rulesets/$RELEASE_TAG_RULESET_ID"' in source, "the ruleset read works in a private repository")
require("git fetch" not in source, "no job fetches without the login that the checkout removed")
require(
    "ruleset.bypass_actors != null && ruleset.bypass_actors.length !== 0" in source,
    "returned bypass metadata fails closed",
)
validate_job = source[source.index("  validate:") : source.index("  publish:")]
publish_job = source[source.index("  publish:") :]
require("if: github.ref_type == 'tag'" in publish_job, "only tag refs can publish")
require("if: github.ref_type == 'tag'" in validate_job, "tag dispatch validates tag ancestry")
require('if [[ "$GITHUB_REF_TYPE" == "tag" ]]; then' in validate_job,
        "tag dispatch uses the release version")
require("contents: read" in validate_job, "validation job remains read-only")
require("packages: write" not in validate_job, "validation has no package-write authority")
require("packages: write" in publish_job, "package write scope is confined to publishing")
require('gh release view "$GITHUB_REF_NAME" --repo "$GITHUB_REPOSITORY"' in publish_job,
        "checkout-free release lookup names its repository explicitly")
download_step = publish_job.split("      - name: Download and verify exact validated artifact\n", 1)[1].split("\n      - name:", 1)[0]
require("working-directory: ${{ github.workspace }}" in download_step,
        "checkout-free artifact download starts in the existing workspace")
download_script = "\n".join(line[10:] for line in download_step.split("        run: |\n", 1)[1].splitlines())
# Execute the actual download shell in an empty workspace. Only the network
# command is replaced; digest verification and staging use the real tools.
with tempfile.TemporaryDirectory() as temp:
    fixture = Path(temp)
    payload = fixture / "payload"
    payload.mkdir()
    (payload / "proof.txt").write_text("validated artifact\n")
    archive = Path(shutil.make_archive(str(fixture / "artifact"), "zip", payload))
    bin_dir = fixture / "bin"
    bin_dir.mkdir()
    fake_gh = bin_dir / "gh"
    fake_gh.write_text('#!/bin/sh\ncat "$FIXTURE_ARCHIVE"\n')
    fake_gh.chmod(0o755)
    runner_temp = fixture / "runner"
    runner_temp.mkdir()
    env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}",
           "FIXTURE_ARCHIVE": str(archive), "RUNNER_TEMP": str(runner_temp),
           "GITHUB_REPOSITORY": "fixture/ocean", "ARTIFACT_ID": "1",
           "EXPECTED_DIGEST": hashlib.sha256(archive.read_bytes()).hexdigest()}
    workspace = fixture / "workspace"
    workspace.mkdir()
    subprocess.run(["bash", "-c", download_script], cwd=workspace, env=env, check=True)
    require((workspace / "platform/ocean-os/release-staging/proof.txt").read_text() == "validated artifact\n",
            "verified artifact stages without a source checkout")
    bad_workspace = fixture / "bad-workspace"
    bad_workspace.mkdir()
    result = subprocess.run(["bash", "-c", download_script], cwd=bad_workspace,
                            env={**env, "EXPECTED_DIGEST": "0" * 64})
    require(result.returncode != 0 and not (bad_workspace / "platform").exists(),
            "digest mismatch fails before component staging")
require("draft: true" in source, "GitHub Release stays hidden during package publication")
require(
    source.index('test "$reconciled" = "1"') < source.index("Publish verified GitHub Release"),
    "release publication follows registry convergence",
)
require("-F draft=false" in source, "verified release is made public only after registry convergence")
require("if: github.event_name == 'push' || (!inputs.windows_probe && !inputs.windows_surface_probe && !inputs.windows_native_probe && !inputs.desktop_candidate)" in source, "Windows probes do not also run Mac packaging")
windows_job = source[source.index("  windows-probe:") :]
require("if: github.event_name == 'workflow_dispatch' && inputs.windows_probe" in windows_job, "Windows probe is manual and opt-in")
require("contents: read" in windows_job and ": write" not in windows_job, "Windows probe has no write authority")
require("cargo build --locked --release -p ocean-daemon -p ocean-tui" in windows_job, "Windows probe compiles the actual release binaries")
require("rustc --edition=2021 --test crates/ocean-tui/src/shell/daemon_boot.rs" in windows_job,
        "Windows probe executes actual-source daemon discovery tests")
require("cancel-in-progress: true" in windows_job, "superseded Windows probes cancel by ref")
require("cargo test --locked -p ocean-providers auth_file -- --test-threads=1" in windows_job, "Windows probe exercises credential publication")
require("cargo test --locked -p ocean-oauth store -- --test-threads=1" in windows_job, "Windows probe exercises login credential merges")

# Exercise the actual registry-max function with npm, including its default-tag
# resolution. The first publication has a version tag but no latest tag yet.
registry_function = "registry_max() {" + publish_job.split("registry_max() {", 1)[1].split("\n          reconciled=", 1)[0]
require('npm view "$package@$version" versions --json' in registry_function,
        "registry enumeration does not depend on an existing latest tag")
packument = {"name": "@kingmaker-systems/ocean", "dist-tags": {"version-0.2.1": "0.2.1"},
             "versions": {"0.2.1": {"name": "@kingmaker-systems/ocean", "version": "0.2.1"}}}

class RegistryFixture(BaseHTTPRequestHandler):
    def do_GET(self):
        body = json.dumps(packument).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args):
        pass

server = ThreadingHTTPServer(("127.0.0.1", 0), RegistryFixture)
worker = threading.Thread(target=server.serve_forever, daemon=True)
worker.start()
try:
    with tempfile.TemporaryDirectory() as temp:
        fixture = Path(temp)
        registry = f"http://127.0.0.1:{server.server_port}"
        (fixture / "npmrc").write_text(f"@kingmaker-systems:registry={registry}\n")
        (fixture / "global-npmrc").write_text("")
        env = {key: value for key, value in os.environ.items()
               if key in {"PATH", "HOME", "SYSTEMROOT", "TMPDIR", "LANG"}}
        env.update(NPM_CONFIG_USERCONFIG=str(fixture / "npmrc"),
                   NPM_CONFIG_GLOBALCONFIG=str(fixture / "global-npmrc"),
                   NPM_CONFIG_CACHE=str(fixture / "cache"),
                   NPM_CONFIG_UPDATE_NOTIFIER="false", package=packument["name"], version="0.2.1")

        def registry_max(script=registry_function):
            return subprocess.run(["bash", "-c", "set -euo pipefail\n" + script + "\nregistry_max\n"],
                                  cwd=fixture, env=env, text=True, capture_output=True, timeout=15)

        result = registry_max()
        require(result.returncode == 0 and result.stdout == "0.2.1",
                f"first publication resolves without latest: {result.stderr}")
        old = registry_max(registry_function.replace('"$package@$version"', '"$package"'))
        require(old.returncode != 0, "fixture reproduces the original missing-latest failure")
        packument["versions"]["0.2.2"] = {"name": packument["name"], "version": "0.2.2"}
        result = registry_max()
        require(result.returncode == 0 and result.stdout == "0.2.2",
                "pinned lookup still enumerates newer published versions")
finally:
    server.shutdown()
    worker.join()
    server.server_close()

surface_job = source[source.index("  windows-surface-probe:") :]
require("if: github.event_name == 'workflow_dispatch' && inputs.windows_surface_probe" in surface_job, "Windows Surface probe is manual and opt-in")
require("contents: read" in surface_job and ": write" not in surface_job, "Windows Surface probe has no write authority")
require("working-directory: apps/ocean-surface" in surface_job, "Surface probe uses its own component")
require("cargo test --locked -p ocean-surface-proxy" in surface_job, "Surface probe runs production router and credential fixtures")
require("cargo build --locked --release -p ocean-surface-proxy" in surface_job, "Surface probe builds the real executable")
require("cancel-in-progress: true" in surface_job, "superseded Surface probes cancel by ref")
native_job = source[source.index("  windows-native-probe:") :]
require("if: github.event_name == 'workflow_dispatch' && inputs.windows_native_probe" in native_job, "Native probe is manual and opt-in")
require("contents: read" in native_job and ": write" not in native_job, "Native probe has no write authority")
require("trunk build --locked" in native_job, "Native probe builds the actual UI")
require("cargo test --locked --release --lib" in native_job, "Native probe runs shell and consent fixtures")
require("working-directory: apps/ocean-surface/crates/ocean-tauri" in native_job and "cargo build --locked --release" in native_job, "Native probe builds the actual shell")
desktop_job = source[source.index("  desktop-candidate:") :]
require("if: github.event_name == 'workflow_dispatch' && inputs.desktop_candidate" in desktop_job, "Desktop installer candidate is opt-in")
require("contents: read" in desktop_job and ": write" not in desktop_job, "Desktop candidate cannot publish a release")
require("build_desktop.py" in desktop_job and "if-no-files-found: error" in desktop_job, "Only checked installer outputs become candidate artifacts")
require("macos-15-intel" in desktop_job and "aarch64-apple-darwin" in desktop_job and "x86_64-pc-windows-msvc" in desktop_job, "Candidate covers both Mac architectures and Windows x64")

linux_job = source[source.index("  validate-linux:") : source.index("  publish:")]
require("runs-on: ubuntu-22.04" in linux_job, "Linux release leg builds on a glibc 2.35 (Ubuntu 22.04) baseline")
require("if: github.event_name == 'push' || (!inputs.windows_probe && !inputs.windows_surface_probe && !inputs.windows_native_probe && !inputs.desktop_candidate)" in linux_job, "Linux leg mirrors the macOS packaging gate")
require("contents: read" in linux_job and ": write" not in linux_job, "Linux validation job remains read-only")
require("cargo build --locked --release -p ocean-tui -p ocean-daemon" in linux_job, "Linux leg compiles the same release binaries as macOS")
require("ocean-linux-x86_64.tar.gz" in linux_job, "Linux leg assembles the linux-x86_64 tarball")
require("tar -czf release-staging/ocean-linux-x86_64.tar.gz" in linux_job, "Linux tarball is staged under release-staging")
require("shasum -a 256 ocean-linux-x86_64.tar.gz > ocean-linux-x86_64.tar.gz.sha256" in linux_job, "Linux tarball ships a companion sha256")
require("OCEAN_LICENSE_TARGET: x86_64-unknown-linux-gnu" in linux_job, "Linux license inventory names its dependency target")
require("x86_64-unknown-linux-musl.tar.gz" in linux_job, "Linux leg uses the x86_64 cargo-about build")
mac_job = source[source.index("  validate:") : source.index("  validate-linux:")]
for system, job in (("macOS", mac_job), ("Linux", linux_job)):
    steps = ("--profile minimal --target wasm32-unknown-unknown", "tool: trunk@",
             'packaging/build-web-bundle.sh "$RUNNER_TEMP/web-app"',
             'echo "OCEAN_WEB_BUNDLE=$RUNNER_TEMP/web-app" >> "$GITHUB_ENV"',
             "cargo build --locked --release -p ocean-tui -p ocean-daemon")
    places = [job.find(step) for step in steps]
    require(-1 not in places and places == sorted(places), f"the {system} daemon is built with the web app inside")
publish_job = source[source.index("  publish:") :]
require("if: github.ref_type == 'tag'" in publish_job, "only tag refs can publish")
require("if: github.ref_type == 'tag'" in validate_job, "tag dispatch validates tag ancestry")
require('if [[ "$GITHUB_REF_TYPE" == "tag" ]]; then' in validate_job,
        "tag dispatch uses the release version")
require("needs: [validate, validate-linux]" in publish_job, "publish waits on both validated artifacts")
require("platform/ocean-os/release-staging/ocean-linux-x86_64.tar.gz" in publish_job, "linux tarball is attached to the GitHub Release")
require("platform/ocean-os/release-staging/ocean-linux-x86_64.tar.gz.sha256" in publish_job, "linux sha256 is attached to the GitHub Release")
print("Ocean release workflow root/path/security contract: PASS")
