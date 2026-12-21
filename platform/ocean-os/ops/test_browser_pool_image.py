#!/usr/bin/env python3
"""Static contract checks for the browser-pool container image.

The image itself is verified with `docker build` and a labelled test container;
these cases pin the properties that must not regress without a rebuild.
"""
import subprocess
from pathlib import Path
import unittest

POOL = Path(__file__).resolve().parent / "browser-pool"


class BrowserPoolImageContract(unittest.TestCase):
    def setUp(self):
        self.dockerfile = (POOL / "Dockerfile").read_text(encoding="utf-8")
        self.entrypoint = (POOL / "entrypoint.sh").read_text(encoding="utf-8")

    def test_base_image_is_pinned_multi_arch_debian(self):
        self.assertIn("FROM debian:bookworm-slim\n", self.dockerfile)

    def test_exposes_cdp_and_novnc_ports_only(self):
        self.assertIn("EXPOSE 9222 6080", self.dockerfile)

    def test_apt_cache_is_removed_in_the_install_layer(self):
        self.assertIn("rm -rf /var/lib/apt/lists/*", self.dockerfile)
        self.assertEqual(self.dockerfile.count("apt-get install"), 1)

    def test_runs_as_non_root_user_without_baked_secrets(self):
        self.assertIn("USER browser", self.dockerfile)
        for marker in ("VOLUME", "ADD http", "COPY .env", "PASSWORD=", "TOKEN="):
            self.assertNotIn(marker, self.dockerfile)

    def test_chromium_exposes_cdp_on_requested_port_and_profile_is_temporary(self):
        self.assertIn("--remote-debugging-address=0.0.0.0", self.entrypoint)
        self.assertIn("--remote-debugging-port=\"${CDP_PORT}\"", self.entrypoint)
        self.assertIn("CDP_PORT=9222", self.entrypoint)
        self.assertIn("--user-data-dir=\"${PROFILE_DIR}\"", self.entrypoint)
        self.assertIn("rm -rf \"${RUNTIME_DIR}\"", self.entrypoint)

    def test_vnc_stays_on_loopback_and_novnc_listens_on_6080(self):
        self.assertIn("-localhost -rfbport \"${VNC_PORT}\"", self.entrypoint)
        self.assertIn("\"0.0.0.0:${NOVNC_PORT}\"", self.entrypoint)

    def test_pool_vnc_secrets_come_from_a_tmpfs_file_x11vnc_deletes(self):
        # The pool (pool_service.py) writes "<control>\n__BEGIN_VIEWONLY__\n<view>\n"
        # over `docker exec` stdin; x11vnc(1) -passwdfile treats passwords after
        # that marker as view-only, and the rm: prefix deletes the file once read.
        self.assertIn('wait_for_owned_file "${OCEAN_BROWSER_VNC_SECRETS}"', self.entrypoint)
        self.assertIn('"${OCEAN_BROWSER_VNC_SECRETS}" != /tmp/*', self.entrypoint)
        self.assertIn('VNC_AUTH=(-passwdfile "rm:${VNC_PASSFILE}")', self.entrypoint)
        self.assertIn('"${VNC_AUTH[@]}" -forever -shared', self.entrypoint)
        self.assertLess(
            self.entrypoint.index('wait_for_owned_file "${OCEAN_BROWSER_VNC_SECRETS}"'),
            self.entrypoint.index("start x11vnc"),
        )
        self.assertNotIn("-viewpasswd", self.entrypoint)
        self.assertNotIn("-passwd ", self.entrypoint)

    def test_secret_file_wait_is_bounded_and_rejects_links_and_foreign_files(self):
        start = self.entrypoint.index("wait_for_owned_file() {")
        body = self.entrypoint[start:self.entrypoint.index("\n}\n", start)]
        self.assertIn("seq 1 300", body)
        self.assertIn('! -L "${path}"', body)
        self.assertIn('-O "${path}"', body)

    def test_seed_profile_is_copied_into_the_tmpfs_profile_before_chromium(self):
        copy = 'cp -R --no-dereference --preserve=mode,timestamps "${OCEAN_BROWSER_PROFILE}/." "${PROFILE_DIR}/"'
        self.assertIn(copy, self.entrypoint)
        self.assertIn('rm -f "${PROFILE_DIR}"/Singleton{Lock,Socket,Cookie}', self.entrypoint)
        self.assertLess(self.entrypoint.index(copy), self.entrypoint.index("start chromium"))
        self.assertLess(self.entrypoint.index('PROFILE_DIR="${RUNTIME_DIR}/profile"'), self.entrypoint.index(copy))
        self.assertNotIn('--user-data-dir="${OCEAN_BROWSER_PROFILE}"', self.entrypoint)

    def test_headless_is_refused_not_ignored(self):
        self.assertIn('case "${OCEAN_BROWSER_HEADLESS:-0}" in', self.entrypoint)
        self.assertIn("is not supported; this computer is always headful", self.entrypoint)
        self.assertLess(self.entrypoint.index('case "${OCEAN_BROWSER_HEADLESS'), self.entrypoint.index("start Xvfb"))
        self.assertNotIn("--headless", self.entrypoint)

    def test_refuses_to_start_without_tmpfs_tmp(self):
        self.assertIn("/proc/mounts", self.entrypoint)
        self.assertIn('$3 == "tmpfs"', self.entrypoint)
        self.assertLess(
            self.entrypoint.index("/proc/mounts"),
            self.entrypoint.index("mktemp -d /tmp/browser-pool"),
        )

    def test_ready_message_follows_cdp_vnc_and_novnc_readiness_checks(self):
        ready = self.entrypoint.index("echo \"browser-pool: ready")
        self.assertLess(self.entrypoint.index("wait_for_http \"http://${CDP_BIND_ADDR}"), ready)
        self.assertLess(self.entrypoint.index("wait_for_rfb \"${VNC_PORT}\""), ready)
        self.assertLess(self.entrypoint.index("wait_for_http \"http://127.0.0.1:${NOVNC_PORT}"), ready)
        self.assertLess(self.entrypoint.index("require_children_running"), ready)
        self.assertIn("never became ready", self.entrypoint)

    def test_vnc_backend_is_checked_with_rfb_banner_not_only_http(self):
        self.assertIn("startswith(b\"RFB \")", self.entrypoint)
        self.assertIn("socket.create_connection((\"127.0.0.1\"", self.entrypoint)

    def test_container_local_probes_ignore_environment_proxies(self):
        self.assertIn("urllib.request.ProxyHandler({})", self.entrypoint)
        self.assertNotIn("urllib.request.urlopen(", self.entrypoint)

    def test_signals_exit_and_cleanup_runs_from_exit_trap_only(self):
        self.assertIn("trap cleanup EXIT", self.entrypoint)
        self.assertIn("trap on_signal INT TERM", self.entrypoint)
        self.assertNotIn("trap cleanup EXIT INT TERM", self.entrypoint)

    def test_readme_documents_per_session_network_isolation(self):
        readme = (POOL.parent / "README.md").read_text(encoding="utf-8")
        self.assertIn("--network ocean-browser-pool-session-1", readme)
        self.assertIn("never the default bridge", readme)

    def test_entrypoint_is_valid_bash(self):
        result = subprocess.run(
            ["bash", "-n", str(POOL / "entrypoint.sh")],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)


