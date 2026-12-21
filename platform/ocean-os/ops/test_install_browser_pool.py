#!/usr/bin/env python3
"""Offline fixtures: redirect copied HOME tokens, never the process HOME.

Colima, docker, tailscale, openssl, launchd, lsof and curl are mocked; no VM,
image, token or LaunchAgent is ever created for real. Filesystem operations run
in a private temporary tree; plutil lint uses the real tool when available.
"""
import json
import os
from pathlib import Path
import plistlib
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest

SOURCE = Path(__file__).with_name("install-browser-pool.sh")
EGRESS = Path(__file__).parent / "browser-pool" / "ocean-pool-egress"
EGRESS_BIN = "/usr/local/sbin/ocean-pool-egress"
BEGIN = "# ocean-browser-pool: managed provision (begin)"
END = "# ocean-browser-pool: managed provision (end)"
# What colima 0.10.3 writes for a new profile around the provision key.
COLIMA_YAML = """# Number of CPUs to be allocated to the virtual machine.
cpu: 12

# Custom provision scripts for the virtual machine.
# Provisioning scripts are executed on startup and therefore needs to be idempotent.
# Default: []
provision: null

# Modify ~/.ssh/config automatically to include a SSH config for the virtual machine.
sshConfig: true
"""
LABEL = "dev.risingtides.ocean-browser-pool"
TOKEN = "f" * 16 + "0123456789abcdef" * 3
TAILNET = "100.64.0.7"
VM_START = ["start", "--profile", "ocean-browsers", "--runtime", "docker", "--cpu", "12",
            "--memory", "48", "--disk", "40", "--root-disk", "20", "--mount", "none",
            "--activate=false"]
# Lines from `colima start --help` (0.10.3) the installer relies on.
COLIMA_HELP = """  -d, --disk int                    disk size in GiB (default 100)
  -V, --mount strings               directories to mount, suffix ':w' for writable, disable with 'none'
      --root-disk int               disk size in GiB for the root filesystem (default 20)"""
GIB_KIB = 1024 * 1024

