#!/usr/bin/env python3
"""Wire-level tests and measurements for deskd. Standard library only.

Default run is HEADLESS: the fixture window is fully transparent and
click-through (it exists only for its accessibility tree), the overlay is
never shown, nothing is spoken, and no input event is posted. This machine is
shared with a person; nothing here may appear on screen or take focus.

--visible adds ONE short on-screen batch (a few seconds) for what needs real
event delivery: a small non-activating fixture panel parked bottom-left that
never takes focus, pointer events only (no keystrokes: they would go to the
person's frontmost app), the overlay exclusion check, and foreign-event trace.
It starts only after 10 s without real user input, aborts the moment real
input appears, returns the pointer and closes everything.

--visible-review adds the on-screen review-card checks (N1/N2): Return and
Escape are posted only while a card is open with its swallowing key tap.

usage: deskd_test.py --bin DIR [--visible] [--visible-review] [--bench] [--results PATH] [--audible]
"""
import argparse
import json
import math
import os
import shutil
import signal
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time
import wave

ARGS = None
WORK = None


class DeskdError(Exception):
    def __init__(self, code, message):
        super().__init__(f"{code}: {message}")
        self.code = code
        self.message = message


class Deskd:
    def __init__(self, binary, extra=()):
        self.proc = subprocess.Popen([binary, *extra], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     stderr=open(os.path.join(WORK, "deskd.stderr"), "ab"), bufsize=0)
        self.cv = threading.Condition()
        self.responses = {}
        self.events = []
        self.next_id = 1
        self.raw_lines = 0
        threading.Thread(target=self._reader, daemon=True).start()

    def _reader(self):
        for line in self.proc.stdout:
            try:
                msg = json.loads(line)
            except ValueError:
                print("NON-JSON ON STDOUT:", line, file=sys.stderr)
                continue
            with self.cv:
                self.raw_lines += 1
                if "event" in msg:
                    msg["_rx"] = time.time()
                    self.events.append(msg)
                else:
                    self.responses[msg.get("id")] = msg
                self.cv.notify_all()

    def send_raw(self, text):
        self.proc.stdin.write((text + "\n").encode())

    def send(self, method, params=None):
        with self.cv:
            rid = self.next_id
            self.next_id += 1
        req = {"id": rid, "method": method}
        if params is not None:
            req["params"] = params
        self.proc.stdin.write((json.dumps(req) + "\n").encode())
        return rid

    def call(self, method, params=None, timeout=20):
        return self.result(self.send(method, params), method, timeout)

    def result(self, rid, method="request", timeout=20):
        deadline = time.time() + timeout
        with self.cv:
            while rid not in self.responses:
                left = deadline - time.time()
                if left <= 0:
                    raise TimeoutError(f"{method} timed out")
                self.cv.wait(left)
            msg = self.responses.pop(rid)
        if "error" in msg:
            raise DeskdError(msg["error"]["code"], msg["error"]["message"])
        return msg["result"]

    def mark(self):
        with self.cv:
            return len(self.events)

    def wait_event(self, name, since=0, timeout=5, pred=None):
        deadline = time.time() + timeout
        with self.cv:
            while True:
                for e in self.events[since:]:
                    if e["event"] == name and (pred is None or pred(e)):
                        return e
                left = deadline - time.time()
                if left <= 0:
                    return None
                self.cv.wait(left)

    def events_since(self, since, name=None):
        with self.cv:
            return [e for e in self.events[since:] if name is None or e["event"] == name]

    def close(self, timeout=5):
        try:
            self.proc.stdin.close()
        except OSError:
            pass
        try:
            return self.proc.wait(timeout)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            return None


