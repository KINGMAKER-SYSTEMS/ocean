"""The phone action allow-list and session document: exact argv, bounds,
injection attempts, output parsing. Pure functions; nothing runs.

Run from platform/ocean-os:
    python3 -B -m unittest discover -s ops/phone-pool -p 'test_*.py'
"""

import base64
from pathlib import Path
import shlex
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))

import phone_actions as actions  # noqa: E402
from phone_actions import Device, PoolError  # noqa: E402
import phone_session  # noqa: E402
from phone_runtime import PhoneContainer  # noqa: E402

ADB = ("adb", "-s", "127.0.0.1:5555")
DEVICE = Device("127.0.0.1:5555", 720, 1280)
IME = Device("127.0.0.1:5555", 720, 1280, unicode_ime=True)
INJECTIONS = ("a'; reboot; '", "$(reboot)", "`reboot`", "a && reboot", "a | sh", "a > /data/x", "'\"'\"'", "\\'")


def send_text(arg):
    """AOSP InputShellCommand.sendText's escape pass: each %s becomes a space."""
    buff, escape, i = list(arg), False, 0
    while i < len(buff):
        if escape:
            escape = False
            if buff[i] == "s":
                buff[i] = " "
                i -= 1
                del buff[i]
        if buff[i] == "%":
            escape = True
        i += 1
    return "".join(buff)


def device_line(step):
    """What the phone's shell parses: adb joins everything after the service keyword with spaces."""
    return shlex.split(" ".join(step[4:]))


class ActionTestCase(unittest.TestCase):
    def plan(self, action, device=DEVICE, **params):
        return actions.build_plan(device, action, params)

    def assertRefused(self, action, status=400, code="invalid_action", device=DEVICE, **params):
        with self.assertRaises(PoolError) as caught:
            self.plan(action, device, **params)
        self.assertEqual((caught.exception.status, caught.exception.code), (status, code))


class InputActionTests(ActionTestCase):
    def test_tap_exact_and_bounded_by_reported_screen(self):
        plan = self.plan("tap", x=719, y=1279)
        self.assertEqual(plan.steps, ((*ADB, "shell", "input", "tap", "719", "1279"),))
        self.assertTrue(plan.mutates)
        self.assertEqual(plan.output, "none")
        for x, y in ((720, 0), (0, 1280), (-1, 0), (1.5, 0), ("5", 0), (True, 0), (None, 0)):
            self.assertRefused("tap", x=x, y=y)
        # A landscape report moves the bounds with it.
        landscape = Device("127.0.0.1:5555", 1280, 720)
        self.assertEqual(self.plan("tap", landscape, x=1000, y=700).steps[0][-2:], ("1000", "700"))
        self.assertRefused("tap", device=landscape, x=10, y=720)

    def test_unknown_screen_refuses_coordinates(self):
        self.assertRefused("tap", 500, "unknown_screen", Device("127.0.0.1:5555", 0, 0), x=1, y=1)

    def test_swipe_exact_default_duration_and_bounds(self):
        self.assertEqual(
            self.plan("swipe", x1=1, y1=2, x2=3, y2=4, duration_ms=250).steps,
            ((*ADB, "shell", "input", "swipe", "1", "2", "3", "4", "250"),),
        )
        self.assertEqual(self.plan("swipe", x1=1, y1=2, x2=3, y2=4).steps[0][-1], "300")
        self.assertRefused("swipe", x1=1, y1=1280, x2=3, y2=4)
        self.assertRefused("swipe", x1=1, y1=2, x2=3, y2=4, duration_ms=10_001)
        self.assertRefused("swipe", x1=1, y1=2, x2=3, y2=4, duration_ms=False)

    def test_key_from_fixed_table_only(self):
        self.assertEqual(self.plan("key", key="back").steps, ((*ADB, "shell", "input", "keyevent", "KEYCODE_BACK"),))
        for bad in ("KEYCODE_HOME", "3", "home; reboot", "", None, ["home"]):
            self.assertRefused("key", key=bad)


