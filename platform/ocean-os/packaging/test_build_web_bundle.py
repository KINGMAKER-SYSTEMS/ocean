#!/usr/bin/env python3
"""Exercise the build of the web app with a stand-in for Trunk, in a repository of its own."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("build-web-bundle.sh")
ROOT = SCRIPT.resolve().parents[3]
TRUNK = """#!{python}
import json, os, pathlib, sys
here = pathlib.Path(__file__).parent
if sys.argv[1:] == ["--version"]:
    print((here / "version").read_text())
    sys.exit()
(here / "call.json").write_text(json.dumps([sys.argv[1:], os.getcwd(), dict(os.environ)]))
out = pathlib.Path(sys.argv[-1])
pathlib.Path("target").mkdir()
pathlib.Path("target/left").touch()
exec((here / "writes").read_text())
"""
GOOD = r"""
(out / "index.html").write_text("<!doctype html>")
(out / "app_bg.wasm").write_bytes(b"\0asm\1\0\0\0/cargo/registry/a.rs")
"""


class WebBundle(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="ocean web bundle ")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.repo = self.root / "ocean"
        self.surface = self.repo / "apps/ocean-surface"
        self.surface.mkdir(parents=True)
        (self.surface / "index.html").write_text("source")
        (self.repo / ".gitignore").write_text("**/target/\n")
        self.script = self.repo / "platform/ocean-os/packaging" / SCRIPT.name
        self.script.parent.mkdir(parents=True)
        shutil.copy(SCRIPT, self.script)
        self.git("init", "-q")
        self.git("add", ".")
        self.git("-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-qm", "start")
        self.tools = self.root / "tools"
        self.tools.mkdir()
        self.write_tool("trunk", TRUNK.replace("{python}", sys.executable))
        self.rust = self.root / "rust"
        self.write_tool("rustc", f'#!/bin/sh\necho "{self.rust}"\n')
        self.wasm = self.rust / "lib/rustlib/wasm32-unknown-unknown/lib"
        self.wasm.mkdir(parents=True)
        (self.tools / "version").write_text("trunk 0.21.14")
        self.trunk_writes(GOOD)
        self.out = self.root / "out"
        self.env = {**os.environ, "HOME": str(self.root / "home"), "PATH": f"{self.tools}:{os.environ['PATH']}",
                    "RUST": str(self.rust)}
        self.env.pop("CARGO_HOME", None)

    def git(self, *args):
        return subprocess.run(["git", "-C", self.repo, *args], check=True, capture_output=True, text=True).stdout

    def write_tool(self, name, text):
        (self.tools / name).write_text(text)
        (self.tools / name).chmod(0o755)

    def trunk_writes(self, code):
        (self.tools / "writes").write_text(code)

    def build(self, *options):
        shutil.rmtree(self.surface / "target", ignore_errors=True)
        return subprocess.run([self.script, *options, self.out], env=self.env, capture_output=True, text=True)

    def test_builds_a_release_outside_the_checkout_in_a_clean_environment(self):
        dirt = {name: "1" for name in ("OCEAN_DAEMON_URL", "TRUNK_BUILD_RELEASE", "TAURI_X", "APPLE_ID", "NO_COLOR",
                                       "RUSTUP_TOOLCHAIN", "CARGO_TARGET_DIR", "RUSTFLAGS")}
        self.env |= dirt
        result = self.build()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertRegex(result.stdout, r"web app: 0\.0 MB")
        arguments, folder, environment = json.loads((self.tools / "call.json").read_text())
        self.assertEqual(arguments, ["build", "--release", "--locked", "--dist", str(self.out)])
        self.assertEqual(folder, str(self.surface))
        self.assertEqual(dirt.keys() & environment.keys(), set())
        self.assertEqual(environment["CARGO_ENCODED_RUSTFLAGS"].split("\x1f"), [
            f"--remap-path-prefix={self.root}/home/.cargo=/cargo", f"--remap-path-prefix={self.rust}=/rust",
            f"--remap-path-prefix={self.repo}=/ocean"])
        self.assertEqual(self.git("status", "--porcelain"), "")

    def test_a_missing_tool_is_3(self):
        (self.tools / "version").write_text("trunk 0.21.13")
        self.assertEqual(self.build().returncode, 3)
        (self.tools / "version").write_text("trunk 0.21.14")
        self.wasm.rmdir()
        self.assertEqual(self.build().returncode, 3)
        self.write_tool("rustc", "#!/bin/sh\nexit 1\n")
        self.assertEqual(self.build().returncode, 3)
        self.assertFalse((self.tools / "call.json").exists())

    def test_the_app_must_come_from_the_commit(self):
        (self.surface / "new.css").touch()
        result = self.build()
        self.assertEqual(result.returncode, 65)
        self.assertIn("new.css", result.stderr)
        self.assertEqual(self.build("--allow-dirty").returncode, 0)

    def test_the_folder_must_be_empty(self):
        self.out.mkdir()
        (self.out / "old.js").touch()
        self.assertEqual(self.build().returncode, 64)
        self.assertTrue((self.out / "old.js").exists())

    def test_an_app_that_cannot_run_or_names_this_computer_fails(self):
        for change, message in (
            ("sys.exit(1)", ""),
            ("(out / 'index.html').unlink()", "no index.html"),
            ("(out / 'app_bg.wasm').unlink()", "no WebAssembly"),
            ("(out / 'app_bg.wasm').write_bytes(bytes(64))", "is not WebAssembly"),
            ("(out / 'a.js').write_text(os.environ['HOME'] + '/a.rs')", "a folder of this computer"),
            ("(out / 'a.js').write_text(os.environ['RUST'] + '/a.rs')", "a folder of this computer"),
            ("(out / 'a.js').write_text(os.getcwd() + '/src/a.rs')", "a folder of this computer"),
        ):
            with self.subTest(change=change):
                shutil.rmtree(self.out, ignore_errors=True)
                self.trunk_writes(GOOD + change)
                result = self.build()
                self.assertEqual(result.returncode, 1)
                self.assertIn(message, result.stderr)

    def test_ocean_serves_every_type_of_file_in_the_app(self):
        # Otherwise the daemon's build refuses the app, and only a release would show it.
        source = (ROOT / "platform/ocean-os/crates/ocean-daemon/src/devices/web/bundle.rs").read_text()
        served = set(re.findall(r'"(\w+)"', "".join(re.findall(r"^ *(\".*) => \"", source, re.M))))
        self.assertLessEqual({"html", "js", "wasm"}, served)
        public = subprocess.run(["git", "-C", ROOT, "ls-files", "apps/ocean-surface/public"],
                                check=True, capture_output=True, text=True).stdout.splitlines()
        self.assertTrue(public)
        self.assertEqual({path.rsplit(".", 1)[-1] for path in public} - served, set())

    def test_the_same_trunk_as_the_workflows(self):
        version = re.search(r"^TRUNK=(\S+)", SCRIPT.read_text(), re.M)[1]
        for workflow in ("ci.yml", "release.yml"):
            text = (ROOT / ".github/workflows" / workflow).read_text()
            self.assertEqual(set(re.findall(r"trunk@(\S+)", text)), {version}, workflow)


if __name__ == "__main__":
    unittest.main()