class Fixture:
    def __init__(self, binary, hidden=True):
        self.log = os.path.join(WORK, f"fixture-{int(time.time()*1000)}.jsonl")
        self.proc = subprocess.Popen([binary, "--log", self.log] + (["--hidden"] if hidden else []),
                                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.ready = None
        deadline = time.time() + 15
        while time.time() < deadline:
            for e in self.entries():
                if e["kind"] == "ready":
                    self.ready = e
                    break
            if self.ready:
                break
            time.sleep(0.1)
        if not self.ready:
            self.quit()
            raise RuntimeError("fixture did not start")
        self.pid = self.ready["pid"]
        self.c = self.ready["controls"]

    def entries(self, since_ts=0.0):
        try:
            with open(self.log) as f:
                out = []
                for line in f:
                    try:
                        e = json.loads(line)
                    except ValueError:
                        continue
                    if e.get("ts", 0) >= since_ts:
                        out.append(e)
                return out
        except FileNotFoundError:
            return []

    def wait(self, pred, since_ts, timeout=3.0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            for e in self.entries(since_ts):
                if pred(e):
                    return e
            time.sleep(0.01)
        return None

    def center(self, name):
        x, y, w, h = self.c[name]
        return x + w / 2, y + h / 2

    def quit(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(5)
            except subprocess.TimeoutExpired:
                self.proc.kill()


def owner_at(d, x, y):
    return d.call("window_at", {"x": x, "y": y})["pid"]


def safe_click(d, owner_pid, x, y, *extra):
    """Untagged click from another process, only if the expected window is on top."""
    got = owner_at(d, x, y)
    if got != owner_pid:
        raise RuntimeError(f"refusing foreign click at ({x:.0f},{y:.0f}): window owner {got}, expected {owner_pid}")
    return testpost(*extra, "click", x, y)


def testpost(*args):
    out = subprocess.run([os.path.join(ARGS.bin, "deskd-testpost"), *map(str, args)], capture_output=True, text=True, timeout=10)
    if out.returncode != 0:
        raise RuntimeError(f"testpost {args} failed: {out.stderr}")
    return json.loads(out.stdout.strip().splitlines()[-1])


def testpost_async(*args):
    return subprocess.Popen([os.path.join(ARGS.bin, "deskd-testpost"), *map(str, args)], stdout=subprocess.PIPE, text=True)


# ---------------------------------------------------------------- harness

RESULTS = []
MEASURE = {}
FAILS = 0


def check(cond, what):
    global FAILS
    if cond:
        print(f"  ok   {what}")
    else:
        FAILS += 1
        print(f"  FAIL {what}")
    return cond


def expect_error(code, fn, what):
    try:
        r = fn()
    except DeskdError as e:
        return check(e.code == code, f"{what} -> {code} (got {e.code})")
    return check(False, f"{what} -> {code} (got result {r})")


def wait_idle(d, extra=150, timeout=30):
    """Wait until the user has been idle for longer than the guard window."""
    g = d.call("hello")["guard_ms"]
    deadline = time.time() + timeout
    while time.time() < deadline:
        s = d.call("state")
        if s["idle_ms"] > g + extra:
            return True
        time.sleep(max(0.05, (g + extra - s["idle_ms"]) / 1000))
    raise RuntimeError("user stayed active")


def med(xs):
    return round(statistics.median(xs), 1) if xs else None


def spread(xs):
    if not xs:
        return "n/a"
    s = sorted(xs)
    return f"median {med(xs)} (min {round(s[0],1)}, max {round(s[-1],1)}, n={len(xs)})"


def timed(fn):
    t = time.perf_counter()
    r = fn()
    return (time.perf_counter() - t) * 1000, r


# ================================================================ HEADLESS

def h_session(d, fx):
    h = d.call("hello")
    check(h["version"] and h["pid"] > 0, "hello has version and pid")
    check(set(h["permissions"]) == {"screen", "accessibility", "post_events", "listen_events", "microphone", "speech"}, "hello permissions keys")
    check(h["permissions"]["microphone"] in ("granted", "denied", "unknown"), "microphone status reported without prompting")
    check(len(h["displays"]) >= 1 and any(x["main"] for x in h["displays"]), "hello lists a main display")
    s = d.call("state")
    for k in ("idle_ms", "stopped", "stop_source", "secure_input", "speaking", "listening", "frontmost", "system_prompt"):
        check(k in s, f"state has {k}")
    sp = s["system_prompt"]
    check(sp is None or (isinstance(sp, dict) and isinstance(sp.get("owner"), str)), f"state.system_prompt is null or {{owner}} ({sp})")
    check(d.call("configure", {"guard_ms": 10})["guard_ms"] == 250, "guard_ms clamps up to 250")
    check(d.call("configure", {"guard_ms": 99999})["guard_ms"] == 5000, "guard_ms clamps down to 5000")
    check(d.call("configure", {"guard_ms": 700})["guard_ms"] == 700, "guard_ms restored to 700")
    expect_error("bad_request", lambda: d.call("no_such_method"), "unknown method")
    expect_error("bad_request", lambda: d.call("click", {"x": "a", "y": 1}), "wrong param type")
    expect_error("bad_request", lambda: d.call("click", {"y": 1}), "missing x")
    expect_error("bad_request", lambda: d.call("click", {"x": -50000, "y": 1}), "point off every display")
    expect_error("bad_request", lambda: d.call("click", {"x": 1, "y": 1, "count": 4}), "click count over 3")
    expect_error("bad_request", lambda: d.call("type", {"text": "x" * 2001}), "type over 2000 chars")
    expect_error("bad_request", lambda: d.call("type", {"text": "x" * 1500, "interval_ms": 10}), "type longer than ~9.5 s")
    expect_error("bad_request", lambda: d.call("drag", {"from": [10, 10], "to": [20, 20], "duration_ms": 6000}), "drag over 5 s")
    expect_error("bad_request", lambda: d.call("move", {"x": 10, "y": 10, "duration_ms": 5001}), "move over 5 s")
    expect_error("bad_request", lambda: d.call("key", {"combo": "cmd+hyper+x"}), "unknown modifier")
    expect_error("bad_request", lambda: d.call("key", {"combo": "cmd+"}) if False else d.call("key", {"combo": "nosuchkey"}), "unknown key")
    expect_error("bad_request", lambda: d.call("capture", {"quality": 2}), "capture quality out of range")
    expect_error("bad_request", lambda: d.call("overlay.review", {"title": "x", "timeout_ms": 10}), "review timeout too short (nothing shown)")
    n = d.raw_lines
    d.send_raw("this is not json")
    d.send_raw('{"id": true, "method": "hello"}')
    d.send_raw('{"id": 5, "method": "hello", "params": [1]}')
    time.sleep(0.3)
    check(d.raw_lines >= n + 3, "malformed lines answered with errors, helper alive")
    # Stop latch over the API: everything acting is refused before any post.
    n = d.mark()
    d.call("stop", {"reason": "test"})
    e = d.wait_event("stopped", n)
    check(e is not None and e["source"] == "api" and e.get("reason") == "test", "stop emits stopped {source: api}")
    expect_error("stopped", lambda: d.call("click", {"x": 5, "y": 5, "expect_pid": fx.pid}), "click while stopped")
    expect_error("stopped", lambda: d.call("type", {"text": "x", "expect_pid": fx.pid}), "type while stopped")
    expect_error("stopped", lambda: d.call("key", {"combo": "a", "expect_pid": fx.pid}), "key while stopped")
    expect_error("stopped", lambda: d.call("drag", {"from": [5, 5], "to": [9, 9], "expect_pid": fx.pid}), "drag while stopped")
    s = d.call("state")
    check(s["stopped"] and s["stop_source"] == "api", "state reports the latch and its source")
    n = d.mark()
    check(d.call("resume")["stopped"] is False, "resume clears the latch")
    check(d.wait_event("resumed", n) is not None, "resume emits resumed")


def h_target(d, fx):
    # Refused after the safety preflight and before any event is posted.
    try:
        wait_idle(d)
        d.call("click", {"x": 5, "y": 5, "expect_pid": 1})
        check(False, "expect_pid mismatch refuses to click")
    except DeskdError as e:
        check(e.code in ("target_mismatch", "user_active"), f"expect_pid mismatch refuses to click ({e.code})")
    expect_error("target_mismatch", lambda: (wait_idle(d), d.call("key", {"combo": "a", "expect_pid": 1}))[1], "key refused unless the expected app is frontmost")


def h_ax(d, fx):
    snap = d.call("ax_snapshot", {"pid": fx.pid})
    btn = [e for e in snap["elements"] if e.get("role") == "AXButton" and e.get("title") == "Alpha"]
    fld = [e for e in snap["elements"] if e.get("role") == "AXTextField"]
    check(btn and fld, f"ax_snapshot of the hidden fixture finds Alpha and the field ({len(snap['elements'])} nodes)")
    check(snap["window"] and snap["app"]["pid"] == fx.pid, "snapshot carries app and window")
    if btn:
        t0 = time.time()
        wait_idle(d)
        r = d.call("ax_press", {"id": btn[0]["id"]})
        check(r["ok"] and fx.wait(lambda e: e["kind"] == "click" and e["control"] == "alpha", t0) is not None, "ax_press presses Alpha with no pointer or key event")
    if fld:
        wait_idle(d)
        d.call("ax_set_value", {"id": fld[0]["id"], "value": "set by ax"})
        s2 = d.call("ax_snapshot", {"pid": fx.pid})
        f2 = [e for e in s2["elements"] if e.get("role") == "AXTextField"]
        check(f2 and f2[0].get("value") == "set by ax", "ax_set_value sets the field")
        expect_error("not_found", lambda: d.call("ax_press", {"id": btn[0]["id"]}), "element id from an older snapshot is rejected")
    check("system_prompt" in snap, "ax_snapshot reports system_prompt (null or {owner})")
    s = d.call("ax_snapshot", {"pid": fx.pid, "max_nodes": 3})
    check(s["truncated"] and len(s["elements"]) == 3, "max_nodes honoured, truncated reported")
    s = d.call("ax_snapshot", {"pid": fx.pid, "interactive_only": True})
    check(not [e for e in s["elements"] if e.get("role") == "AXStaticText" and e["parent"] is not None], "interactive_only drops static text")
    apps = d.call("apps")
    check(isinstance(apps, list) and any(a["bundle_id"] == "com.apple.finder" for a in apps), "apps answers a bare array of running apps (PROTOCOL.md)")
    expect_error("not_found", lambda: (wait_idle(d), d.call("open", {"app": "No Such App 12345"}))[1], "open {app} with an unknown name -> not_found")
    expect_error("bad_request", lambda: d.call("open", {}), "open with nothing to open -> bad_request")
    expect_error("not_permitted", lambda: (wait_idle(d), d.call("open", {"url": "file:///etc/hosts"}))[1], "open refuses file: urls")
    cmdfile = os.path.join(WORK, "x.command")
    open(cmdfile, "w").write("#!/bin/sh\necho no\n")
    expect_error("not_permitted", lambda: (wait_idle(d), d.call("open", {"path": cmdfile}))[1], "open refuses .command files")
    h_open_refusals(d)
    expect_error("not_found", lambda: d.call("activate", {"pid": 999999}), "activate unknown pid")


def h_open_refusals(d):
    """N3: every case here must be refused BEFORE anything is opened. The
    objects are inert (an app bundle with no executable, a location file
    pointing at about:blank) so a regression shows an error, not code."""
    fake = os.path.join(WORK, "Fake.app")
    os.makedirs(os.path.join(fake, "Contents"), exist_ok=True)
    open(os.path.join(fake, "Contents", "Info.plist"), "w").write(
        '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>'
        '<key>CFBundleIdentifier</key><string>test.deskd.fake</string>'
        '<key>CFBundlePackageType</key><string>APPL</string></dict></plist>')
    expect_error("not_permitted", lambda: d.call("open", {"path": fake}), "open refuses an .app outside the application folders")
    expect_error("not_permitted", lambda: d.call("open", {"path": fake + "/"}), "open refuses it with a trailing slash")
    expect_error("not_permitted", lambda: d.call("open", {"path": os.path.join(WORK, "Contents", "..", "Fake.app")}), "open refuses it through ..")
    link = os.path.join(WORK, "Innocent.txt")
    try:
        os.symlink(os.path.join(WORK, "x.command"), link)
    except FileExistsError:
        pass
    expect_error("not_permitted", lambda: d.call("open", {"path": link}), "open refuses a .txt symlink to a .command")
    for ext, body in (("webloc", '<?xml version="1.0"?><plist version="1.0"><dict><key>URL</key><string>about:blank</string></dict></plist>'),
                      ("inetloc", '<?xml version="1.0"?><plist version="1.0"><dict><key>URL</key><string>about:blank</string></dict></plist>'),
                      ("url", "[InternetShortcut]\nURL=about:blank\n"),
                      ("fileloc", '<?xml version="1.0"?><plist version="1.0"><dict><key>URL</key><string>file:///</string></dict></plist>'),
                      ("shortcut", ""), ("sh", "#!/bin/sh\n"), ("scpt", ""), ("workflow", ""), ("terminal", ""), ("jar", ""),
                      ("pkg", ""), ("dmg", ""), ("tool", ""), ("applescript", ""), ("action", "")):
        f = os.path.join(WORK, f"x.{ext}")
        open(f, "w").write(body)
        expect_error("not_permitted", lambda: d.call("open", {"path": f}), f"open refuses .{ext}")
    for name in ("../Evil", "a/b", "x..y", "../TextEdit.app"):
        expect_error("not_permitted", lambda: d.call("open", {"app": name}), f"open refuses app name {name!r}")
    expect_error("not_permitted", lambda: d.call("open", {"url": "FILE:///Applications/TextEdit.app"}), "open refuses FILE: urls (any case)")


def h_ax_hang(d, fx):
    """A hung target app must not hang deskd: the snapshot is bounded and
    partial, and stop/state/the next request answer while it is stuck."""
    since = time.time()
    os.kill(fx.pid, signal.SIGUSR1)
    check(fx.wait(lambda e: e["kind"] == "hang_start", since, timeout=2) is not None, "fixture main thread is blocked (hang_start)")
    t0 = time.time()
    rid = d.send("ax_snapshot", {"pid": fx.pid, "budget_ms": 1500})
    time.sleep(0.1)
    t1 = time.time()
    st = d.call("state", timeout=1.5)
    check(isinstance(st, dict), f"state answers while a snapshot is stuck ({(time.time()-t1)*1000:.0f} ms)")
    t1 = time.time()
    d.call("stop", {"reason": "test"}, timeout=1.5)
    stop_ms = (time.time() - t1) * 1000
    check(d.call("state", timeout=1.5)["stopped"], f"stop answers and latches while a snapshot is stuck ({stop_ms:.0f} ms)")
    snap = d.result(rid, "ax_snapshot", timeout=4)
    ms = (time.time() - t0) * 1000
    check(snap["truncated"] and snap.get("timed_out") and ms < 2500,
          f"snapshot of a hung app returns truncated/timed_out in {ms:.0f} ms (budget 1500), {len(snap['elements'])} elements")
    t1 = time.time()
    apps = d.call("apps", timeout=2)
    check(isinstance(apps, list), f"the next request on the same client answers ({(time.time()-t1)*1000:.0f} ms)")
    t1 = time.time()
    s2 = d.call("ax_snapshot", {"pid": fx.pid, "budget_ms": 800}, timeout=3)
    check(s2["truncated"] and (time.time() - t1) < 1.6, f"a second snapshot while still hung is bounded too ({(time.time()-t1)*1000:.0f} ms)")
    t1 = time.time()
    try:
        d.call("ax_at", {"x": 5, "y": 5}, timeout=4)
    except DeskdError:
        pass
    check(time.time() - t1 < 3.2, "ax_at is bounded")
    d.call("resume")
    fx.wait(lambda e: e["kind"] == "hang_end", since, timeout=8)
    s3 = d.call("ax_snapshot", {"pid": fx.pid})
    check(not s3.get("timed_out") and any(e.get("title") == "Alpha" for e in s3["elements"]), "after the hang ends a snapshot is complete again")


def h_ids(d, fx):
    """Element ids belong to the client that took the snapshot."""
    sdir = os.path.join(WORK, "sock2")
    os.makedirs(sdir, mode=0o700, exist_ok=True)
    os.chmod(sdir, 0o700)
    spath = os.path.join(sdir, "d.sock")
    proc = subprocess.Popen([os.path.join(ARGS.bin, "deskd"), "--socket", spath, "--socket-only"],
                            stdout=subprocess.DEVNULL, stderr=open(os.path.join(WORK, "deskd-ids.stderr"), "ab"))
    try:
        for _ in range(100):
            if os.path.exists(spath):
                break
            time.sleep(0.05)
        socks = []
        for _ in range(2):
            c = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            c.connect(spath)
            c.settimeout(5)
            socks.append([c, b""])

        def call(c, rid, method, params):
            c[0].sendall((json.dumps({"id": rid, "method": method, "params": params}) + "\n").encode())
            deadline = time.time() + 5
            while time.time() < deadline:
                while b"\n" in c[1]:
                    line, c[1] = c[1].split(b"\n", 1)
                    m = json.loads(line)
                    if m.get("id") == rid:
                        return m
                c[1] += c[0].recv(1 << 20)
            return None

        a = call(socks[0], 1, "ax_snapshot", {"pid": fx.pid})["result"]
        fld = [e for e in a["elements"] if e.get("role") == "AXTextField"]
        call(socks[1], 1, "ax_snapshot", {"pid": fx.pid, "max_nodes": 2})
        rb = call(socks[1], 2, "ax_press", {"id": fld[0]["id"]}) if fld else None
        check(rb and rb.get("error", {}).get("code") == "not_found", "a client cannot use another client's element id")
        wait_idle(d)
        ra = call(socks[0], 2, "ax_set_value", {"id": fld[0]["id"], "value": "client A"}) if fld else None
        check(ra and "result" in ra, f"client A's ids survive client B's snapshot ({ra and ra.get('error')})")
        for c in socks:
            c[0].close()
    finally:
        proc.terminate()
        try:
            proc.wait(5)
        except subprocess.TimeoutExpired:
            proc.kill()


def h_seeing(d, fx):
    r = d.call("capture", {"max_width": 960})
    check(os.path.exists(r["path"]) and r["w"] == 960 and "fallback" not in r, "capture at max_width 960 via ScreenCaptureKit writes a file")
    check(abs(r["scale_x"] * r["w"] - 1920) < 2, "scale maps pixels back to points")
    check(oct(os.stat(r["path"]).st_mode & 0o777) == "0o600", "capture file is owner-only")
    check(oct(os.stat(os.path.dirname(r["path"])).st_mode & 0o777) == "0o700", "cache dir is 0700")
    region = [0, 1080 - 64, 64, 64]
    a = d.call("capture", {"region": region, "format": "png", "out": "b64"})
    check(a["b64"] and a["origin"] == region[:2] and a["w"] == 64 and a["change"] == 1, "region capture as b64 png; first change is 1")
    b = d.call("capture", {"region": region, "format": "png", "out": "b64"})
    check(0 <= b["change"] <= 1, f"second capture of the same region: change {b['change']}")
    w = d.call("wait_settled", {"timeout_ms": 2000, "settle_ms": 150})
    check("settled" in w and w["waited_ms"] <= 2300, f"wait_settled returns (settled={w['settled']}, {w['waited_ms']} ms)")
    check(d.call("watch", {"fps": 2, "max_width": 320})["watching"], "watch starts")
    time.sleep(0.6)
    check(d.call("state")["watching"] and not d.call("unwatch")["watching"], "unwatch stops")
    expect_error("bad_request", lambda: d.call("watch", {"fps": 30}), "watch fps over 10")


def h_audio(d, fx):
    expect_error("not_permitted", lambda: d.call("listen.start", {"engine": "pcm"}), "listen.start refuses without microphone permission")
    expect_error("not_permitted", lambda: d.call("listen.start", {"engine": "apple"}), "listen.start apple refuses without permission")
    path = os.path.join(WORK, "speechlike.wav")
    rate = 22050
    frames = []
    import random
    rnd = random.Random(7)
    def seg(sec, amp):
        for i in range(int(sec * rate)):
            v = amp * (0.6 * math.sin(2 * math.pi * 220 * i / rate) + 0.4 * (rnd.random() * 2 - 1)) if amp else rnd.random() * 0.002 - 0.001
            frames.append(int(max(-1, min(1, v)) * 32767))
    seg(0.6, 0); seg(1.0, 0.3); seg(0.9, 0); seg(0.7, 0.25); seg(0.8, 0)
    with wave.open(path, "wb") as w:
        w.setnchannels(1); w.setsampwidth(2); w.setframerate(rate)
        w.writeframes(struct.pack(f"<{len(frames)}h", *frames))
    n = d.mark()
    r = d.call("listen.inject", {"path": path})
    us = d.events_since(n, "utterance")
    check(r["utterances"] == 2 and len(us) == 2, f"inject finds 2 utterances ({r['utterances']})")
    check(len(d.events_since(n, "speech_start")) == 2 and len(d.events_since(n, "speech_end")) == 2, "speech_start/speech_end pairs")
    if us:
        with wave.open(us[0]["path"]) as w:
            check(w.getframerate() == 16000 and w.getnchannels() == 1, "utterance wav is 16 kHz mono")
        check(1000 <= us[0]["ms"] <= 2000, f"first utterance {us[0]['ms']} ms (1.0 s burst + pre/post roll)")
    if ARGS.audible:
        n = d.mark()
        d.call("speak", {"text": "Testing.", "rate": 0.5})
        d.wait_event("speak_started", n, timeout=3)
        d.call("speak_stop")
        check(d.wait_event("speak_done", n, timeout=3) is not None, "speak_done emitted")


def h_trace(d, fx):
    r = d.call("trace.start", {"moves": True})
    check(r["tracing"] and r["moves"], "trace.start")
    r = d.call("trace.stop")
    check(r["tracing"] is False and "emitted" in r, "trace.stop reports counts")


def h_socket(d, fx):
    sdir = os.path.join(WORK, "sock")
    os.makedirs(sdir, mode=0o700, exist_ok=True)
    os.chmod(sdir, 0o700)
    spath = os.path.join(sdir, "deskd.sock")
    proc = subprocess.Popen([os.path.join(ARGS.bin, "deskd"), "--socket", spath, "--socket-only"],
                            stdout=subprocess.PIPE, stderr=open(os.path.join(WORK, "deskd-socket.stderr"), "ab"))
    try:
        for _ in range(100):
            if os.path.exists(spath):
                break
            time.sleep(0.05)
        check(oct(os.stat(spath).st_mode & 0o777) == "0o600", "socket is mode 0600")
        clients = []
        for _ in range(2):
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.connect(spath)
            s.settimeout(3)
            clients.append([s, b""])

        def readmsg(c, pred):
            deadline = time.time() + 3
            while time.time() < deadline:
                while b"\n" in c[1]:
                    line, c[1] = c[1].split(b"\n", 1)
                    m = json.loads(line)
                    if pred(m):
                        return m
                try:
                    c[1] += c[0].recv(65536)
                except socket.timeout:
                    break
            return None

        clients[0][0].sendall(b'{"id":1,"method":"hello"}\n')
        h = readmsg(clients[0], lambda m: m.get("id") == 1)
        check(h and h["result"]["version"], "hello over the socket")
        clients[1][0].sendall(b'{"id":"x","method":"stop"}\n')
        e0 = readmsg(clients[0], lambda m: m.get("event") == "stopped")
        e1 = readmsg(clients[1], lambda m: m.get("event") == "stopped")
        check(e0 is not None and e1 is not None, "every socket client sees the stopped event")
        clients[0][0].sendall(b'{"id":2,"method":"resume"}\n')
        check(readmsg(clients[0], lambda m: m.get("id") == 2) is not None, "resume over the socket")
        for c in clients:
            c[0].close()
    finally:
        proc.terminate()
        try:
            rc = proc.wait(5)
        except subprocess.TimeoutExpired:
            proc.kill()
            rc = None
    check(rc == 0 and not os.path.exists(spath), "SIGTERM exits 0 and removes the socket")
    bad = os.path.join(WORK, "loose")
    os.makedirs(bad, exist_ok=True)
    os.chmod(bad, 0o755)
    rc = subprocess.run([os.path.join(ARGS.bin, "deskd"), "--socket", os.path.join(bad, "s.sock"), "--socket-only"],
                        capture_output=True, timeout=10).returncode
    check(rc != 0, "refuses a socket directory that is not 0700")


def h_eof(d, fx):
    e = Deskd(os.path.join(ARGS.bin, "deskd"))
    e.call("hello")
    t0 = time.time()
    rc = e.close(5)
    check(rc == 0 and time.time() - t0 < 3, f"EOF on stdin exits 0 in {time.time()-t0:.2f}s")


def h_bench(d, fx, n=12):
    out = {}
    for label, mw in (("full", None), ("1280", 1280), ("960", 960)):
        xs, internal = [], []
        for _ in range(n):
            p = {"format": "jpeg", "quality": 0.7, "out": "path"}
            if mw:
                p["max_width"] = mw
            ms, r = timed(lambda: d.call("capture", p))
            xs.append(ms)
            internal.append(r["ms"]["total"])
        out[f"capture_{label}"] = (xs, internal, r["w"], r["h"], r["bytes"])
    xs, nodes = [], []
    for _ in range(n):
        ms, r = timed(lambda: d.call("ax_snapshot", {"pid": fx.pid}))
        xs.append(ms)
        nodes.append(len(r["elements"]))
    out["ax_fixture"] = (xs, nodes)
    finder = [a for a in d.call("apps")["apps"] if a["bundle_id"] == "com.apple.finder"]
    if finder:
        fp = finder[0]["pid"]
        scope = "focused_window"
        try:
            d.call("ax_snapshot", {"pid": fp, "scope": scope})
        except DeskdError:
            scope = "frontmost_app"
        for key, extra in (("ax_finder", {}), ("ax_finder_2000", {"max_nodes": 2000})):
            xs, nodes, trunc = [], [], []
            for _ in range(n):
                ms, r = timed(lambda: d.call("ax_snapshot", {"pid": fp, "scope": scope, **extra}))
                xs.append(ms)
                nodes.append(len(r["elements"]))
                trunc.append(r["truncated"])
            out[key] = (xs, nodes, scope, any(trunc))
    xs = []
    for _ in range(n):
        m = d.mark()
        t = time.time()
        d.call("stop")
        e = d.wait_event("stopped", m)
        xs.append((e["_rx"] - t) * 1000)
        d.call("resume")
    out["stop_api"] = xs
    return out


# ================================================================ VISIBLE

class UserPresent(Exception):
    pass


class Visible:
    """One short on-screen batch. Aborts at the first sign of the person."""

    def __init__(self, d):
        self.d = d
        self.ours = set()
        self.mark = 0

    def guard(self):
        for e in self.d.events_since(self.mark, "input"):
            if e["source_pid"] not in self.ours:
                raise UserPresent(f"real input seen ({e['kind']}, source pid {e['source_pid']})")

    def post(self, *args):
        r = testpost(*args)
        self.ours.add(r["pid"])
        time.sleep(0.05)
        self.guard()
        return r

    def click_foreign(self, owner_pid, x, y, *extra):
        got = owner_at(self.d, x, y)
        if got != owner_pid:
            raise RuntimeError(f"refusing foreign click at ({x:.0f},{y:.0f}): owner {got}, expected {owner_pid}")
        return self.post(*extra, "click", x, y)

    def call(self, method, params=None, **kw):
        self.guard()
        try:
            r = self.d.call(method, params, **kw)
        except DeskdError as e:
            if e.code == "user_active":
                self.guard()
            raise
        self.guard()
        return r


def wait_quiet(d, quiet_ms=10_000, timeout=300):
    deadline = time.time() + timeout
    while time.time() < deadline:
        s = d.call("state")
        if s["idle_ms"] >= quiet_ms:
            return True
        time.sleep(min(5, (quiet_ms - s["idle_ms"]) / 1000 + 0.2))
    return False


def visible_batch(d, n=10):
    """Returns (measurements, ran) ."""
    m = {}
    if not wait_quiet(d):
        print("  skipped: the person was active for the whole wait")
        return m, False
    pointer0 = d.call("state")["pointer"]
    v = Visible(d)
    d.call("trace.start", {"moves": True})
    v.mark = d.mark()
    fx = None
    t_start = time.time()
    try:
        fx = Fixture(os.path.join(ARGS.bin, "deskd-fixture"), hidden=False)
        time.sleep(0.25)
        v.guard()
        check(d.call("state")["frontmost"].get("pid") != fx.pid, "fixture panel did not take focus")
        d.call("configure", {"guard_ms": 250})
        P = {"expect_pid": fx.pid}
        # clicks: delivery and latency
        x, y = fx.center("alpha")
        rtt, s2l, p2l = [], [], []
        for _ in range(n):
            t0 = time.time()
            r = v.call("click", {"x": x, "y": y, **P})
            rtt.append((time.time() - t0) * 1000)
            e = fx.wait(lambda e: e["kind"] == "click" and e["control"] == "alpha", t0, timeout=1)
            if e:
                s2l.append((e["ts"] - t0) * 1000)
                p2l.append((e["ts"] - r["posted_ts"]) * 1000)
        check(len(s2l) == n, f"{len(s2l)}/{n} clicks reached the fixture button")
        m["click"] = (rtt, s2l, p2l)
        md = fx.wait(lambda e: e["kind"] == "mouse_down", t_start)
        check(md is not None and md["tagged"], "fixture sees deskd's events carrying the tag")
        check(d.call("state")["frontmost"].get("pid") != fx.pid, "clicking the panel did not take focus")
        # checkbox + wait_settled
        cx, cy = fx.center("check")
        settle = []
        for _ in range(4):
            t0 = time.time()
            v.call("click", {"x": cx - 45, "y": cy, **P})
            w = v.call("wait_settled", {"timeout_ms": 2000, "settle_ms": 200})
            settle.append((w["waited_ms"], w["settled"], w["frames"]))
        check(fx.wait(lambda e: e["kind"] == "toggle", t_start) is not None, "checkbox toggled")
        m["settle"] = settle
        # scroll direction
        lx, ly = fx.center("list")
        t0 = time.time()
        v.call("scroll", {"x": lx, "y": ly, "dy": 5, **P})
        check(fx.wait(lambda e: e["kind"] == "scroll" and e["offset"] > 0, t0, timeout=1) is not None, "scroll dy>0 moves content down")
        t0 = time.time()
        v.call("scroll", {"x": lx, "y": ly, "dy": -40, **P})
        check(fx.wait(lambda e: e["kind"] == "scroll" and e["offset"] <= 0.5, t0, timeout=1) is not None, "scroll dy<0 returns to top")
        # drag
        px, py, pw, ph = fx.c["pad"]
        a, b = [px + 20, py + 20], [px + pw - 20, py + ph - 20]
        t0 = time.time()
        v.call("drag", {"from": a, "to": b, "duration_ms": 200, **P})
        up = fx.wait(lambda e: e["kind"] == "pad_up", t0, timeout=1)
        down = fx.wait(lambda e: e["kind"] == "pad_down", t0, timeout=1)
        check(down and up and abs(up["at"][0] - b[0]) < 2 and abs(down["at"][1] - a[1]) < 2, "drag endpoints exact")
        at = v.call("ax_at", {"x": x, "y": y})
        check(at["elements"] and at["elements"][-1]["role"] == "AXButton" and at["app"]["pid"] == fx.pid, "ax_at returns the button and its ancestors")
        # preemption: a foreign mouse move from another process during a drag
        pre = []
        for _ in range(5):
            time.sleep(0.3)
            t0 = time.time()
            poster = testpost_async("--delay-ms", 200, "nudge")
            r = d.call("drag", {"from": a, "to": b, "duration_ms": 1500, **P})
            out = json.loads(poster.communicate(timeout=5)[0].strip())
            v.ours.add(out["pid"])
            v.guard()
            if r.get("preempted"):
                pre.append(((r["last_post_ts"] - out["posted_ts"]) * 1000, r.get("preempt_ms")))
            check(fx.wait(lambda e: e["kind"] == "pad_up", t0, timeout=1) is not None, "preempted drag released the button")
            try:
                d.call("click", {"x": x, "y": y, **P})
                check(False, "input refused inside the guard window after preemption")
            except DeskdError as e:
                check(e.code == "user_active", f"input refused inside the guard window ({e.code})")
        check(len(pre) == 5, f"{len(pre)}/5 drags preempted")
        m["preempt"] = pre
        # trace: foreign click is traced with its pid; deskd's own is not
        n0 = d.mark()
        fp = v.click_foreign(fx.pid, x, y)
        sp = v.click_foreign(fx.pid, x, y, "--tap", "session")
        time.sleep(0.3)
        ins = [e for e in d.events_since(n0, "input") if e["kind"] == "mouse_down"]
        hid = [e for e in ins if e["source_pid"] == fp["pid"]]
        ses = [e for e in ins if e["source_pid"] == sp["pid"]]
        check(hid and hid[0]["synthetic"] and abs(hid[0]["x"] - x) < 1, f"foreign HID-tap click traced: synthetic, source_pid {fp['pid']}")
        m["trace_session_tap"] = bool(ses)
        m["trace_hid_event"] = hid[0] if hid else None
        if hid:
            m["trace_lag_ms"] = (hid[0]["_rx"] - hid[0]["ts"]) * 1000
            m["tap_delivery_ms"] = (hid[0]["ts"] - fp["down_ts"]) * 1000
            m["tap_ts_from"] = hid[0].get("ts_from")
        time.sleep(0.3)
        n0 = d.mark()
        v.call("click", {"x": x, "y": y, **P})
        time.sleep(0.2)
        check(not [e for e in d.events_since(n0, "input") if e["kind"] != "mouse_move" or e["source_pid"] == d.call("hello")["pid"]],
              "deskd's own click is not traced")
        # overlay: drawn, excluded from capture, draw latency
        region = fx.c["pad"]
        c0 = v.call("capture", {"region": region, "format": "png", "out": "b64"})
        draw, rt = [], []
        for i in range(n):
            ms, r = timed(lambda: v.call("overlay.highlight", {"rects": [{"x": region[0] + 8, "y": region[1] + 8, "w": region[2] - 16, "h": region[3] - 16, "label": f"step {i}"}], "ttl_ms": 1500}))
            draw.append(r["draw_ms"])
            rt.append(ms)
        v.call("overlay.pointer", {"x": region[0] + 60, "y": region[1] + 60, "label": "here"})
        time.sleep(0.15)
        c1 = v.call("capture", {"region": region, "format": "png", "out": "b64"})
        check(c1["change"] < 0.01 and "fallback" not in c1, f"overlay on screen yet excluded from capture (change {c1['change']})")
        r = v.call("overlay.status", {"state": "acting", "detail": "test"})
        check("stop_rect" in r, "status pill with stop control")
        m["overlay"] = (rt, draw)
        n0 = d.mark()
        res = {}
        th = threading.Thread(target=lambda: res.update(r=d.call("overlay.review", {"title": "Test review", "detail": "Closing by API.", "risk": "medium", "timeout_ms": 5000})))
        th.start()
        d.wait_event("review_opened", n0, timeout=2)
        v.call("overlay.decide", {"decision": "deny"})
        th.join(3)
        check(res.get("r", {}).get("decision") == "deny" and res["r"]["via"] == "api", "review card resolved by overlay.decide")
        check("user_active" in res.get("r", {}), "overlay.review result carries user_active")
        v.call("overlay.clear")
        v.call("overlay.status", {"state": "idle"})
    except UserPresent as e:
        print(f"  ABORTED: {e}")
        m["aborted"] = str(e)
    finally:
        try:
            d.call("overlay.clear")
            d.call("overlay.status", {"state": "idle"})
            d.call("configure", {"guard_ms": 700})
            d.call("trace.stop")
        except Exception:
            pass
        if fx:
            fx.quit()
        try:
            if not m.get("aborted"):
                wait_idle(d, timeout=3)
                d.call("move", {"x": pointer0[0], "y": pointer0[1]})
        except Exception:
            pass
        m["seconds_on_screen"] = round(time.time() - t_start, 1)
        print(f"  visible batch on screen for {m['seconds_on_screen']} s")
    return m, True


def visible_review_batch(d):
    """N1 / N2 on screen: review card key rules and the busy-timeout rule.

    Keys are posted ONLY while a card is open AND review_opened reported
    keys_captured (the swallowing review tap is installed), so Return and
    Escape never reach the person's frontmost app. The one exception is the
    key-up of the Return that approves a medium card: it can arrive after the
    card closed, and is a lone key-up (harmless). Starts after 10 s of quiet,
    aborts at the first sign of the person.
    """
    m = {}
    if not wait_quiet(d):
        print("  skipped: the person was active for the whole wait")
        return m, False
    v = Visible(d)
    d.call("trace.start", {"moves": True})
    v.mark = d.mark()
    t_start = time.time()

    def open_card(params):
        n0 = d.mark()
        res = {}
        th = threading.Thread(target=lambda: res.update(r=d.call("overlay.review", params, timeout=40)))
        th.start()
        ev = d.wait_event("review_opened", n0, timeout=3)
        if ev is None:
            raise RuntimeError("review_opened not seen")
        return th, res, ev, n0

    def finish(th, res, timeout=15):
        th.join(timeout)
        return res.get("r", {})

    def need_capture(ev, th, res):
        if not ev.get("keys_captured"):
            d.call("overlay.decide", {"decision": "deny"})
            finish(th, res)
            raise RuntimeError("review tap not installed (keys_captured false): refusing to post Return/Escape")

    try:
        base = {"detail": "deskd test card; nothing happens on either answer.", "timeout_ms": 10000}
        # 1. high: Return never approves (swallowed), Escape denies.
        th, res, ev, n0 = open_card({**base, "title": "High: Return must not approve", "risk": "high"})
        need_capture(ev, th, res)
        time.sleep(0.8)
        v.post("key-return")
        time.sleep(0.5)
        check(d.wait_event("review_closed", n0, timeout=0.1) is None, "high card: Return after 800 ms does not approve")
        v.post("key-return-repeat")
        time.sleep(0.3)
        check(d.wait_event("review_closed", n0, timeout=0.1) is None, "high card: auto-repeat Return does not approve")
        v.post("key-escape")
        r = finish(th, res)
        check(r.get("decision") == "deny" and r.get("via") == "key", f"high card: Escape denies ({r})")
        time.sleep(0.4)
        # 2. high: a click on Allow approves.
        th, res, ev, n0 = open_card({**base, "title": "High: click Allow", "risk": "high"})
        ax, ay, aw, ah = ev["allow_rect"]
        cx, cy = ax + aw / 2, ay + ah / 2
        if d.call("window_at", {"x": cx, "y": cy})["is_deskd"]:
            time.sleep(0.3)
            v.post("click", cx, cy)
            r = finish(th, res)
            check(r.get("decision") == "allow" and r.get("via") == "click", f"high card: click on Allow approves ({r})")
        else:
            d.call("overlay.decide", {"decision": "deny"})
            finish(th, res)
            check(False, "high card: Allow button is not the top window at its centre")
        time.sleep(0.4)
        # 3. medium: an early Return is ignored, a fresh one after 600 ms approves.
        th, res, ev, n0 = open_card({**base, "title": "Medium: early Return ignored", "risk": "medium"})
        need_capture(ev, th, res)
        v.post("key-return")          # well inside 600 ms of the card appearing
        time.sleep(0.2)
        check(d.wait_event("review_closed", n0, timeout=0.1) is None, "medium card: Return within 600 ms is ignored")
        time.sleep(0.6)
        v.post("key-return-repeat")
        time.sleep(0.2)
        check(d.wait_event("review_closed", n0, timeout=0.1) is None, "medium card: auto-repeat Return is ignored")
        v.post("key-return")
        r = finish(th, res)
        check(r.get("decision") == "allow" and r.get("via") == "key", f"medium card: fresh Return after 600 ms approves ({r})")
        check(r.get("user_active") is True, "medium card: the ignored Returns count as activity")
        time.sleep(0.4)
        # 4. medium on_timeout allow, person busy (a foreign mouse nudge): timeout denies.
        th, res, ev, n0 = open_card({"title": "Medium: busy timeout", "detail": "deskd test", "risk": "medium",
                                     "timeout_ms": 2000, "on_timeout": "allow"})
        time.sleep(0.5)
        v.post("nudge")
        r = finish(th, res)
        check(r.get("decision") == "timeout" and r.get("effective") == "deny" and r.get("via") == "timeout"
              and r.get("reason") == "user_active" and r.get("user_active") is True,
              f"medium allow-on-timeout with the person busy: deny, reason user_active ({r})")
        time.sleep(0.4)
        # 5. same, nobody touches anything: timeout allows.
        th, res, ev, n0 = open_card({"title": "Medium: quiet timeout", "detail": "deskd test", "risk": "medium",
                                     "timeout_ms": 2000, "on_timeout": "allow"})
        r = finish(th, res)
        v.guard()
        check(r.get("decision") == "timeout" and r.get("effective") == "allow" and r.get("user_active") is False
              and "reason" not in r, f"medium allow-on-timeout with nobody active: allow ({r})")
        # 6. review_closed carries the same fields.
        e = d.wait_event("review_closed", n0, timeout=1)
        check(e is not None and "user_active" in e, "review_closed carries user_active")
    except UserPresent as e:
        print(f"  ABORTED: {e}")
        m["aborted"] = str(e)
        try:
            d.call("overlay.decide", {"decision": "deny"})
        except DeskdError:
            pass
    except RuntimeError as e:
        check(False, f"review batch: {e}")
        try:
            d.call("overlay.decide", {"decision": "deny"})
        except DeskdError:
            pass
    finally:
        try:
            d.call("trace.stop")
        except Exception:
            pass
        m["seconds_on_screen"] = round(time.time() - t_start, 1)
        print(f"  review batch on screen for {m['seconds_on_screen']} s")
    return m, True


# ================================================================ results

def write_results(h, vis, path):
    import platform
    L = []
    a = L.append
    a("# deskd measurements")
    a("")
    a(f"Mac mini M4, macOS {platform.mac_ver()[0]}, one 1920x1080 display at 1x. Measured {time.strftime('%Y-%m-%d %H:%M')}.")
    a("Release build; Python stdio wire client (`test/deskd_test.py`), so round trips include JSON and pipe hops.")
    a("Figures are medians with min/max and run count.")
    a("")
    a("```sh")
    a("cd platform/ocean-os/plugins/ocean-desktop-control/native")
    a("swift build -c release")
    a("python3 test/deskd_test.py --bin .build/release --bench --results test/RESULTS.md            # headless")
    a("python3 test/deskd_test.py --bin .build/release --visible --bench --results test/RESULTS.md  # + one on-screen batch")
    a("```")
    a("")
    a("## Headless (nothing shown, no input posted)")
    a("")
    a("| capture size | image | bytes | round trip ms | in-helper ms |")
    a("|---|---|---|---|---|")
    for k in ("full", "1280", "960"):
        xs, internal, w, hh, by = h[f"capture_{k}"]
        a(f"| {k} | {w}x{hh} | {by} | {spread(xs)} | {med(internal)} |")
    a("")
    xs, nodes = h["ax_fixture"]
    a(f"- `ax_snapshot` of the fixture window: {spread(xs)} ms, {med(nodes)} nodes.")
    if "ax_finder" in h:
        xs, nodes, scope, tr = h["ax_finder"]
        a(f"- `ax_snapshot` of Finder (read only, scope `{scope}`, default cap 400): {spread(xs)} ms, {med(nodes)} nodes, truncated={tr}.")
        xs, nodes, scope, tr = h["ax_finder_2000"]
        a(f"- Same with max_nodes 2000: {spread(xs)} ms, {med(nodes)} nodes, truncated={tr}.")
    a(f"- `stop` request sent to `stopped` event received: {spread(h['stop_api'])} ms.")
    a("")
    a("## On screen (one short batch)")
    a("")
    if not vis:
        a("Not run in this pass.")
    elif vis.get("aborted"):
        a(f"Aborted because the person used the Mac: {vis['aborted']}. Partial numbers below.")
    if vis.get("click"):
        rtt, s2l, p2l = vis["click"]
        a(f"- `click` round trip (includes the 12 ms hover pause and 8 ms down/up gap): {spread(rtt)} ms.")
        a(f"- Request sent to the fixture's button action: {spread(s2l)} ms; last posted event (mouse up) to action: {spread(p2l)} ms.")
    if vis.get("settle"):
        a(f"- `wait_settled` (settle_ms 200) right after a checkbox click: waited {spread([s[0] for s in vis['settle']])} ms, "
          f"settled {sum(1 for s in vis['settle'] if s[1])}/{len(vis['settle'])}. Floor is settle_ms: it returns once a 192 px luma grid is unchanged (two-cell tolerance) for 200 ms.")
    if vis.get("preempt"):
        a(f"- Preemption, foreign mouse move posted mid-drag to deskd's last tagged event: {spread([p[0] for p in vis['preempt']])} ms "
          "(negative means deskd's last event went out before the foreign one; drag steps are 8 ms apart).")
        inner = [p[1] for p in vis["preempt"] if p[1] is not None]
        a(f"- Of that, the part inside deskd (tap callback saw the foreign event to deskd's last tagged event): {spread(inner)} ms. "
          "The rest is the window server delivering the posted event to the session tap.")
    if vis.get("tap_delivery_ms") is not None:
        a(f"- Foreign mouse-down posted to the timestamp deskd's trace reports for it (ts from {vis.get('tap_ts_from')}): {round(vis['tap_delivery_ms'],1)} ms (one sample); "
          f"to the trace event reaching the client: {round(vis.get('trace_lag_ms', 0),1)} ms.")
    if vis.get("overlay"):
        rt, draw = vis["overlay"]
        a(f"- Overlay redraw on the main thread (`draw_ms`): {spread(draw)} ms; request round trip {spread(rt)} ms (window-server compositing not included).")
    if vis:
        a(f"- Time on screen for the whole batch: {vis.get('seconds_on_screen')} s.")
    a("")
    # Hand-written sections (cold/warm capture, AX limits) are kept across re-runs.
    try:
        old = open(path).read()
        i, j = old.find("## Capture: cold and warm"), old.find("## Stop hotkey")
        if 0 <= i < j:
            a(old[i:j].rstrip("\n"))
            a("")
    except OSError:
        pass
    a("## Stop hotkey")
    a("")
    a("Not measured as a median. Posting ctrl+option+cmd+. needs a keystroke, and a keystroke goes to the person's frontmost app;")
    a("after the owner asked for unobtrusive runs no keystrokes are posted. The hotkey and triple-Escape were verified functionally")
    a("in the earlier runs listed below. The latch is set inside the tap callback, so its latency is the tap delivery time above plus")
    a("microseconds; the `stopped` event is then written from a separate queue.")
    a("")
    a("## Event tap visibility (trace mode)")
    a("")
    if vis and "trace_session_tap" in vis:
        a(f"- Posted at the HID tap: seen. Posted at the session tap: {'seen' if vis['trace_session_tap'] else 'NOT seen'}.")
        ev = vis.get("trace_hid_event")
        if ev:
            a(f"- A foreign click from deskd-testpost (CGEventSource hidSystemState) arrived with source_pid = the poster's pid, "
              f"source_state = {ev['source_state']}, so synthetic = true. Hardware events carry source pid 0 and state id 1; that was not produced by an automated test (it cannot press a key or move a real mouse).")
    a("- deskd's tap is listen-only at the session level, appended at the tail, so it sees what enters the session from HID and from")
    a("  session-level posters. Events posted with `CGEventPostToPid` (or at the annotated session tap) go straight to one process and")
    a("  are NOT seen: an assistant that posts per-process is invisible to the trace and to the user-input guard.")
    a("")
    a("## Which tests needed the screen")
    a("")
    a("Headless (fixture transparent and click-through, no overlay, no input): wire protocol and errors, ordering, configure,")
    a("stop/resume over the API, expect_pid refusals, accessibility snapshot / press / set value of the fixture, open refusals,")
    a("capture and the change metric, wait_settled and watch on the live screen (read only), listen.inject VAD and wav output,")
    a("microphone/speech refusals, trace start/stop, socket fan-out and permissions, EOF and SIGTERM shutdown.")
    a("")
    a("On screen (the one `--visible` batch): pointer delivery (click, checkbox, scroll direction, drag endpoints), ax_at hit test,")
    a("preemption by a foreign mouse move, trace of foreign clicks at the HID and session taps, overlay drawing and its exclusion")
    a("from capture, the review card closed by API.")
    a("")
    a("Visible runs: before the owner's request, about eight full on-screen runs while building (these covered the keyboard paths:")
    a("type with exact Unicode, key combos, the stop hotkey, triple Escape, review approve/deny by Return/Escape/click and the")
    a("overlay stop control). One stray click from a hand-run smoke test landed at (5,5) and one on the desktop; nothing was opened.")
    a(f"After the request: {VISIBLE_RUNS} visible batch(es) of a few seconds each, started only after 10 s of quiet.")
    open(path, "w").write("\n".join(L) + "\n")


VISIBLE_RUNS = 0


def main():
    global ARGS, WORK, VISIBLE_RUNS
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--visible", action="store_true")
    ap.add_argument("--visible-review", action="store_true",
                    help="on-screen review-card key and busy-timeout checks (posts Return/Escape only while the card swallows them)")
    ap.add_argument("--audible", action="store_true")
    ap.add_argument("--bench", action="store_true")
    ap.add_argument("--results")
    ap.add_argument("--visible-runs", type=int, default=1)
    ARGS = ap.parse_args()
    ARGS.bin = os.path.abspath(ARGS.bin)
    VISIBLE_RUNS = ARGS.visible_runs
    WORK = tempfile.mkdtemp(prefix="deskd-test-")
    os.chmod(WORK, 0o700)
    print(f"work dir: {WORK}")
    d = Deskd(os.path.join(ARGS.bin, "deskd"))
    fx = None
    hb, vis = {}, {}
    try:
        h = d.call("hello")
        print("deskd", h["version"], "permissions", h["permissions"])
        if h["permissions"]["screen"] != "granted" or not h["input_monitor"]:
            print("needs Screen Recording and Input Monitoring for this shell; aborting")
            return 2
        fx = Fixture(os.path.join(ARGS.bin, "deskd-fixture"), hidden=True)
        for name, fn in [("session", h_session), ("target", h_target), ("ax", h_ax), ("ax_hang", h_ax_hang),
                         ("ids", h_ids), ("seeing", h_seeing),
                         ("audio", h_audio), ("trace", h_trace), ("socket", h_socket), ("eof", h_eof)]:
            print(f"[{name}]")
            try:
                fn(d, fx)
            except Exception as e:
                check(False, f"{name} raised {type(e).__name__}: {e}")
            if d.call("state")["stopped"]:
                d.call("resume")
        if ARGS.bench:
            print("[bench headless]")
            hb = h_bench(d, fx)
        fx.quit()
        fx = None
        if ARGS.visible:
            print("[visible batch]")
            vis, ran = visible_batch(d)
        if ARGS.visible_review:
            print("[visible review batch]")
            visible_review_batch(d)
        if ARGS.bench and ARGS.results:
            write_results(hb, vis, ARGS.results)
            print("wrote", ARGS.results)
    finally:
        if fx:
            fx.quit()
        try:
            d.call("overlay.clear")
        except Exception:
            pass
        d.close()
    print(f"\n{'FAILED: ' + str(FAILS) if FAILS else 'all checks passed'}")
    return 1 if FAILS else 0


if __name__ == "__main__":
    sys.exit(main())