MOCK = r'''
import json, os, pathlib, plistlib, subprocess, sys
root = pathlib.Path(os.environ["POOL_FIXTURE_ROOT"])
path = root / "state.json"
state = json.loads(path.read_text())
name = pathlib.Path(sys.argv[0]).name
args = sys.argv[1:]
state["calls"].append([name] + args)
def end(code=0, text=None):
    path.write_text(json.dumps(state))
    if text is not None:
        print(text)
    sys.exit(code)
def flag(key):
    return args[args.index(key) + 1]
if name == "uname":
    end(text=state.get("platform", "Darwin"))
if name == "brew":
    end(98)
if name == "openssl":
    assert args == ["rand", "-hex", "32"], args
    end(text=state.get("generated_token", "ab" * 32))
if name == "tailscale":
    assert args == ["ip", "-4"], args
    end(state.get("tailscale_status", 0), state.get("tailscale_ip", "100.64.0.7\nfd7a::1"))
if name == "df":
    assert args[0] == "-Pk" and len(args) == 2, args
    state["df_path"] = args[1]
    end(0, "Filesystem 1024-blocks Used Available Capacity Mounted on\n"
        f"/dev/fixture 999999999 1 {state.get('free_kib', 500 << 20)} 1% /")
if name == "du":
    assert args[0] == "-sk" and len(args) == 2, args
    relative = os.path.relpath(args[1], os.environ["COLIMA_HOME"])
    end(0, f"{state.get('allocated_kib', {}).get(relative, 0)}\t{args[1]}")
if name == "colima":
    vm = state.get("vm")
    if args == ["start", "--help"]:
        end(0, state.get("help", os.environ["POOL_COLIMA_HELP"]))
    if args[0] == "status":
        end(0 if vm and vm["status"] == "Running" else 1)
    if args == ["list", "--json"]:
        lines = [json.dumps({"name": "default", "status": "Running", "cpus": 12,
                             "memory": 48 << 30, "runtime": "docker"})]
        if vm:
            lines.append(json.dumps(dict(vm, name="ocean-browsers")))
        end(0, "\n".join(lines))
    if args[0] == "start":
        if state.get("start_failure"):
            end(1)
        state["vm"] = {"status": "Running", "cpus": int(flag("--cpu")),
                       "memory": int(flag("--memory")) << 30, "runtime": flag("--runtime")}
        # Colima 0.10 layout: root disk + rendered lima.yaml, and a separate data disk.
        lima = pathlib.Path(os.environ["COLIMA_HOME"]) / "_lima"
        (lima / "colima-ocean-browsers").mkdir(parents=True, exist_ok=True)
        (lima / "_disks/colima-ocean-browsers").mkdir(parents=True, exist_ok=True)
        (lima / "_disks/colima-ocean-browsers/datadisk").touch()
        mounts = (state.get("start_mounts") or
                  ('mounts: []' if flag("--mount") == "none" else 'mounts:\n    - location: "~"\n      writable: true'))
        config = pathlib.Path(os.environ["COLIMA_HOME"]) / "ocean-browsers/colima.yaml"
        if not config.exists() and not state.get("no_colima_yaml"):
            config.parent.mkdir(parents=True, exist_ok=True)
            config.write_text(state.get("colima_yaml", os.environ["POOL_COLIMA_YAML"]))
        (lima / "colima-ocean-browsers/lima.yaml").write_text(
            f"vmType: vz\n{mounts}\nmountType: virtiofs\nprovision:\n    - mode: system\n")
        end()
    if args[:4] == ["ssh", "--profile", "ocean-browsers", "--"]:
        command = args[4:]
        if command == ["sh", "-s"]:
            state.setdefault("provision_runs", []).append(sys.stdin.read())
            if state.get("egress_apply_failure"):
                end(1)
            state["egress_applied"] = True
            end()
        if command == ["sudo", "/usr/local/sbin/ocean-pool-egress", "check"]:
            end(0 if state.get("egress_applied") and not state.get("egress_check_failure") else 1)
        end(98)
    if args[0] == "stop":
        if vm:
            vm["status"] = "Stopped"
        end()
    if args[0] == "delete":
        state["vm"] = None
        end()
    end(98)
if name == "docker":
    if args[:3] == ["--context", "colima-ocean-browsers", "build"]:
        end(1 if state.get("build_failure") else 0)
    end(98)
if name == "launchctl":
    action = args[0]
    if action == "print":
        if state.get("pending", 0):
            state["pending"] -= 1
            if state["pending"] == 0:
                state["loaded"] = False
                state.pop("job_pid", None)
        if state.get("loaded"):
            end(0, f"{args[1]} = {{\n\tstate = running\n\tpid = {state['job_pid']}\n}}")
        end(113)
    if action == "bootout":
        state["pending"] = state.get("unload_polls", 2)
        end()
    if action == "bootstrap":
        if state.get("loaded"):
            end(98)
        plist = plistlib.loads(pathlib.Path(args[-1]).read_bytes())
        argv = plist["ProgramArguments"]
        state["bootstraps"] = state.get("bootstraps", 0) + 1
        state["loaded"] = True
        state["active_host"] = argv[argv.index("--host") + 1]
        state["active_port"] = argv[argv.index("--port") + 1]
        state["active_gateway_host"] = argv[argv.index("--gateway-host") + 1]
        state["active_gateway_port"] = argv[argv.index("--gateway-port") + 1]
        state["service_token"] = plist["EnvironmentVariables"]["OCEAN_BROWSER_POOL_TOKEN"]
        state["next_pid"] = state.get("next_pid", 5100) + 1
        state["job_pid"] = state["next_pid"]
        end()
    end(98)
if name == "lsof":
    port = args[1].split(":", 1)[1]
    entries = []
    if state.get("loaded") and state.get("active_port") == port:
        entries.append((state["job_pid"], state["active_host"]))
    if (state.get("loaded") and state.get("active_gateway_port") == port
            and not state.get("gateway_unbound")):
        entries.append((state["job_pid"], state["active_gateway_host"]))
    if port in state.get("foreign_ports", []):
        entries.append((999, "0.0.0.0"))
    if not entries:
        end(1)
    end(0, "\n".join(f"p{pid}\nf3\nn{'*' if host == '0.0.0.0' else host}:{port}"
                     for pid, host in entries))
if name == "curl":
    config = sys.stdin.read()
    state["health_url"] = args[-1]
    state["health_config"] = config
    expected = f'header = "Authorization: Bearer {state.get("service_token")}"\n'
    end(0, str(state.get("health_status", 200) if config == expected else 401))
if name == "sleep":
    end()
if name == "plutil":
    try:
        plistlib.loads(pathlib.Path(args[-1]).read_bytes())
    except Exception:
        end(1)
    real = os.environ.get("POOL_REAL_PLUTIL")
    if real:
        end(subprocess.run([real] + args, stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL).returncode)
    end()
end(98)
'''


