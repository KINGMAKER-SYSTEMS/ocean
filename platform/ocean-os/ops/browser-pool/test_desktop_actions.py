"""Desktop action allow-list, the XWD-to-PNG converter, and the action path through the pool, with fakes.

No Docker and no X server: ``FakeRuntime.exec_box`` records the argv the pool
would hand to ``docker exec``, and the one ``DockerRuntime.exec_box`` test
uses a small Python script as the fake ``docker`` binary.
"""

import http.client
import json
import struct
import sys
import tempfile
import threading
import unittest
import zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import desktop_actions as desktop  # noqa: E402
import pool_service as pool  # noqa: E402
from test_pool_service import NOW, TOKEN, FakeRuntime  # noqa: E402

AUTH = {"Authorization": f"Bearer {TOKEN}"}


def xwd(width, height, pixels, order="<", pixel_order=0, bits=32, ncolors=3, name=b"Xvfb\0" + b"\0" * 55):
    """A version 7 ZPixmap XWD file. ``pixels`` maps (x, y) -> (r, g, b); the rest is black."""
    pixel = bits // 8
    bytes_per_line = width * pixel + 4  # padded, as real files may be
    header = [100 + len(name), 7, 2, 24, width, height, 0, pixel_order, 32, pixel_order, 32, bits,
              bytes_per_line, 4, 0xFF0000, 0xFF00, 0xFF, 8, 256, ncolors, width, height, 0, 0, 0]
    body = bytearray(bytes_per_line * height)
    for (x, y), (r, g, b) in pixels.items():
        at = y * bytes_per_line + x * pixel
        stored = [b, g, r, 0][:pixel] if pixel_order == 0 else ([0, r, g, b] if pixel == 4 else [r, g, b])
        body[at:at + pixel] = bytes(stored)
    return struct.pack(order + "25I", *header) + name + b"\0" * (12 * ncolors) + bytes(body)


def png_pixels(png):
    """Decode an 8-bit RGB, filter-0 PNG back to (width, height, {(x, y): (r, g, b)})."""
    assert png.startswith(b"\x89PNG\r\n\x1a\n")
    at, chunks = 8, {}
    while at < len(png):
        length, kind = struct.unpack_from(">I4s", png, at)
        body = png[at + 8:at + 8 + length]
        assert struct.unpack_from(">I", png, at + 8 + length)[0] == zlib.crc32(kind + body)
        chunks[kind] = chunks.get(kind, b"") + body
        at += 12 + length
    width, height, depth, colour = struct.unpack_from(">IIBB", chunks[b"IHDR"])
    assert (depth, colour) == (8, 2)
    raw = zlib.decompress(chunks[b"IDAT"])
    stride = width * 3 + 1
    assert len(raw) == stride * height and all(raw[y * stride] == 0 for y in range(height))
    return width, height, {(x, y): tuple(raw[y * stride + 1 + x * 3:y * stride + 4 + x * 3])
                           for y in range(height) for x in range(width)}