class LiveSmokeScriptContract(unittest.TestCase):
    """smoke_live.sh is never run here (it needs a real pool); keep it parseable and its crypto right."""

    def test_smoke_script_is_valid_bash_and_python(self):
        script = POOL / "smoke_live.sh"
        self.assertEqual(subprocess.run(["bash", "-n", str(script)], capture_output=True).returncode, 0)
        text = script.read_text(encoding="utf-8")
        body = text.split("<<'PY'\n", 1)[1].rsplit("\nPY\n", 1)[0]
        library = body.split("\ntry:\n    main()", 1)[0]
        probe = library + (
            "\nassert vnc_response('12345678', bytes(16)) == vnc_response('123456789', bytes(16))"  # 8 chars count
            "\nprint(novnc_websocket('http://10.0.0.1:8766/b/s/c/vnc/vnc.html#path=b/s/c/vnc/websockify&password=pw'))"
            "\ntry:\n    refuse_loopback_pool_url()\nexcept Failed:\n    print('loopback refused')"
        )
        env = {"OCEAN_BROWSER_POOL_URL": "http://127.0.0.1:1", "OCEAN_BROWSER_POOL_TOKEN": "x",
               "DOCKER": "docker", "LIMA_HOST_GATEWAY": "192.168.5.2", "SMOKE_INTERNET_URL": "https://example.com/",
               "PATH": "/usr/bin:/bin"}
        result = subprocess.run(["python3", "-I", "-c", probe], capture_output=True, text=True, env=env, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)  # includes the DES known-answer self-test
        self.assertEqual(result.stdout.splitlines(),
                         ["('ws://10.0.0.1:8766/b/s/c/vnc/websockify', 'pw')", "loopback refused"])
        self.assertIn('"--user", "0", container, "sh", "-c", "touch /smoke-rootfs-write"', text)  # root, not uid 1000
        self.assertIn('inspect["HostConfig"].get("ReadonlyRootfs") is True', text)


if __name__ == "__main__":
    unittest.main()
