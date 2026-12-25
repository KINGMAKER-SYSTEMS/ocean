#!/usr/bin/env python3
"""Exercise release target selection without fetching or building dependencies."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest


PACKAGING = Path(__file__).resolve().parent
FIXTURE = """#!/usr/bin/env python3
import json
from pathlib import Path
import sys
import tomllib

args = sys.argv[1:]
if args == ["--version"]:
    print("cargo-about 0.9.1")
    sys.exit(0)

def option(name):
    return args[args.index(name) + 1]

assert args[0] == "generate"
assert "--frozen" in args and "--fail" in args
package = Path(option("--manifest-path")).parent.name
config = tomllib.loads(Path(option("--config")).read_text())
output = Path(option("--output-file"))
format = option("--format") if "--format" in args else "text"
root = Path(__file__).parent
with (root / "calls.jsonl").open("a") as log:
    log.write(json.dumps([package, format, config]) + "\\n")

if (root / "reject-license").exists():
    sys.exit(1)

target, = config["targets"]
if format == "json":
    crates = []
    for name, version in [
        ("moka", "0.12.15"),
        ("livekit-protocol", "0.5.2"),
        ("livekit-protocol", "0.7.8"),
        (target, "1.0.0"),
    ]:
        manifest = root / (name + "-" + version) / "Cargo.toml"
        crates.append({"package": {
            "name": name, "version": version, "manifest_path": str(manifest)
        }})
    output.write_text(json.dumps({"crates": crates}))
else:
    assert args[-1].endswith("/about.hbs")
    output.write_text(f"{package} licenses for {target}\\n")
"""


class LicenseInventoryTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.fixture = self.root / "cargo-about"
        self.fixture.write_text(FIXTURE)
        self.fixture.chmod(0o755)
        self.output = self.root / "inventory.txt"
        self.policy = (PACKAGING / "about.toml").read_text()
        self.env = os.environ.copy()
        self.env.pop("OCEAN_LICENSE_DIST", None)
        self.env.pop("OCEAN_LICENSE_TARGET", None)
        for path, content in {
            "moka-0.12.15/NOTICE": (
                "src/common/frequency_sketch.rs\nsrc/common/timer_wheel.rs"
            ),
            "livekit-protocol-0.5.2/protocol/NOTICE": "Copyright 2023 LiveKit, Inc.",
            "livekit-protocol-0.7.8/protocol/NOTICE": "Copyright 2023 LiveKit, Inc.",
            "aarch64-apple-darwin-1.0.0/NOTICE": "macOS dependency notice",
            "x86_64-unknown-linux-gnu-1.0.0/NOTICE": "Linux dependency notice",
            "wasm32-unknown-unknown-1.0.0/NOTICE": "web app dependency notice",
        }.items():
            notice = self.root / path
            notice.parent.mkdir(parents=True, exist_ok=True)
            notice.write_text(content)

    def generate(self):
        return subprocess.run(
            [str(PACKAGING / "generate-license-inventory.sh"),
             str(self.fixture), str(self.output)],
            env=self.env, capture_output=True, text=True,
        )

    def check_inventory(self, target, dist, notice, other_notice):
        result = self.generate()
        self.assertEqual(result.returncode, 0, result.stderr)
        policy = tomllib.loads(self.policy)
        policy["targets"] = [target]
        calls = [
            json.loads(line)
            for line in (self.root / "calls.jsonl").read_text().splitlines()
        ]
        web_policy = {**policy, "targets": ["wasm32-unknown-unknown"]}
        self.assertEqual(calls, [
            [package, format, policy if package != "ocean-surface-ui" else web_policy]
            for package in ("ocean-tui", "ocean-daemon", "ocean-surface-ui")
            for format in ("text", "json")
        ])
        inventory = self.output.read_text()
        self.assertIn(f"Ocean {dist} binary distribution", inventory)
        self.assertIn(f"dependencies for {target} are included", inventory)
        for package in ("ocean-tui", "ocean-daemon"):
            self.assertIn(f"{package} licenses for {target}", inventory)
        self.assertIn("ocean-surface-ui licenses for wasm32-unknown-unknown", inventory)
        self.assertIn("web app dependency notice", inventory)
        self.assertIn("The Poppins Project Authors", inventory)
        self.assertIn(notice, inventory)
        self.assertNotIn(other_notice, inventory)
        self.assertEqual((PACKAGING / "about.toml").read_text(), self.policy)

    def test_default_macos_graphs(self):
        self.check_inventory(
            "aarch64-apple-darwin", "macOS arm64",
            "macOS dependency notice", "Linux dependency notice",
        )

    def test_linux_graphs(self):
        self.env.update(
            OCEAN_LICENSE_TARGET="x86_64-unknown-linux-gnu",
            OCEAN_LICENSE_DIST="Linux x86_64 (glibc)",
        )
        self.check_inventory(
            "x86_64-unknown-linux-gnu", "Linux x86_64 (glibc)",
            "Linux dependency notice", "macOS dependency notice",
        )

    def test_invalid_target_is_rejected(self):
        self.env["OCEAN_LICENSE_TARGET"] = 'x86_64-"invalid"'
        self.assertNotEqual(self.generate().returncode, 0)
        self.assertFalse((self.root / "calls.jsonl").exists())
        self.assertFalse(self.output.exists())

    def test_license_failure_does_not_publish_inventory(self):
        (self.root / "reject-license").touch()
        self.assertNotEqual(self.generate().returncode, 0)
        self.assertFalse(self.output.exists())


class PolicyAlignmentTest(unittest.TestCase):
    def test_release_policy_accepts_every_deny_license(self):
        # cargo-about fails closed: each license deny.toml allows (including
        # per-crate exceptions) must also be accepted by packaging/about.toml.
        about = tomllib.loads((PACKAGING / "about.toml").read_text())
        deny = tomllib.loads((PACKAGING.parent / "deny.toml").read_text())
        allowed = set(deny["licenses"]["allow"])
        for exception in deny["licenses"].get("exceptions", []):
            allowed.update(exception["allow"])
        missing = sorted(allowed - set(about["accepted"]))
        self.assertEqual(missing, [])


if __name__ == "__main__":
    unittest.main()