class PlanTests(unittest.TestCase):
    def assertBad(self, action, params=None, code="invalid_action"):
        with self.assertRaises(pool.PoolError) as caught:
            desktop.build_plan(action, params)
        self.assertEqual((caught.exception.status, caught.exception.code), (400, code))

    def test_exact_argv_for_every_action(self):
        plan = desktop.build_plan
        self.assertEqual(plan("move", {"x": 0, "y": 799}).steps, (("xdotool", "mousemove", "0", "799"),))
        self.assertEqual(plan("click", {"x": 10, "y": 20}).steps,
                         (("xdotool", "mousemove", "10", "20", "click", "--repeat", "1", "--delay", "60", "1"),))
        self.assertEqual(plan("click", {"x": 1279, "y": 0, "button": "right", "count": 2}).steps,
                         (("xdotool", "mousemove", "1279", "0", "click", "--repeat", "2", "--delay", "60", "3"),))
        drag = plan("drag", {"x1": 0, "y1": 0, "x2": 100, "y2": 50})
        self.assertEqual(drag.steps, (("xdotool", "mousemove", "0", "0", "mousedown", "1", "sleep", "0.15",
                                       "mousemove", "50", "25", "sleep", "0.05", "mousemove", "100", "50",
                                       "sleep", "0.15", "mouseup", "1"),))
        self.assertEqual(drag.on_failure, (("xdotool", "mouseup", "1"),))
        self.assertEqual(plan("key", {"key": "Ctrl+Shift+T"}).steps,
                         (("xdotool", "key", "--clearmodifiers", "--", "ctrl+shift+t"),))
        self.assertEqual(plan("key", {"key": "page_down"}).steps[0][-1], "Next")
        self.assertEqual(plan("scroll", {"x": 5, "y": 6, "direction": "down"}).steps,
                         (("xdotool", "mousemove", "5", "6", "click", "--repeat", "3", "--delay", "20", "5"),))
        shot = plan("screenshot")
        self.assertEqual((shot.steps, shot.output), ((("cat", desktop.SCREEN_FILE),), "xwd"))
        self.assertEqual(plan("screen_size").steps, ())
        self.assertFalse(shot.mutates)
        self.assertTrue(drag.mutates)

    def test_text_is_one_argument_whatever_it_contains(self):
        for text in ["$(reboot)", "; rm -rf / #", "`id`", "a' b\" c\\", "--file /etc/passwd", "-rf", "x\ny\tz",
                     "café 日本語 \U0001f600", "%s && true | cat"]:
            steps = desktop.build_plan("type", {"text": text}).steps
            self.assertEqual(steps, (("xdotool", "type", "--clearmodifiers", "--delay", "8", "--", text),))

    def test_text_limits(self):
        self.assertBad("type", {})
        self.assertBad("type", {"text": ""})
        self.assertBad("type", {"text": 7})
        self.assertBad("type", {"text": "x" * (desktop.MAX_TEXT_LENGTH + 1)})
        for ch in ["\x00", "\x1b", "\r", "\x7f", "\ud800"]:
            self.assertBad("type", {"text": f"a{ch}b"})
        desktop.build_plan("type", {"text": "x" * desktop.MAX_TEXT_LENGTH})

    def test_coordinates_must_be_integers_on_the_screen(self):
        for bad in [-1, 1280, True, 1.0, "5", None, [1]]:
            self.assertBad("move", {"x": bad, "y": 1})
        for bad in [-1, 800, False, 2.5, "5", None]:
            self.assertBad("click", {"x": 1, "y": bad})
        self.assertBad("drag", {"x1": 0, "y1": 0, "x2": 1280, "y2": 0})
        self.assertBad("move", {"x": 1})

    def test_buttons_counts_directions_and_amounts_come_from_fixed_sets(self):
        point = {"x": 1, "y": 1}
        for bad in ["4", "1 2", "left;id", 1, None]:
            self.assertBad("click", {**point, "button": bad})
        for bad in [0, 4, True, "2"]:
            self.assertBad("click", {**point, "count": bad})
        for bad in [None, "sideways", "down 99", 5]:
            self.assertBad("scroll", {**point, "direction": bad})
        for bad in [0, 21, True]:
            self.assertBad("scroll", {**point, "direction": "up", "amount": bad})

    def test_keys_come_from_the_table_only(self):
        for bad in ["", "ctrl+", "+a", "ctrl+ctrl+a", "a+b", "meta+a", "XF86PowerOff", "ctrl+alt+BackSpace x",
                    "a b", "a\nb", "Return", "ctrl+shift", 5, None, "a" * 65, "key --window 1 a"]:
            self.assertBad("key", {"key": bad})
        self.assertEqual(desktop.key_combo("super+alt+shift+ctrl+f12"), "super+alt+shift+ctrl+F12")

    def test_unknown_actions_and_parameters_are_refused(self):
        for bad in ["exec", "shell", "", None, 3, "click; reboot", ["click"]]:
            self.assertBad(bad, {})
        self.assertBad("click", {"x": 1, "y": 1, "window": "0x1"})
        self.assertBad("screenshot", {"path": "/etc/shadow"})
        self.assertBad("move", ["x", "y"])

    def test_every_action_has_a_parameter_table_and_a_class(self):
        self.assertEqual(set(desktop.PARAMETERS), set(desktop.ACTIONS))
        self.assertEqual(desktop.MUTATING & desktop.READ_ONLY, frozenset())

    def test_a_failed_drag_releases_the_button_and_reports_the_first_failure(self):
        ran = []

        def execute(argv, timeout, cap):
            ran.append(argv)
            raise pool.PoolError(504, "action_timeout", "the action timed out")

        with self.assertRaises(pool.PoolError) as caught:
            desktop.perform(execute, "drag", {"x1": 0, "y1": 0, "x2": 9, "y2": 9})
        self.assertEqual(caught.exception.code, "action_timeout")
        self.assertEqual(ran[-1], ("xdotool", "mouseup", "1"))
        self.assertEqual(len(ran), 2)