class TypeTests(ActionTestCase):
    def typed(self, text):
        """The text the phone ends up typing, simulating InputShellCommand.sendText per call."""
        out = []
        for step in self.plan("type", text=text).steps:
            self.assertEqual(step[:6], (*ADB, "shell", "input", "text"))
            [arg] = device_line(step)[2:]
            out.append(send_text(arg))
        return "".join(out)

    def test_spaces_quotes_and_shell_metacharacters_arrive_literally(self):
        for text in ("hello world", "it's", 'say "hi"', *INJECTIONS, "50% off", "100%sure", "%s", "%%s", "% s", "a\\b"):
            self.assertEqual(self.typed(text), text, text)

    def test_every_step_is_one_quoted_word(self):
        for text in INJECTIONS:
            for step in self.plan("type", text=text).steps:
                self.assertEqual(len(device_line(step)), 3, step)

    def test_literal_percent_s_is_split_across_calls(self):
        self.assertEqual(actions.input_text_chunks("100%sure"), ["100%", "sure"])
        self.assertEqual(actions.input_text_chunks("a b"), ["a%sb"])

    def test_long_text_is_chunked(self):
        plan = self.plan("type", text="x" * 1000)
        self.assertEqual(len(plan.steps), 5)
        self.assertEqual(self.typed("x" * 1000), "x" * 1000)

    def test_unicode_needs_the_ime_then_uses_base64_broadcast(self):
        self.assertRefused("type", 400, "unicode_needs_ime", text="héllo")
        ime = Device("127.0.0.1:5555", 720, 1280, unicode_ime=True)
        plan = actions.build_plan(ime, "type", {"text": "héllo 你好 'x'"})
        check_ime, step = plan.steps
        self.assertEqual(check_ime, (*ADB, "shell", "settings", "get", "secure", "default_input_method"))
        self.assertEqual(plan.checks, (("ime_active",), ("broadcast",)))
        self.assertEqual(step[:10], (*ADB, "shell", "am", "broadcast", "-a", "ADB_INPUT_B64", "--es", "msg"))
        self.assertEqual(base64.b64decode(step[-1]).decode("utf-8"), "héllo 你好 'x'")
        self.assertEqual(len(device_line(step)), 7)
        # ASCII still uses input text even with the IME present.
        self.assertEqual(actions.build_plan(ime, "type", {"text": "ok"}).steps[0][4:6], ("input", "text"))

    def test_refuses_control_characters_empty_long_and_non_strings(self):
        for bad in ("", "line\nbreak", "tab\t", "nul\x00", "del\x7f", "x" * 1001, "\ud800", 5, None):
            self.assertRefused("type", text=bad)


class AppActionTests(ActionTestCase):
    def test_open_url_quoted_and_http_only(self):
        [step] = self.plan("open_url", url="https://example.com/a?b=1&c='x'").steps
        self.assertEqual(step[:9], (*ADB, "shell", "am", "start", "-a", "android.intent.action.VIEW", "-d"))
        self.assertEqual(device_line(step), ["am", "start", "-a", "android.intent.action.VIEW", "-d",
                                             "https://example.com/a?b=1&c='x'"])
        for bad in ("javascript:alert(1)", "intent://x#Intent;end", "file:///data", "content://x", "tel:1",
                    "https://a b", "https://é", "", "x" * 2049, None):
            self.assertRefused("open_url", url=bad)

    def test_launch_validates_package_name(self):
        self.assertEqual(
            self.plan("launch", package="com.example.app").steps,
            ((*ADB, "shell", "monkey", "-p", "com.example.app", "-c", "android.intent.category.LAUNCHER", "1"),),
        )
        for bad in ("com", "com.example;reboot", "com.example app", "1com.x", "com..x", "-p", "a." * 200, None):
            self.assertRefused("launch", package=bad)

    def test_list_packages(self):
        self.assertEqual(self.plan("list_packages").steps, ((*ADB, "shell", "pm", "list", "packages"),))
        self.assertEqual(self.plan("list_packages", third_party=True).steps[0][-1], "-3")
        self.assertFalse(self.plan("list_packages").mutates)
        self.assertRefused("list_packages", third_party="yes")

    def test_screenshot_ui_dump_and_screen_size(self):
        shot = self.plan("screenshot")
        self.assertEqual(shot.steps, ((*ADB, "exec-out", "screencap", "-p"),))
        self.assertEqual((shot.output, shot.max_output_bytes), ("png", actions.SCREENSHOT_MAX_BYTES))
        dump = self.plan("ui_dump")
        path = dump.steps[0][-1]
        self.assertRegex(path, r"\A/data/local/tmp/ocean-ui-[0-9a-f]{16}\.xml\Z")
        self.assertEqual(dump.steps, (
            (*ADB, "shell", "uiautomator", "dump", path),
            (*ADB, "exec-out", "cat", path),
        ))
        self.assertEqual(dump.checks, (("dumped", path), None))
        self.assertEqual(dump.cleanup, ((*ADB, "shell", "rm", "-f", path),))
        self.assertEqual((dump.output, dump.max_output_bytes, dump.result_step), ("xml", actions.UI_DUMP_MAX_BYTES, 1))
        # Every call gets its own file, so concurrent dumps cannot read each other's.
        self.assertNotEqual(self.plan("ui_dump").steps[0][-1], path)
        self.assertEqual(self.plan("screen_size").steps, ((*ADB, "shell", "wm", "size"),))

    def test_unknown_action_bad_params_and_bad_serial(self):
        self.assertRefused("reboot")
        self.assertRefused("shell", cmd="id")
        with self.assertRaises(PoolError):
            actions.build_plan(DEVICE, "tap", ["x", 1])
        self.assertRefused("screenshot", 500, "invalid_serial", Device("x; reboot", 720, 1280))

    def test_unsafe_device_argument_is_a_programming_error(self):
        with self.assertRaises(PoolError) as caught:
            actions._device(DEVICE, "shell", "input", "text", "a b")
        self.assertEqual(caught.exception.code, "unsafe_argument")

    def test_mutating_and_read_only_sets_cover_every_action(self):
        self.assertEqual(set(actions.ACTIONS), actions.MUTATING | actions.READ_ONLY)
        self.assertFalse(actions.MUTATING & actions.READ_ONLY)