class BrowserPoolInstaller(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="browser-pool-install-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.home = self.root / "home & | \\ <fixture>"
        self.home.mkdir()
        self.repo = self.root / "repo"
        (self.repo / "ops/browser-pool").mkdir(parents=True)
        (self.repo / "deploy").mkdir()
        (self.repo / "ops/browser-pool/pool_service.py").write_text("# fixture service v1\n")
        (self.repo / "ops/browser-pool/gateway.py").write_text("# fixture gateway v1\n")
        shutil.copyfile(EGRESS, self.repo / "ops/browser-pool/ocean-pool-egress")
        self.script = self.repo / "ops" / SOURCE.name
        self.script.write_text(SOURCE.read_text().replace(
            "$HOME", "$OCEAN_POOL_FIXTURE_HOME").replace(
            'LAUNCH_PATH="/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"',
            f'LAUNCH_PATH="{self.root}/homebrew/bin"').replace(
            "/Applications/Tailscale.app", str(self.root / "Tailscale.app")).replace(
            "/opt/homebrew/bin", str(self.root / "homebrew/bin")).replace(
            "/usr/local/bin", str(self.root / "local/bin")))
        shutil.copyfile(SOURCE.parent.parent / "deploy" / f"{LABEL}.plist",
                        self.repo / "deploy" / f"{LABEL}.plist")
        self.bin = self.root / "bin"
        self.bin.mkdir()
        mock = self.bin / "mock"
        mock.write_text(f"#!{sys.executable}\n" + MOCK)
        mock.chmod(0o755)
        for name in ("uname", "brew", "openssl", "tailscale", "colima", "docker",
                     "launchctl", "lsof", "curl", "sleep", "plutil", "df", "du"):
            (self.bin / name).symlink_to(mock)
        launch_docker = self.root / "homebrew/bin/docker"
        launch_docker.parent.mkdir(parents=True)
        launch_docker.symlink_to(mock)
        self.env = {k: v for k, v in os.environ.items() if k != "COLIMA_HOME"}
        self.env.update(PATH=f"{self.bin}:/usr/bin:/bin:/usr/sbin:/sbin",
                        POOL_FIXTURE_ROOT=str(self.root),
                        OCEAN_POOL_FIXTURE_HOME=str(self.home),
                        POOL_COLIMA_HELP=COLIMA_HELP,
                        POOL_COLIMA_YAML=COLIMA_YAML,
                        OCEAN_BROWSER_POOL_HEALTH_ATTEMPTS="3")
        real_plutil = shutil.which("plutil")
        if real_plutil:
            self.env["POOL_REAL_PLUTIL"] = real_plutil
        self.state_file = self.root / "state.json"
        self.state_file.write_text(json.dumps({"calls": [], "loaded": False, "vm": None}))
        self.plist = self.home / f"Library/LaunchAgents/{LABEL}.plist"
        self.pool = self.home / ".local/share/ocean/browser-pool"
        self.service = self.pool / "pool_service.py"
        self.gateway = self.pool / "gateway.py"
        self.token_file = self.home / ".config/ocean-rs/browser-pool.env"

    def configure(self, **values):
        state = self.state()
        state.update(values)
        self.state_file.write_text(json.dumps(state))

    def state(self):
        return json.loads(self.state_file.read_text())

    def run_script(self, *args, ok=True, env=None):
        result = subprocess.run(["bash", str(self.script), *args], env=env or self.env,
                                capture_output=True, text=True)
        if ok:
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        return result

    def calls(self, name, action=None):
        return [c[1:] for c in self.state()["calls"]
                if c[0] == name and (action is None or c[1] == action)
                and c[1:] != ["start", "--help"]]  # the flag probe is asserted separately

    def rendered(self):
        return plistlib.loads(self.plist.read_bytes())

    def file_token(self):
        return self.token_file.read_text().removeprefix("OCEAN_BROWSER_POOL_TOKEN=").strip()

    def assert_no_staging(self):
        self.assertEqual(list(self.home.rglob(".ocean-browser-pool.*")), [])
        self.assertEqual(list(self.home.rglob(".pool_service.*")), [])
        self.assertEqual(list(self.home.rglob(".browser-pool.env.*")), [])
        self.assertFalse((self.home / ".local/share/ocean/.browser-pool-install-lock").exists())

    def test_help_and_argument_errors_have_no_side_effects(self):
        self.assertIn("Usage:", self.run_script("--help").stdout)
        cases = [("--unknown",), ("--bind",), ("--port",), ("--purge",),
                 ("--bind", "--port", "8765"), ("--bind", "localhost"),
                 ("--bind", "256.1.1.1"), ("--bind", "01.2.3.4"), ("--bind", "1.2.3"),
                 ("--bind", "::1")]
        cases += [("--port", p) for p in ("0", "65536", "abc", "-1", "1.2", "")]
        cases += [("--gateway-port", p) for p in ("0", "65536", "abc", "-1", "1.2", "")]
        cases += [("--gateway-port",), ("--gateway-port", "8765"),
                  ("--port", "9000", "--gateway-port", "09000")]
        for args in cases:
            with self.subTest(args=args):
                self.assertEqual(self.run_script(*args, ok=False).returncode, 64)
        self.assertEqual(self.state()["calls"], [])

    def test_install_creates_capped_vm_builds_image_and_renders_owner_only_plist(self):
        result = self.run_script()
        self.assertEqual(self.calls("colima", "start"), [VM_START])
        # No host directory is ever mounted; the build context reaches the VM over
        # the docker API from the checkout path, not through a mount.
        for call in self.calls("colima"):
            if "--mount" in call:
                self.assertEqual(call[call.index("--mount") + 1], "none")
        self.assertIn("up to 60 GiB of host disk (40 GiB data + 20 GiB root)", result.stdout)
        self.assertEqual(self.state()["df_path"], str(self.home))
        self.assertEqual(self.calls("docker"), [["--context", "colima-ocean-browsers", "build",
                                                 "--tag", "ocean-browser:latest",
                                                 str(self.repo / "ops/browser-pool")]])
        plist = self.rendered()
        self.assertEqual(plist["Label"], LABEL)
        self.assertEqual(plist["ProgramArguments"], [
            shutil.which("python3", path=self.env["PATH"]), str(self.service),
            "--host", TAILNET, "--port", "8765", "--advertise-host", TAILNET,
            "--docker", "docker --context colima-ocean-browsers",
            "--image", "ocean-browser:latest", "--seed-root", str(self.pool / "seeds"),
            "--gateway-host", TAILNET, "--gateway-port", "8766", "--min-free-gb", "5",
            "--egress-fix-command",
            "colima ssh --profile ocean-browsers -- sudo /usr/local/sbin/ocean-pool-egress apply"])
        # pool_service.py shlex-splits --docker; it must stay one argv string.
        docker = plist["ProgramArguments"][plist["ProgramArguments"].index("--docker") + 1]
        self.assertEqual(shlex.split(docker), ["docker", "--context", "colima-ocean-browsers"])
        self.assertEqual(plist["WorkingDirectory"], str(self.pool))
        self.assertTrue(plist["KeepAlive"])
        self.assertTrue(plist["RunAtLoad"])
        for key, filename in (("StandardOutPath", "stdout.log"),
                              ("StandardErrorPath", "stderr.log")):
            self.assertEqual(plist[key], str(self.home / "Library/Logs/ocean-browser-pool" / filename))
        self.assertEqual(self.service.read_text(), "# fixture service v1\n")
        self.assertEqual(self.gateway.read_text(), "# fixture gateway v1\n")
        self.assertIn(f"session gateway listens on {TAILNET}:8766", result.stdout)
        for path in (self.plist, self.token_file, self.service, self.gateway):
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600, path)
        self.assertEqual(stat.S_IMODE((self.pool / "seeds").stat().st_mode), 0o700)
        self.assertIn(f"pool_url to http://{TAILNET}:8765", result.stdout)
        self.assertIn(str(self.token_file), result.stdout)
        self.assertEqual(self.state()["health_url"], f"http://{TAILNET}:8765/health")
        self.assert_no_staging()

    def test_token_is_generated_once_plumbed_by_env_and_never_printed_or_in_argv(self):
        result = self.run_script()
        token = "ab" * 32
        self.assertEqual(self.token_file.read_text(), f"OCEAN_BROWSER_POOL_TOKEN={token}\n")
        self.assertEqual(self.rendered()["EnvironmentVariables"], {
            "PATH": "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
            "COLIMA_HOME": str(self.home / ".colima"),
            "OCEAN_BROWSER_POOL_TOKEN": token})
        self.assertNotIn(token, " ".join(self.rendered()["ProgramArguments"]))
        self.assertNotIn(token, result.stdout + result.stderr)
        for call in self.state()["calls"]:
            self.assertNotIn(token, " ".join(call), call)
        self.assertEqual(self.state()["health_config"],
                         f'header = "Authorization: Bearer {token}"\n')

    def test_existing_token_is_reused_and_its_mode_tightened(self):
        self.token_file.parent.mkdir(parents=True)
        self.token_file.write_text(f"# pool\nOCEAN_BROWSER_POOL_TOKEN={TOKEN}\n")
        self.token_file.chmod(0o644)
        self.run_script()
        self.assertEqual(self.calls("openssl"), [])
        self.assertEqual(self.rendered()["EnvironmentVariables"]["OCEAN_BROWSER_POOL_TOKEN"], TOKEN)
        self.assertEqual(stat.S_IMODE(self.token_file.stat().st_mode), 0o600)

    def test_malformed_token_file_fails_without_overwrite(self):
        self.token_file.parent.mkdir(parents=True)
        for content in ("OCEAN_BROWSER_POOL_TOKEN=short\n", "OTHER=x\n"):
            with self.subTest(content=content):
                self.token_file.write_text(content)
                result = self.run_script(ok=False)
                self.assertIn("no valid OCEAN_BROWSER_POOL_TOKEN", result.stderr)
                self.assertEqual(self.token_file.read_text(), content)
        self.assertEqual(self.calls("colima", "start"), [])
        self.assertFalse(self.plist.exists())

    def test_internal_disk_guard_refuses_volumes_paths_and_symlinks(self):
        lima_home = self.root / "colima-internal"
        lima_home.mkdir()
        (lima_home / "_lima").symlink_to("/Volumes/ocean-fixture-absent/lima")
        link = self.root / "colima-link"
        link.symlink_to("/Volumes/ocean-fixture-absent/colima")
        disks_home = self.root / "colima-disks-external"
        (disks_home / "_lima").mkdir(parents=True)
        (disks_home / "_lima/_disks").symlink_to("/Volumes/ocean-fixture-absent/disks")
        for colima_home in ("/Volumes/ocean-fixture-absent/colima", "/volumes/ocean-fixture-absent/colima",
                            str(link), str(lima_home), str(disks_home)):
            with self.subTest(colima_home=colima_home):
                result = self.run_script(ok=False, env=dict(self.env, COLIMA_HOME=colima_home))
                self.assertIn("under /Volumes", result.stderr)
        result = self.run_script(ok=False, env=dict(self.env, COLIMA_HOME="relative/colima"))
        self.assertIn("absolute path", result.stderr)
        self.assertEqual([c[0] for c in self.state()["calls"]], ["uname"] * 6)
        self.assertFalse(self.token_file.exists())
        self.assert_no_staging()

    def test_colima_without_mount_none_or_root_disk_is_refused(self):
        for help_text, message in (
                (COLIMA_HELP.replace(", disable with 'none'", ""), "--mount none"),
                (COLIMA_HELP.replace("--root-disk", "--rootfs"), "--root-disk")):
            with self.subTest(message=message):
                self.configure(help=help_text)
                self.assertIn(message, self.run_script(ok=False).stderr)
        self.assertEqual(self.calls("colima", "start"), [])
        self.assertFalse(self.token_file.exists())
        self.assertFalse(self.plist.exists())

    def test_free_space_preflight_counts_data_and_root_disks(self):
        self.configure(free_kib=60 * GIB_KIB - 1)
        result = self.run_script(ok=False)
        self.assertIn("up to 60 GiB (40 GiB data + 20 GiB root)", result.stderr)
        self.assertEqual(self.calls("colima", "start"), [])
        self.assertFalse(self.token_file.exists())
        self.configure(free_kib=60 * GIB_KIB)
        self.run_script()
        self.assertEqual(self.calls("colima", "start"), [VM_START])

    def test_free_space_preflight_credits_root_and_data_disks_an_existing_vm_holds(self):
        # Real Colima 0.10 layout: the data disk lives apart from the instance dir.
        lima = self.home / ".colima/_lima"
        (lima / "colima-ocean-browsers").mkdir(parents=True)
        (lima / "_disks/colima-ocean-browsers").mkdir(parents=True)
        (lima / "_disks/colima-ocean-browsers/datadisk").touch()
        held = {"_lima/colima-ocean-browsers": 5 * GIB_KIB,
                "_lima/_disks/colima-ocean-browsers": 45 * GIB_KIB}
        self.configure(free_kib=10 * GIB_KIB, allocated_kib=held)
        self.run_script()
        self.assertEqual(sorted(c[1] for c in self.calls("du")),
                         sorted(str(lima / d) for d in ("colima-ocean-browsers",
                                                         "_disks/colima-ocean-browsers")))
        held["_lima/_disks/colima-ocean-browsers"] -= 1
        self.configure(allocated_kib=held)
        self.assertIn("needs", self.run_script(ok=False).stderr)

    def test_internal_colima_home_override_is_accepted(self):
        colima_home = self.root / "colima-internal"
        self.run_script(env=dict(self.env, COLIMA_HOME=str(colima_home)))
        self.assertEqual(self.calls("colima", "start"), [VM_START])

    def test_bind_guard(self):
        for state, message in (({"tailscale_status": 1}, "pass --bind"),
                               ({"tailscale_ip": "0.0.0.0"}, "pass --bind"),
                               ({"tailscale_ip": "not-an-ip"}, "pass --bind")):
            with self.subTest(state=state):
                self.configure(**state)
                self.assertIn(message, self.run_script(ok=False).stderr)
                self.configure(tailscale_status=0, tailscale_ip=TAILNET)
        self.assertEqual(self.calls("colima"), [])
        self.assertFalse(self.plist.exists())

    def test_explicit_bind_skips_tailscale(self):
        self.configure(tailscale_status=1)
        self.run_script("--bind", "127.0.0.1", "--port", "08767")
        argv = self.rendered()["ProgramArguments"]
        self.assertEqual(argv[argv.index("--host") + 1], "127.0.0.1")
        self.assertEqual(argv[argv.index("--port") + 1], "8767")
        self.assertEqual(argv[argv.index("--advertise-host") + 1], "127.0.0.1")
        self.assertEqual(argv[argv.index("--gateway-host") + 1], "127.0.0.1")
        self.assertEqual(self.calls("tailscale"), [])

    def test_every_interface_only_when_explicit_and_advertises_tailnet(self):
        result = self.run_script("--bind", "0.0.0.0")
        self.assertIn("every interface", result.stderr)
        argv = self.rendered()["ProgramArguments"]
        self.assertEqual(argv[argv.index("--host") + 1], "0.0.0.0")
        self.assertEqual(argv[argv.index("--advertise-host") + 1], TAILNET)
        self.assertEqual(argv[argv.index("--gateway-host") + 1], TAILNET)
        self.configure(tailscale_status=1)
        self.assertIn("needs a Tailscale", self.run_script("--bind", "0.0.0.0", ok=False).stderr)

    def test_second_install_converges_without_duplicates(self):
        self.run_script()
        first_plist = self.plist.read_bytes()
        first_token = self.token_file.read_text()
        self.run_script()
        self.assertEqual(self.calls("colima", "start"), [VM_START])
        self.assertEqual(self.calls("openssl"), [["rand", "-hex", "32"]])
        self.assertEqual(self.token_file.read_text(), first_token)
        self.assertEqual(self.plist.read_bytes(), first_plist)
        self.assertEqual(len(self.calls("docker")), 2)
        self.assertEqual(len(self.calls("launchctl", "bootout")), 1)
        self.assertEqual(self.state()["bootstraps"], 2)
        self.assertTrue(self.state()["loaded"])
        self.assertEqual(sorted(p.name for p in self.plist.parent.iterdir()), [self.plist.name])
        self.assert_no_staging()

    def test_running_vm_with_wrong_shape_is_restarted_with_caps(self):
        self.configure(vm={"status": "Running", "cpus": 4, "memory": 8 << 30, "runtime": "docker"})
        self.run_script()
        self.assertEqual([c for c in self.calls("colima") if c[0] in ("stop", "start")],
                         [["stop", "--profile", "ocean-browsers"], VM_START])

    def test_stopped_vm_is_started_with_caps(self):
        self.configure(vm={"status": "Stopped", "cpus": 4, "memory": 8 << 30, "runtime": "docker"})
        self.run_script()
        self.assertEqual(self.calls("colima", "start"), [VM_START])
        self.assertEqual(self.calls("colima", "stop"), [])

    def test_vm_or_build_failure_stops_before_supervision(self):
        for state in ({"start_failure": True}, {"build_failure": True}):
            with self.subTest(state=state):
                self.configure(**state)
                self.run_script(ok=False)
                self.configure(start_failure=False, build_failure=False)
        self.assertEqual(self.calls("launchctl", "bootstrap"), [])
        self.assertFalse(self.plist.exists())
        self.assert_no_staging()

    def test_failed_health_on_first_install_removes_supervision(self):
        self.configure(health_status=503)
        result = self.run_script(ok=False)
        self.assertIn("did not answer HTTP 200", result.stderr)
        self.assertFalse(self.plist.exists())
        self.assertFalse(self.service.exists())
        self.assertFalse(self.gateway.exists())
        self.assertFalse(self.state()["loaded"])
        self.assert_no_staging()

    def test_failed_health_on_upgrade_restores_previous_plist_and_service(self):
        self.run_script()
        previous = self.plist.read_bytes()
        (self.repo / "ops/browser-pool/pool_service.py").write_text("# fixture service v2\n")
        (self.repo / "ops/browser-pool/gateway.py").write_text("# fixture gateway v2\n")
        self.configure(health_status=503)
        self.run_script("--port", "8799", ok=False)
        self.assertEqual(self.plist.read_bytes(), previous)
        self.assertEqual(self.service.read_text(), "# fixture service v1\n")
        self.assertEqual(self.gateway.read_text(), "# fixture gateway v1\n")
        self.assertTrue(self.state()["loaded"])
        self.assertEqual(self.state()["active_port"], "8765")
        self.assert_no_staging()

    def test_gateway_port_is_rendered_and_must_be_owned_by_the_job(self):
        self.run_script("--gateway-port", "09001")
        argv = self.rendered()["ProgramArguments"]
        self.assertEqual(argv[argv.index("--gateway-port") + 1], "9001")
        self.assertEqual(self.state()["active_gateway_port"], "9001")
        previous = self.plist.read_bytes()
        self.configure(gateway_unbound=True)
        result = self.run_script("--gateway-port", "9002", ok=False)
        self.assertIn("did not answer HTTP 200", result.stderr)
        self.assertEqual(self.plist.read_bytes(), previous)
        self.assertEqual(self.state()["active_gateway_port"], "9001")
        self.assert_no_staging()

    def test_missing_gateway_source_is_refused_before_changes(self):
        (self.repo / "ops/browser-pool/gateway.py").unlink()
        self.assertIn("gateway.py", self.run_script(ok=False).stderr)
        self.assertEqual(self.calls("colima", "start"), [])
        self.assertFalse(self.token_file.exists())

    def test_foreign_listener_on_either_port_restores_previous_supervision(self):
        self.run_script()
        previous = self.plist.read_bytes()
        for port in ("8765", "8766"):
            with self.subTest(port=port):
                self.configure(foreign_ports=[port])
                result = self.run_script(ok=False)
                self.assertIn(f"another process listens on port {port}", result.stderr)
                self.assertEqual(self.plist.read_bytes(), previous)
                self.assertTrue(self.state()["loaded"])
                self.assert_no_staging()
        self.assertEqual(self.state()["bootstraps"], 3)  # first install + one recovery per case

    def provision_block(self):
        lines = (self.home / ".colima/ocean-browsers/colima.yaml").read_text().splitlines()
        self.assertEqual((lines.count(BEGIN), lines.count(END)), (1, 1))
        block = lines[lines.index(BEGIN) + 1:lines.index(END)]
        self.assertEqual(block[:3], ["provision:", "  - mode: ready", "    script: |"])
        return "\n".join(line[6:] for line in block[3:])

    def test_egress_firewall_is_provisioned_for_every_vm_start_and_applied_now(self):
        self.run_script()
        script = self.provision_block()
        # The same script runs now (over colima ssh) and on every later VM start.
        self.assertEqual(self.state()["provision_runs"], [script + "\n"])
        body = script.split("<<'OCEAN_POOL_EGRESS'\n", 1)[1].split("\nOCEAN_POOL_EGRESS\n", 1)
        self.assertEqual(body[0] + "\n", EGRESS.read_text())
        self.assertEqual(body[1], f"sudo chmod 0755 {EGRESS_BIN}\nsudo {EGRESS_BIN} apply")
        self.assertIn(["ssh", "--profile", "ocean-browsers", "--", "sudo", EGRESS_BIN, "check"],
                      self.calls("colima", "ssh"))
        yaml = (self.home / ".colima/ocean-browsers/colima.yaml").read_text()
        self.assertNotIn("provision: null", yaml)
        self.assertTrue(yaml.startswith("# Number of CPUs"))
        self.assertIn("sshConfig: true", yaml)
        # The firewall is in place before the image build or any box.
        names = [c[0] + ":" + c[1] for c in self.state()["calls"] if c[0] in ("colima", "docker")]
        self.assertLess(names.index("colima:ssh"), names.index("docker:--context"))

    def test_egress_provision_reruns_converge_without_duplicates(self):
        self.run_script()
        first = (self.home / ".colima/ocean-browsers/colima.yaml").read_bytes()
        self.run_script()
        self.assertEqual((self.home / ".colima/ocean-browsers/colima.yaml").read_bytes(), first)
        self.assertEqual(len(self.state()["provision_runs"]), 2)

    def test_foreign_provision_entries_are_not_overwritten(self):
        custom = COLIMA_YAML.replace("provision: null", "provision:\n  - mode: system\n    script: echo mine")
        self.configure(colima_yaml=custom)
        result = self.run_script(ok=False)
        self.assertIn("provision entries this installer did not write", result.stderr)
        self.assertEqual((self.home / ".colima/ocean-browsers/colima.yaml").read_text(), custom)
        self.assertEqual(self.calls("docker"), [])
        self.assertFalse(self.plist.exists())

    def test_egress_apply_or_check_failure_stops_before_any_box(self):
        for state, message in (({"egress_apply_failure": True}, "Cannot apply the box egress firewall"),
                               ({"egress_check_failure": True}, "egress firewall in the ocean-browsers VM is not in place")):
            with self.subTest(state=state):
                self.configure(**state)
                self.assertIn(message, self.run_script(ok=False).stderr)
                self.configure(egress_apply_failure=False, egress_check_failure=False)
        self.assertEqual(self.calls("docker"), [])
        self.assertEqual(self.calls("launchctl", "bootstrap"), [])

    def test_missing_colima_config_is_refused(self):
        self.configure(no_colima_yaml=True)
        self.assertIn("did not write", self.run_script(ok=False).stderr)
        self.assertEqual(self.calls("docker"), [])

    def test_plist_lets_a_full_pool_drain_and_installer_waits_for_it(self):
        self.run_script()
        self.assertEqual(self.rendered()["ExitTimeOut"], 180)
        # A drain longer than 60 s (but inside ExitTimeOut) must not be called stuck.
        self.configure(unload_polls=70)
        self.run_script("--uninstall")
        self.assertFalse(self.state()["loaded"])

    def test_running_vm_that_mounts_host_directories_is_restarted_without_mounts(self):
        self.run_script()
        lima_yaml = self.home / ".colima/_lima/colima-ocean-browsers/lima.yaml"
        lima_yaml.write_text('mounts:\n    - location: "~"\n      writable: true\n')
        self.run_script()
        self.assertEqual([c[0] for c in self.calls("colima") if c[0] in ("stop", "start")],
                         ["start", "stop", "start"])
        self.assertIn("mounts: []", lima_yaml.read_text())

    def test_vm_that_still_mounts_after_start_is_refused(self):
        self.configure(start_mounts='mounts:\n    - location: "~"')
        result = self.run_script(ok=False)
        self.assertIn("still mounts host directories", result.stderr)
        self.assertEqual(self.calls("docker"), [])
        self.assertFalse(self.plist.exists())

    def test_uninstall_unloads_agent_and_stops_vm_but_keeps_token(self):
        self.run_script()
        result = self.run_script("--uninstall")
        self.assertIn("Stopped the ocean-browsers VM", result.stdout)
        self.assertFalse(self.plist.exists())
        self.assertFalse(self.state()["loaded"])
        self.assertEqual(self.calls("colima", "stop"), [["stop", "--profile", "ocean-browsers"]])
        self.assertEqual(self.calls("colima", "delete"), [])
        self.assertTrue(self.token_file.exists())
        self.assertTrue(self.service.exists())
        self.assert_no_staging()

    def test_uninstall_purge_deletes_vm_pool_files_and_token(self):
        self.run_script()
        self.assertTrue((self.home / ".colima/ocean-browsers/colima.yaml").exists())
        kept = self.plist.parent / ".ocean-browser-pool.backup.KEPT01"
        kept.write_text("token-bearing backup")
        self.run_script("--uninstall", "--purge")
        self.assertFalse(kept.exists())
        self.assertEqual(self.calls("colima", "delete"),
                         [["delete", "--force", "--data", "--profile", "ocean-browsers"]])
        for path in (self.plist, self.pool, self.token_file):
            self.assertFalse(path.exists(), path)

    def test_uninstall_without_vm_or_agent_is_a_no_op(self):
        self.run_script("--uninstall")
        self.assertEqual(self.calls("colima", "stop"), [])
        self.assertEqual(self.calls("launchctl", "bootout"), [])

    def test_live_lock_and_non_macos_are_refused(self):
        lock = self.home / ".local/share/ocean/.browser-pool-install-lock"
        lock.mkdir(parents=True)
        self.assertIn("owns", self.run_script(ok=False).stderr)
        self.assertTrue(lock.exists())
        lock.rmdir()
        self.configure(platform="Linux")
        self.assertIn("requires macOS", self.run_script(ok=False).stderr)
        self.assertEqual(self.calls("colima"), [])