class XwdTests(unittest.TestCase):
    PIXELS = {(0, 0): (255, 0, 0), (2, 0): (0, 255, 0), (1, 1): (1, 2, 3), (2, 1): (250, 251, 252)}

    def expect(self, data):
        png, width, height = desktop.xwd_to_png(data)
        self.assertEqual((width, height), (3, 2))
        decoded = png_pixels(png)
        self.assertEqual(decoded[:2], (3, 2))
        for point, colour in decoded[2].items():
            self.assertEqual(colour, self.PIXELS.get(point, (0, 0, 0)), point)

    def test_little_endian_pixels_with_a_big_endian_header_as_xvfb_writes_them(self):
        self.expect(xwd(3, 2, self.PIXELS, order=">", pixel_order=0))

    def test_other_layouts(self):
        self.expect(xwd(3, 2, self.PIXELS, order="<", pixel_order=0))
        self.expect(xwd(3, 2, self.PIXELS, order=">", pixel_order=1))
        self.expect(xwd(3, 2, self.PIXELS, order=">", pixel_order=1, bits=24))
        self.expect(xwd(3, 2, self.PIXELS, order=">", pixel_order=0, bits=24, ncolors=0))

    def test_bad_files_are_refused_not_guessed(self):
        good = xwd(3, 2, self.PIXELS, order=">")
        fields = list(struct.unpack(">25I", good[:100]))

        def with_field(index, value):
            changed = list(fields)
            changed[index] = value
            return struct.pack(">25I", *changed) + good[100:]

        for bad in [b"", good[:99], good[:-1], b"\0" * len(good), with_field(1, 6), with_field(2, 1),
                    with_field(4, 0), with_field(4, 100000), with_field(11, 16), with_field(14, 0xFF),
                    with_field(0, 99), with_field(0, 1 << 30), with_field(19, 1 << 30), with_field(12, 3),
                    with_field(5, 3)]:
            with self.assertRaises(pool.PoolError) as caught:
                desktop.xwd_to_png(bad)
            self.assertEqual((caught.exception.status, caught.exception.code), (502, "bad_output"))


class ExecRuntime(FakeRuntime):
    """FakeRuntime plus ``exec_box``: records each call and answers from ``self.answer``."""

    def __init__(self):
        super().__init__()
        self.execs = []
        self.answer = lambda argv: b""

    def exec_box(self, container_id, argv, timeout_seconds, max_output_bytes):
        self.execs.append((container_id, tuple(argv), timeout_seconds, max_output_bytes))
        return self.answer(tuple(argv))


class ServiceTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.now = NOW
        self.runtime = ExecRuntime()
        self.pool = pool.PoolService(self.runtime, TOKEN, scratch.name, max_sessions=2, clock=lambda: self.now)

    def assertPoolError(self, status, code, call):
        with self.assertRaises(pool.PoolError) as caught:
            call()
        self.assertEqual((caught.exception.status, caught.exception.code), (status, code))

    def test_an_action_runs_in_the_sessions_own_box_only(self):
        self.pool.acquire("alpha")
        self.pool.acquire("beta")
        self.assertIsNone(self.pool.desktop_action("beta", "click", {"x": 3, "y": 4}))
        self.assertEqual(self.runtime.execs, [
            ("cid-beta", ("xdotool", "mousemove", "3", "4", "click", "--repeat", "1", "--delay", "60", "1"),
             desktop.INPUT_TIMEOUT, desktop.SMALL_OUTPUT_BYTES)])

    def test_screenshot_returns_png_bytes_and_screen_size_runs_nothing(self):
        self.pool.acquire("alpha")
        self.runtime.answer = lambda argv: xwd(4, 3, {(1, 1): (9, 8, 7)}, order=">")
        png = self.pool.desktop_action("alpha", "screenshot")
        self.assertEqual(png_pixels(png)[2][(1, 1)], (9, 8, 7))
        self.assertEqual(self.runtime.execs[0][1:], (("cat", desktop.SCREEN_FILE), desktop.CAPTURE_TIMEOUT,
                                                     desktop.SCREENSHOT_MAX_BYTES))
        self.assertEqual(self.pool.desktop_action("alpha", "screen_size"), {"width": 1280, "height": 800})
        self.assertEqual(len(self.runtime.execs), 1)

    def test_bad_requests_and_missing_leases_never_reach_the_box(self):
        self.pool.acquire("alpha")
        self.assertPoolError(400, "invalid_action", lambda: self.pool.desktop_action("alpha", "exec", {"cmd": "id"}))
        self.assertPoolError(400, "invalid_action", lambda: self.pool.desktop_action("alpha", "move", {"x": -1, "y": 0}))
        self.assertPoolError(404, "not_found", lambda: self.pool.desktop_action("ghost", "move", {"x": 1, "y": 1}))
        self.assertPoolError(400, "invalid_session", lambda: self.pool.desktop_action("../alpha", "screenshot"))
        self.now += self.pool.ttl_seconds
        self.assertPoolError(404, "not_found", lambda: self.pool.desktop_action("alpha", "move", {"x": 1, "y": 1}))
        self.assertEqual(self.runtime.execs, [])

    def test_actions_are_refused_while_isolation_is_failing_or_the_pool_drains(self):
        self.pool.acquire("alpha")
        self.pool.configure_isolation(["192.168.5.2:1"])
        self.assertPoolError(503, "isolation_failed", lambda: self.pool.desktop_action("alpha", "screenshot"))
        self.runtime.leaks = {"192.168.5.2:1"}
        self.pool.check_isolation()
        self.assertPoolError(503, "isolation_failed",
                             lambda: self.pool.desktop_action("alpha", "click", {"x": 1, "y": 1}))
        self.runtime.leaks = set()
        self.pool.check_isolation()
        self.pool.desktop_action("alpha", "move", {"x": 1, "y": 1})
        self.assertEqual(len(self.runtime.execs), 1)
        self.pool._draining = True
        self.assertPoolError(503, "draining", lambda: self.pool.desktop_action("alpha", "screenshot"))
        self.assertEqual(len(self.runtime.execs), 1)

    def test_runtime_failures_pass_through_and_unknown_ones_fail_closed(self):
        self.pool.acquire("alpha")

        def refuse(argv):
            raise pool.PoolError(504, "action_timeout", "the action timed out")

        self.runtime.answer = refuse
        self.assertPoolError(504, "action_timeout", lambda: self.pool.desktop_action("alpha", "key", {"key": "enter"}))

        def crash(argv):
            raise RuntimeError("boom")

        self.runtime.answer = crash
        self.assertPoolError(503, "runtime_unavailable",
                             lambda: self.pool.desktop_action("alpha", "key", {"key": "enter"}))

    def test_one_action_at_a_time_per_box(self):
        self.pool.acquire("alpha")
        inside, release, order = threading.Event(), threading.Event(), []

        def slow(argv):
            order.append(("start", argv[-1]))
            if argv[-1] == "a":
                inside.set()
                release.wait(5)
            order.append(("end", argv[-1]))
            return b""

        self.runtime.answer = slow
        first = threading.Thread(target=self.pool.desktop_action, args=("alpha", "key", {"key": "a"}))
        first.start()
        self.assertTrue(inside.wait(5))
        second = threading.Thread(target=self.pool.desktop_action, args=("alpha", "key", {"key": "b"}))
        second.start()
        second.join(0.2)
        self.assertTrue(second.is_alive(), "the second action waits for the first")
        release.set()
        first.join(5)
        second.join(5)
        self.assertEqual(order, [("start", "a"), ("end", "a"), ("start", "b"), ("end", "b")])

    def test_an_action_stops_when_its_lease_ends_under_it(self):
        self.pool.acquire("alpha")
        lease = self.pool.lease("alpha")
        outcome = []

        def act():
            try:
                outcome.append(self.pool.desktop_action("alpha", "key", {"key": "a"}))
            except pool.PoolError as exc:
                outcome.append((exc.status, exc.code))

        with lease.actions:
            waiter = threading.Thread(target=act)
            waiter.start()
            waiter.join(0.2)
            self.pool.release("alpha")
        waiter.join(5)
        self.assertEqual(outcome, [(404, "not_found")])
        self.assertEqual(self.runtime.execs, [])

    def test_an_action_that_waited_is_refused_when_isolation_failed_meanwhile(self):
        self.pool.acquire("alpha")
        lease = self.pool.lease("alpha")
        outcome = []

        def act():
            try:
                outcome.append(self.pool.desktop_action("alpha", "key", {"key": "a"}))
            except pool.PoolError as exc:
                outcome.append((exc.status, exc.code))

        with lease.actions:
            waiter = threading.Thread(target=act)
            waiter.start()
            waiter.join(0.2)
            self.pool.configure_isolation(["192.168.5.2:1"])  # not proven yet: failing
        waiter.join(5)
        self.assertEqual(outcome, [(503, "isolation_failed")])
        self.assertEqual(self.runtime.execs, [])


class HTTPTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.runtime = ExecRuntime()
        self.pool = pool.PoolService(self.runtime, TOKEN, scratch.name, max_sessions=2, clock=lambda: NOW)
        self.server = pool.PoolHTTPServer(("127.0.0.1", 0), self.pool, log_requests=False)
        threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.pool.acquire("alpha")

    def call(self, method, path, body=None, headers=AUTH):
        connection = http.client.HTTPConnection("127.0.0.1", self.server.server_address[1], timeout=10)
        self.addCleanup(connection.close)
        payload = body if isinstance(body, (bytes, type(None))) else json.dumps(body).encode("utf-8")
        connection.request(method, path, body=payload, headers=dict(headers))
        response = connection.getresponse()
        return response, response.read()

    def test_an_action_answers_with_a_result_object(self):
        response, raw = self.call("POST", "/sessions/alpha/desktop", {"action": "type", "text": "$(id); `id`"})
        self.assertEqual((response.status, json.loads(raw)), (200, {"result": None}))
        self.assertEqual(self.runtime.execs[0][1][-1], "$(id); `id`")
        response, raw = self.call("POST", "/sessions/alpha/desktop", {"action": "screen_size"})
        self.assertEqual(json.loads(raw), {"result": {"width": 1280, "height": 800}})

    def test_a_screenshot_answers_with_a_png(self):
        self.runtime.answer = lambda argv: xwd(2, 2, {(0, 0): (5, 6, 7)}, order=">")
        response, raw = self.call("POST", "/sessions/alpha/desktop", {"action": "screenshot"})
        self.assertEqual((response.status, response.getheader("Content-Type")), (200, "image/png"))
        self.assertEqual(response.getheader("Cache-Control"), "no-store")
        self.assertEqual(png_pixels(raw)[2][(0, 0)], (5, 6, 7))

    def test_token_method_body_and_session_are_checked_first(self):
        body = {"action": "move", "x": 1, "y": 1}
        for headers in ({}, {"Authorization": "Bearer wrong-token-0123456789"}):
            self.assertEqual(self.call("POST", "/sessions/alpha/desktop", body, headers)[0].status, 401)
        response, _ = self.call("GET", "/sessions/alpha/desktop")
        self.assertEqual((response.status, response.getheader("Allow")), (405, "POST"))
        for bad, code in [(b"not json", "invalid_json"), (b"[1]", "invalid_json"), ({}, "invalid_action"),
                          ({"action": "bash", "cmd": "id"}, "invalid_action"),
                          ({"action": "click", "x": 1, "y": 1, "extra": 1}, "invalid_action")]:
            response, raw = self.call("POST", "/sessions/alpha/desktop", bad)
            self.assertEqual((response.status, json.loads(raw)["error"]), (400, code), bad)
        response, raw = self.call("POST", "/sessions/ghost/desktop", body)
        self.assertEqual((response.status, json.loads(raw)["error"]), (404, "not_found"))
        response, raw = self.call("POST", "/sessions/a%20b/desktop", body)
        self.assertEqual(response.status, 400)
        self.assertEqual(self.runtime.execs, [])