class InstallApkTests(ActionTestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        base = Path(scratch.name).resolve()
        self.root = base / "apks"
        self.root.mkdir()
        (self.root / "app.apk").write_bytes(b"PK" + b"\0" * 98)
        (self.root / "notes.txt").write_text("x")
        (self.root / "empty.apk").write_bytes(b"")
        (base / "outside.apk").write_bytes(b"PK")
        (self.root / "link.apk").symlink_to(base / "outside.apk")
        self.device = Device("127.0.0.1:5555", 720, 1280, apk_root=self.root)

    def test_streams_the_apk_into_the_package_manager(self):
        plan = self.plan("install_apk", self.device, path=str(self.root / "app.apk"))
        self.assertEqual(plan.steps, ((*ADB, "exec-in", "cmd", "package", "install", "-r", "-t", "-S", "100"),))
        self.assertEqual(plan.stdin_path, str(self.root / "app.apk"))
        self.assertEqual((plan.output, plan.timeout_seconds), ("install", actions.INSTALL_TIMEOUT))

    def test_outside_root_and_missing_look_the_same(self):
        # One answer for both, so the endpoint is not a host file-existence oracle.
        for path in (self.root / ".." / "outside.apk", self.root / "link.apk", Path("/etc/hosts"),
                     self.root / "nope.apk", Path("/nonexistent/x.apk")):
            self.assertRefused("install_apk", 404, "apk_not_found", self.device, path=str(path))

    def test_refuses_missing_non_apk_empty_unset_root_and_oversize(self):
        self.assertRefused("install_apk", 400, "invalid_apk", self.device, path=str(self.root / "notes.txt"))
        self.assertRefused("install_apk", 400, "invalid_apk", self.device, path=str(self.root))
        self.assertRefused("install_apk", 413, "apk_too_large", self.device, path=str(self.root / "empty.apk"))
        self.assertRefused("install_apk", 503, "apk_root_unset", DEVICE, path=str(self.root / "app.apk"))
        self.assertRefused("install_apk", 400, "invalid_action", self.device, path=None)
        original = actions.MAX_APK_BYTES
        actions.MAX_APK_BYTES = 10
        try:
            self.assertRefused("install_apk", 413, "apk_too_large", self.device, path=str(self.root / "app.apk"))
        finally:
            actions.MAX_APK_BYTES = original


class ParseOutputTests(unittest.TestCase):
    def outputs(self, action, result, *, before=b"", **params):
        plan = actions.build_plan(DEVICE if action != "type" else IME, action, params)
        data = [before] * len(plan.steps)
        data[plan.result_step] = result
        return plan, data

    def parse(self, action, result, **params):
        return actions.parse_output(*self.outputs(action, result, **params))

    def assertBad(self, action, result, status=502, code="bad_output", **params):
        with self.assertRaises(PoolError) as caught:
            self.parse(action, result, **params)
        self.assertEqual((caught.exception.status, caught.exception.code), (status, code))
        return caught.exception

    def test_png_checked(self):
        png = actions.PNG_MAGIC + b"rest"
        self.assertEqual(self.parse("screenshot", png), png)
        self.assertBad("screenshot", b"error: device offline")

    def test_ui_dump_needs_a_fresh_dump_and_trims_status_text(self):
        xml = '<?xml version="1.0" encoding="UTF-8"?><hierarchy rotation="0"><node text="é"/></hierarchy>'
        plan = actions.build_plan(DEVICE, "ui_dump", {})
        path = plan.steps[0][-1]
        dumped = f"UI hierchary dumped to: {path}\n".encode()
        self.assertEqual(actions.parse_output(plan, [dumped, (xml + "\n").encode()]), xml)
        # uiautomator often exits 0 after failing; even well-formed XML in step 2 must not be trusted then.
        for step1 in (b"ERROR: null root node returned by UiTestAutomationBridge.\n",
                      b"UI hierchary dumped to: /data/local/tmp/ocean-ui-0000000000000000.xml\n", b""):
            with self.assertRaises(PoolError) as caught:
                actions.parse_output(plan, [step1, xml.encode()])
            self.assertEqual(caught.exception.code, "ui_dump_failed")
        with self.assertRaises(PoolError):
            actions.parse_output(plan, [dumped, b"cat: No such file or directory"])

    def test_packages_parsed_and_filtered(self):
        data = b"package:com.b.app\npackage:com.a.app\npackage:bad name\nWARNING: x\n"
        self.assertEqual(self.parse("list_packages", data), ["com.a.app", "com.b.app"])

    def test_screen_size_prefers_override(self):
        self.assertEqual(self.parse("screen_size", b"Physical size: 720x1280\n"), {"width": 720, "height": 1280})
        self.assertEqual(self.parse("screen_size", b"Physical size: 720x1280\nOverride size: 1080x1920\n"),
                         {"width": 1080, "height": 1920})
        self.assertBad("screen_size", b"")

    def test_install_success_and_failure_code(self):
        with tempfile.TemporaryDirectory() as root:
            (Path(root) / "a.apk").write_bytes(b"PK")
            device = Device("127.0.0.1:5555", 720, 1280, apk_root=Path(root))
            plan = actions.build_plan(device, "install_apk", {"path": str(Path(root) / "a.apk")})
        self.assertEqual(actions.parse_output(plan, [b"Success\n"]), {"installed": True})
        for text in (b"Failure [INSTALL_FAILED_INVALID_APK: x]\n", b"Error: no Success here\n"):
            with self.assertRaises(PoolError) as caught:
                actions.parse_output(plan, [text])
            self.assertEqual((caught.exception.status, caught.exception.code), (422, "install_failed"))
        with self.assertRaises(PoolError) as caught:
            actions.parse_output(plan, [b"Failure [INSTALL_FAILED_INVALID_APK: x]\n"])
        self.assertEqual(caught.exception.message, "INSTALL_FAILED_INVALID_APK")

    def test_open_url_failure_text_is_an_error_not_ok(self):
        ok = b"Starting: Intent { act=android.intent.action.VIEW dat=https://example.com/... }\n"
        self.assertIsNone(self.parse("open_url", ok, url="https://example.com"))
        for text in (b"Starting: Intent { ... }\nError: Activity not started, unable to resolve Intent { ... }\n",
                     b"Exception occurred while executing 'start':\n"):
            error = self.assertBad("open_url", text, 422, "open_url_failed", url="https://example.com")
            self.assertNotIn("Intent", error.message)

    def test_launch_needs_an_injected_event(self):
        ok = b"  bash arg: -p\nEvents injected: 1\n## Network stats: elapsed time=12ms\n"
        self.assertIsNone(self.parse("launch", ok, package="com.example.app"))
        for text in (b"** No activities found to run, monkey aborted.\n", b""):
            self.assertBad("launch", text, 422, "launch_failed", package="com.example.app")

    def test_unicode_type_checks_the_ime_and_the_broadcast(self):
        plan = actions.build_plan(IME, "type", {"text": "héllo"})
        good_ime, good_cast = actions.UNICODE_IME.encode() + b"\n", b"Broadcasting: Intent { ... }\nBroadcast completed: result=0\n"
        self.assertIsNone(actions.parse_output(plan, [good_ime, good_cast]))
        for outputs, status, code in (
            ([b"com.android.inputmethod.latin/.LatinIME\n", good_cast], 409, "unicode_ime_inactive"),
            ([b"null\n", good_cast], 409, "unicode_ime_inactive"),
            ([good_ime, b"Broadcasting: Intent { ... }\n"], 502, "action_failed"),
        ):
            with self.assertRaises(PoolError) as caught:
                actions.parse_output(plan, outputs)
            self.assertEqual((caught.exception.status, caught.exception.code), (status, code))

    def test_missing_step_output_refused(self):
        plan = actions.build_plan(DEVICE, "ui_dump", {})
        with self.assertRaises(PoolError):
            actions.parse_output(plan, [b"x"])

    def test_oversize_output_refused(self):
        plan = actions.build_plan(DEVICE, "tap", {"x": 1, "y": 1})
        with self.assertRaises(PoolError) as caught:
            actions.parse_output(plan, [b"x" * (plan.max_output_bytes + 1)])
        self.assertEqual(caught.exception.code, "output_too_large")


class SessionDocumentTests(unittest.TestCase):
    SCREEN = {"width": 720, "height": 1280, "dpi": 320}

    def document(self, container=None, **overrides):
        args = dict(expires_at=1_800_000_000, advertise_host="100.64.0.1", screen=self.SCREEN)
        args.update(overrides)
        container = container or PhoneContainer("s1", "cid-phone", "cid-view", 42000, "Ctrl1234", "View5678")
        return phone_session.phone_session_document(container, **args)

    def test_direct_document_shape(self):
        doc = self.document()
        self.assertEqual(set(doc), {"kind", "session_id", "vnc_url", "vnc_view_url", "expires_at", "screen",
                                    "actions_url", "actions"})
        self.assertEqual(doc["kind"], "phone")
        self.assertEqual(doc["vnc_url"],
                         "http://100.64.0.1:42000/vnc.html#autoconnect=1&resize=scale&view_only=0&password=Ctrl1234")
        self.assertEqual(doc["vnc_view_url"],
                         "http://100.64.0.1:42000/vnc.html#autoconnect=1&resize=scale&view_only=1&password=View5678")
        self.assertNotIn("Ctrl1234", doc["vnc_view_url"])
        self.assertEqual(doc["expires_at"], "2027-01-15T08:00:00Z")
        self.assertEqual(doc["actions_url"], "/sessions/s1/phone")
        self.assertEqual(doc["actions"], sorted(actions.ACTIONS))
        self.assertEqual(doc["screen"], self.SCREEN)

    def test_gateway_document_and_ipv6(self):
        cap = "c" * 43
        doc = self.document(advertise_host="fd7a::1", gateway=(7791, cap))
        prefix = f"p/s1/{cap}/vnc"
        self.assertEqual(doc["vnc_view_url"],
                         f"http://[fd7a::1]:7791/{prefix}/vnc.html#autoconnect=1&resize=scale&path={prefix}/websockify"
                         "&view_only=1&password=View5678")

    def test_no_adb_endpoint_is_exposed(self):
        text = repr(self.document())
        for leak in ("5555", "adb", "serial", "41000"):
            self.assertNotIn(leak, text)

    def test_refuses_bad_inputs(self):
        for container in (PhoneContainer("../x", "p", "v", 42000, "Ctrl1234", "View5678"),
                          PhoneContainer("s1", "p", "v", 42000, "same1234", "same1234"),
                          PhoneContainer("s1", "p", "v", 42000, "short", "View5678"),
                          PhoneContainer("s1", "p", "v", 0, "Ctrl1234", "View5678"),
                          PhoneContainer("s1", "p", "v", 42000)):
            with self.assertRaises(PoolError, msg=repr(container)):
                self.document(container)
        for overrides in ({"advertise_host": "evil.example"}, {"gateway": (7791, "short")}):
            with self.assertRaises(PoolError, msg=overrides):
                self.document(**overrides)


if __name__ == "__main__":
    unittest.main()