FAKE_IPTABLES = r'''
import json, os, pathlib, sys
path = pathlib.Path(os.environ["EGRESS_FIXTURE_STATE"])
state = json.loads(path.read_text())
args = sys.argv[1:]
assert args[0] == "-w", args
args = args[1:]
chains = state["chains"]
def end(code=0, text=None):
    path.write_text(json.dumps(state))
    if text is not None:
        print(text)
    sys.exit(code)
if args[:2] == ["-n", "-L"]:
    end(0 if args[2] in chains else 1)
op, chain, rest = args[0], args[1], args[2:]
if op != "-C" and op != "-S":
    state["writes"].append(args)
if chain not in chains and op != "-N":
    end(1)
if op == "-N":
    if chain in chains:
        end(1)
    chains[chain] = []
    end()
if op == "-F":
    chains[chain] = []
    end()
if op == "-A":
    chains[chain].append(" ".join(rest))
    end()
if op == "-I":
    assert rest[0] == "1", rest
    chains[chain].insert(0, " ".join(rest[1:]))
    end()
if op == "-C":
    end(0 if " ".join(rest) in chains[chain] else 1)
if op == "-S":
    end(0, "\n".join([f"-N {chain}"] + [f"-A {chain} {rule}" for rule in chains[chain]]))
end(2)
'''