FAKE_DOCKER = r"""
import json, sys, time
args = sys.argv[1:]
mode = args[-1]
if mode == "echo":
    sys.stdout.write(json.dumps(args))
elif mode == "big":
    sys.stdout.write("x" * 5000)
elif mode == "fail":
    sys.stderr.write("secret box text")
    sys.exit(3)
elif mode == "timeout":
    sys.exit(124)
elif mode == "hang":
    time.sleep(30)
"""


class ExecBoxTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        script = Path(scratch.name) / "docker.py"
        script.write_text(FAKE_DOCKER, encoding="utf-8")
        self.runtime = pool.DockerRuntime((sys.executable, str(script), "--context", "x"))

    def assertPoolError(self, status, code, call):
        with self.assertRaises(pool.PoolError) as caught:
            call()
        self.assertEqual((caught.exception.status, caught.exception.code), (status, code))
        return caught.exception

    def test_argv_reaches_docker_exec_unchanged_and_bounded_by_timeout(self):
        out = self.runtime.exec_box("cid", ("xdotool", "type", "--", "$(id) ; 'x'", "echo"), 7.9, 4096)
        self.assertEqual(json.loads(out), ["--context", "x", "exec", "cid", "timeout", "--kill-after=2", "7",
                                           "xdotool", "type", "--", "$(id) ; 'x'", "echo"])

    def test_output_cap_failure_and_timeout(self):
        self.assertPoolError(502, "output_too_large", lambda: self.runtime.exec_box("cid", ("big",), 5, 100))
        error = self.assertPoolError(502, "action_failed", lambda: self.runtime.exec_box("cid", ("fail",), 5, 100))
        self.assertNotIn("secret", error.message)
        self.assertPoolError(504, "action_timeout", lambda: self.runtime.exec_box("cid", ("timeout",), 5, 100))

    def test_a_hung_docker_is_killed_by_the_host_timer(self):
        original = pool.EXEC_HOST_GRACE_SECONDS
        pool.EXEC_HOST_GRACE_SECONDS = 0.1
        self.addCleanup(setattr, pool, "EXEC_HOST_GRACE_SECONDS", original)
        self.assertPoolError(504, "action_timeout", lambda: self.runtime.exec_box("cid", ("hang",), 0.2, 100))

    def test_missing_docker_binary_is_runtime_unavailable(self):
        runtime = pool.DockerRuntime(("/nonexistent/docker-binary",))
        self.assertPoolError(503, "runtime_unavailable", lambda: runtime.exec_box("cid", ("true",), 5, 100))


if __name__ == "__main__":
    unittest.main()