FWD_RULES = [
    "-m conntrack --ctstate ESTABLISHED,RELATED -j RETURN",
    "-d 192.168.5.3/32 -p udp --dport 53 -j RETURN",
    "-d 192.168.5.3/32 -p tcp --dport 53 -j RETURN",
] + [f"-d {net} -j DROP" for net in (
    "192.168.5.0/24", "100.64.0.0/10", "10.0.0.0/8", "172.16.0.0/12",
    "192.168.0.0/16", "169.254.0.0/16", "127.0.0.0/8")]
IN_RULES = ["-m conntrack --ctstate ESTABLISHED,RELATED -j RETURN", "-j DROP"]


class EgressFirewall(unittest.TestCase):
    """ocean-pool-egress against a fake iptables that models chains and rule order."""

    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="pool-egress-")
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        fake = root / "bin/iptables"
        fake.parent.mkdir()
        fake.write_text(f"#!{sys.executable}\n" + FAKE_IPTABLES)
        fake.chmod(0o755)
        self.state_file = root / "iptables.json"
        # What dockerd leaves: DOCKER-USER, jumped to first from FORWARD.
        self.write_state({"INPUT": ["-i lo -j ACCEPT"], "FORWARD": ["-j DOCKER-USER", "-j DOCKER-FORWARD"],
                          "DOCKER-USER": [], "DOCKER-FORWARD": []})
        self.env = dict(os.environ, PATH=f"{fake.parent}:/usr/bin:/bin",
                        EGRESS_FIXTURE_STATE=str(self.state_file))

    def write_state(self, chains):
        self.state_file.write_text(json.dumps({"chains": chains, "writes": []}))

    def state(self):
        return json.loads(self.state_file.read_text())

    def run_egress(self, action):
        return subprocess.run(["sh", str(EGRESS), action], env=self.env,
                              capture_output=True, text=True)

    def test_apply_installs_ordered_rules_for_pool_bridges_only(self):
        self.assertEqual(self.run_egress("apply").returncode, 0)
        chains = self.state()["chains"]
        self.assertEqual(chains["OCEAN-POOL-FWD"], FWD_RULES)
        self.assertEqual(chains["OCEAN-POOL-IN"], IN_RULES)
        self.assertEqual(chains["DOCKER-USER"], ["-i obp+ -j OCEAN-POOL-FWD"])
        self.assertEqual(chains["INPUT"], ["-i obp+ -j OCEAN-POOL-IN", "-i lo -j ACCEPT"])
        self.assertEqual(self.run_egress("check").returncode, 0)

    def test_reapply_changes_nothing_and_never_duplicates(self):
        self.run_egress("apply")
        before = self.state()["chains"]
        self.write_state(before)
        result = self.run_egress("apply")
        self.assertEqual(result.returncode, 0)
        self.assertIn("already in place", result.stdout)
        self.assertEqual(self.state()["writes"], [])
        self.assertEqual(self.state()["chains"], before)

    def test_check_fails_on_drift_and_apply_restores_exact_rules(self):
        self.run_egress("apply")
        chains = self.state()["chains"]
        drifts = {
            "missing drop": dict(chains, **{"OCEAN-POOL-FWD": FWD_RULES[:3] + FWD_RULES[4:]}),
            "extra accept": dict(chains, **{"OCEAN-POOL-FWD": ["-j ACCEPT"] + FWD_RULES}),
            "input open": dict(chains, **{"OCEAN-POOL-IN": IN_RULES[:1]}),
            "jump lost": dict(chains, **{"DOCKER-USER": []}),
            "input jump lost": dict(chains, **{"INPUT": ["-i lo -j ACCEPT"]}),
        }
        for name, drifted in drifts.items():
            with self.subTest(name):
                self.write_state(drifted)
                self.assertEqual(self.run_egress("check").returncode, 1)
                self.assertEqual(self.run_egress("apply").returncode, 0)
                self.assertEqual(self.state()["chains"], chains)

    def test_without_docker_user_both_fail_loudly(self):
        for chains in ({"INPUT": [], "FORWARD": []},
                       {"INPUT": [], "FORWARD": [], "DOCKER-USER": []}):
            with self.subTest(chains=chains):
                self.write_state(chains)
                self.assertEqual(self.run_egress("check").returncode, 1)
                result = self.run_egress("apply")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("iptables backend", result.stderr)

    def test_unknown_action_is_a_usage_error(self):
        self.assertEqual(self.run_egress("flush").returncode, 64)
        self.assertEqual(self.state()["writes"], [])


if __name__ == "__main__":
    unittest.main()
