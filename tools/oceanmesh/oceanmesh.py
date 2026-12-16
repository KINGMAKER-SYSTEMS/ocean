#!/usr/bin/env python3
"""oceanmesh: one address space for every Ocean seat on the tailnet, mediated by Ocean Bedrock.

Each device runs `oceanmesh agent`. It reports the device and its instances to Bedrock, pulls
work addressed to its seats, runs it on the seat's localhost daemon and writes the result back.
Every connection is outbound from the device to Bedrock; seats stay bound to 127.0.0.1.

Bedrock layout (plain files under ROOT, default /shared/mesh; nothing is ever deleted):
  ROOT/devices/<device>.json          heartbeat: the device, its seats, other local instances
  ROOT/inbox/<device>/<day>/<id>.json one message addressed to <seat>@<device>
  ROOT/results/<day>/<id>.json        claim, then result, written by the device that ran it

Python 3.9+, standard library only.
"""
import argparse
import datetime as dt
import json
import os
import secrets
import signal
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

VERSION = "0.1.0"
DEFAULT_CONFIG = "~/.config/ocean-mesh/config.json"
BEAT_SECONDS = 60
STALE_SECONDS = 3 * BEAT_SECONDS
MAX_OUTPUT_CHARS = 200_000
SHUTDOWN_FLUSH_SECONDS = 5


class MeshError(Exception):
    pass


def now():
    return dt.datetime.now(dt.timezone.utc)


def iso(t=None):
    return (t or now()).strftime("%Y-%m-%dT%H:%M:%SZ")


def scan_days():
    """Today and yesterday (UTC): the inbox days an agent looks at."""
    t = now()
    return [t.strftime("%Y%m%d"), (t - dt.timedelta(days=1)).strftime("%Y%m%d")]


def http(method, url, body=None, headers=None, timeout=30):
    """Return (status, bytes). HTTP error statuses are returned, not raised."""
    req = urllib.request.Request(url, data=body, method=method, headers=headers or {})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return r.status, r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


# ---------------------------------------------------------------- config

def load_config(path=None):
    p = os.path.expanduser(path or os.environ.get("OCEAN_MESH_CONFIG") or DEFAULT_CONFIG)
    try:
        with open(p) as f:
            cfg = json.load(f)
    except FileNotFoundError:
        raise MeshError(f"no config at {p}; run `oceanmesh init` first")
    for key in ("device", "bedrock_url"):
        if not cfg.get(key):
            raise MeshError(f"{p}: missing \"{key}\"")
    cfg.setdefault("root", "/shared/mesh")
    cfg.setdefault("poll_seconds", 10)
    cfg.setdefault("seats", {})
    cfg["_path"] = p
    return cfg


def read_token(cfg):
    tok = os.environ.get("OCEAN_BEDROCK_TOKEN")
    if tok:
        return tok.strip()
    tf = os.environ.get("OCEAN_BEDROCK_TOKEN_FILE") or cfg.get("token_file")
    if not tf:
        raise MeshError("no Bedrock token: set token_file in the config or OCEAN_BEDROCK_TOKEN_FILE")
    with open(os.path.expanduser(tf)) as f:
        return f.read().strip()


# ---------------------------------------------------------------- bedrock client

class Bedrock:
    def __init__(self, cfg):
        self.base = cfg["bedrock_url"].rstrip("/")
        self.root = cfg["root"].rstrip("/")
        self.auth = {"authorization": "Bearer " + read_token(cfg)}

    def _url(self, endpoint, **q):
        return f"{self.base}/api/v1/{endpoint}?{urllib.parse.urlencode(q)}"

    def whoami(self):
        s, b = http("GET", f"{self.base}/api/v1/info", headers=self.auth)
        if s != 200:
            raise MeshError(f"Bedrock info failed: HTTP {s} {b[:200]!r}")
        return (json.loads(b).get("principal") or {}).get("name") or "unknown"

    def list(self, path):
        """Names of the entries directly under ROOT/path; a missing directory is empty."""
        s, b = http("GET", self._url("list", path=f"{self.root}/{path}", depth=1), headers=self.auth)
        if s == 404:
            return []
        if s != 200:
            raise MeshError(f"list {path}: HTTP {s} {b[:200]!r}")
        d = json.loads(b)
        entries = d.get("entries", []) if isinstance(d, dict) else d
        return [e.get("name") or e["path"].rsplit("/", 1)[-1] for e in entries]

    def get(self, path):
        s, b = http("GET", self._url("file", path=f"{self.root}/{path}", inline=1), headers=self.auth)
        if s == 404:
            return None
        if s != 200:
            raise MeshError(f"read {path}: HTTP {s} {b[:200]!r}")
        return json.loads(b)

    def put(self, path, obj, create_only=False):
        """Write JSON. With create_only, return False if the file already exists."""
        h = dict(self.auth, **{"content-type": "application/json"})
        if create_only:
            h["if-none-match"] = "*"
        body = json.dumps(obj, indent=1).encode()
        s, b = http("PUT", self._url("file", path=f"{self.root}/{path}"), body, h)
        if create_only and s == 412:
            return False
        if s not in (200, 201):
            raise MeshError(f"write {path}: HTTP {s} {b[:200]!r}")
        return True


# ---------------------------------------------------------------- local instances

def probe_seat(name, seat, device):
    """Health of one local Ocean seat daemon."""
    out = {"name": name, "address": f"{name}@{device}", "ok": False}
    try:
        s, b = http("GET", seat["url"].rstrip("/") + "/health", timeout=3)
        if s == 200:
            h = json.loads(b)
            out.update(ok=bool(h.get("ok")), backend=h.get("backend"), rev=h.get("rev"))
    except Exception as e:  # a seat that is down is a normal state to report
        out["error"] = type(e).__name__
    return out


def other_instances():
    """Read-only inventory of non-seat AI processes on this device. Never includes prompts or paths."""
    info = {}
    try:
        s, b = http("GET", "http://127.0.0.1:11434/api/ps", timeout=2)
        if s == 200:
            info["ollama_loaded"] = [m.get("name") for m in json.loads(b).get("models", [])]
    except Exception:
        pass
    try:
        ps = subprocess.run(["ps", "-axo", "comm="], capture_output=True, text=True, timeout=5).stdout
        names = [os.path.basename(line.strip()) for line in ps.splitlines()]
        for label, exe in (("claude_code", "claude"), ("codex", "codex"), ("llama_server", "llama-server")):
            n = sum(1 for x in names if x == exe)
            if n:
                info[label] = n
    except Exception:
        pass
    return info


def tailnet_name():
    try:
        out = subprocess.run(["tailscale", "status", "--json"], capture_output=True, text=True, timeout=5).stdout
        return json.loads(out)["Self"]["DNSName"].rstrip(".")
    except Exception:
        return socket.gethostname()


def run_on_seat(seat, msg, timeout, default_cwd):
    """One synchronous turn on a local seat daemon. Returns a dict of result fields.

    The daemon refuses a turn with no working directory, so one is always sent: the message's,
    else the seat's, else the device's scratch directory.
    """
    cwd = os.path.expanduser(msg.get("cwd") or seat.get("cwd") or default_cwd)
    if not os.path.isdir(cwd):
        return {"status": "error", "error": f"working directory does not exist on this device: {cwd}"}
    body = {"prompt": msg["prompt"], "create_if_missing": True, "cwd": cwd}
    if msg.get("session"):
        body["session_id"] = msg["session"]
    s, b = http("POST", seat["url"].rstrip("/") + "/v1/prompt", json.dumps(body).encode(),
                {"content-type": "application/json"}, timeout=timeout)
    try:
        r = json.loads(b)
    except ValueError:
        return {"status": "error", "error": f"seat HTTP {s}: {b[:300].decode(errors='replace')}"}
    ok = s == 200 and r.get("ok")
    return {
        "status": "done" if ok else "error",
        "stdout": (r.get("stdout") or "")[:MAX_OUTPUT_CHARS],
        "stderr": (r.get("stderr") or "")[:MAX_OUTPUT_CHARS],
        "session": r.get("session_id"),
        "wall_ms": r.get("wall_ms"),
        **({} if ok else {"error": f"seat HTTP {s}, ok={r.get('ok')}"}),
    }


# ---------------------------------------------------------------- agent

class Agent:
    def __init__(self, cfg):
        self.cfg = cfg
        self.device = cfg["device"]
        self.seats = cfg["seats"]
        self.bedrock = Bedrock(cfg)
        self.accept_from = set(cfg.get("accept_from") or [])
        self.turn_timeout = int(cfg.get("turn_timeout_seconds", 1800))
        self.default_cwd = os.path.expanduser(cfg.get("default_cwd") or "~/.local/share/ocean-mesh/work")
        os.makedirs(self.default_cwd, exist_ok=True)
        self.started = iso()
        self.busy = {}          # seat name -> (day, message id, claim) being run
        self.finishing = set()  # result PUT may already have committed; stop must not overwrite
        self.handled = set()    # message ids this process has claimed or skipped
        self.lock = threading.Lock()
        self.finalized = threading.Condition(self.lock)
        self.stopping = False
        self.last_beat = 0.0
        self.delivery_error = None

    def log(self, *a):
        print(iso(), *a, flush=True)

    def beat(self):
        doc = {
            "device": self.device,
            "tailnet_name": tailnet_name(),
            "agent_version": VERSION,
            "agent_started": self.started,
            "updated": iso(),
            "seats": [dict(probe_seat(n, s, self.device), busy=(self.busy.get(n) or (None, None))[1])
                      for n, s in sorted(self.seats.items())],
            "other": other_instances(),
        }
        self.bedrock.put(f"devices/{self.device}.json", doc)
        self.last_beat = time.time()

    def finish(self, day, mid, claim, fields):
        result = dict(claim, finished=iso(), **fields)
        # Retry the same result, never the seat invocation. Each HTTP call has a timeout.
        for attempt in range(3):
            try:
                self.bedrock.put(f"results/{day}/{mid}.json", result)
                return
            except Exception:
                if attempt == 2:
                    raise
                time.sleep(0.1)

    def claim_failed(self, day, mid, claim):
        """Reconcile an unacknowledged claim without ever dispatching it."""
        existing = self.bedrock.get(f"results/{day}/{mid}.json")
        if existing is None:
            self.handled.discard(mid)  # confirmed absent: a later poll may claim it
        elif existing == claim:
            self.finish(day, mid, claim, {"status": "error",
                        "error": "claim acknowledgement failed; no seat worker was started"})
        # Foreign claims and unreadable outcomes stay handled; no overwrite or replay.

    def work(self, day, mid, msg, claim, seat_name):
        try:
            fields = run_on_seat(self.seats[seat_name], msg, self.turn_timeout, self.default_cwd)
        except Exception as e:
            fields = {"status": "error", "error": f"{type(e).__name__}: {e}"}
        with self.lock:
            if self.stopping:
                return  # stop() already wrote this turn's result
            self.finishing.add(seat_name)
        try:
            self.finish(day, mid, claim, fields)
            self.log(f"{mid} {fields['status']} on {seat_name}")
        except Exception as e:
            error = f"{mid} result write failed after 3 attempts: {e}"
            with self.lock:
                self.delivery_error = error
            self.log(error)
        finally:
            with self.lock:
                self.finishing.discard(seat_name)
                self.busy.pop(seat_name, None)
                self.finalized.notify_all()

    def recover(self):
        """Close turns a previous agent on this device claimed and never finished.

        They are marked as errors, not re-run: a half-finished turn may already have changed files.
        """
        for day in scan_days():
            for name in self.bedrock.list(f"results/{day}"):
                r = self.bedrock.get(f"results/{day}/{name}")
                if not r or r.get("status") != "claimed" or r.get("by") != self.device or r.get("agent") == self.started:
                    continue
                self.finish(day, r["id"], r, {"status": "error",
                            "error": "the device's agent restarted while this turn was running; the seat may have done part of the work. Check, then send again."})
                self.log(f"{r['id']} closed: orphaned by an earlier agent")

    def stop(self):
        """Close executing turns; leave in-flight final writes with their sole writer."""
        with self.lock:
            self.stopping = True
            running = [entry for seat, entry in self.busy.items() if seat not in self.finishing]
            self.busy = {seat: entry for seat, entry in self.busy.items() if seat in self.finishing}
            pending = len(self.finishing)
        if pending:
            deadline = time.monotonic() + SHUTDOWN_FLUSH_SECONDS
            with self.finalized:
                while self.finishing:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        self.delivery_error = "shutdown final-result flush timed out; inspect results, do not replay"
                        self.log(self.delivery_error)
                        break
                    self.finalized.wait(remaining)
        for day, mid, claim in running:
            try:
                self.finish(day, mid, claim, {"status": "error",
                            "error": "the device's agent was stopped while this turn was running; the seat may still finish it locally. Check, then send again."})
                self.log(f"{mid} closed: agent stopping")
            except Exception as e:
                self.log(f"{mid} could not be closed: {e}")

    def poll(self):
        for day in scan_days():
            names = self.bedrock.list(f"inbox/{self.device}/{day}")
            if not names:
                continue
            done = set(self.bedrock.list(f"results/{day}"))
            for name in sorted(names):
                mid = name[:-5] if name.endswith(".json") else name
                if mid in self.handled or name in done:
                    continue
                msg = self.bedrock.get(f"inbox/{self.device}/{day}/{name}")
                if not msg:
                    continue
                seat_name = str(msg.get("to", "")).split("@")[0]
                claim = {"id": mid, "to": msg.get("to"), "from": msg.get("from"), "by": self.device,
                         "agent": self.started, "status": "claimed", "started": iso()}
                reject = None
                if seat_name not in self.seats:
                    reject = f"no seat \"{seat_name}\" on {self.device}"
                elif self.accept_from and msg.get("from") not in self.accept_from:
                    reject = f"sender \"{msg.get('from')}\" is not in this device's accept_from list"
                elif not isinstance(msg.get("prompt"), str) or not msg["prompt"].strip():
                    reject = "empty prompt"
                if reject:
                    self.handled.add(mid)
                    if self.bedrock.put(f"results/{day}/{mid}.json", dict(claim, status="rejected", error=reject, finished=iso()), create_only=True):
                        self.log(f"{mid} rejected: {reject}")
                    continue
                with self.lock:
                    if seat_name in self.busy:
                        continue  # one turn per seat at a time; picked up on a later poll
                    self.busy[seat_name] = (day, mid, claim)
                self.handled.add(mid)
                try:
                    claimed = self.bedrock.put(f"results/{day}/{mid}.json", claim, create_only=True)
                except Exception as error:
                    try:
                        self.claim_failed(day, mid, claim)
                    except Exception as reconcile_error:
                        self.log(f"{mid} claim outcome unresolved; not replaying: {reconcile_error}")
                    finally:
                        with self.lock:
                            self.busy.pop(seat_name, None)
                    raise MeshError(f"{mid} claim failed; no worker started: {error}") from error
                if not claimed:
                    with self.lock:
                        self.busy.pop(seat_name, None)
                    continue
                self.log(f"{mid} claimed for {seat_name} from {msg.get('from')}")
                threading.Thread(target=self.work, args=(day, mid, msg, claim, seat_name), daemon=True).start()

    def run(self, once=False):
        self.log(f"oceanmesh agent {VERSION} device={self.device} seats={','.join(sorted(self.seats)) or '(none)'}")

        def on_term(*_):
            raise KeyboardInterrupt
        signal.signal(signal.SIGTERM, on_term)
        recovered = False
        try:
            while True:
                try:
                    if not recovered:
                        self.recover()
                        recovered = True
                    if once or time.time() - self.last_beat >= BEAT_SECONDS:
                        self.beat()
                    self.poll()
                    days = tuple(scan_days())
                    self.handled = {m for m in self.handled if m.startswith(days)}
                except Exception as e:
                    self.log(f"poll error: {type(e).__name__}: {e}")
                    if once:
                        self.delivery_error = str(e)
                if once:
                    while self.busy:
                        time.sleep(0.5)
                    if self.delivery_error:
                        raise MeshError(self.delivery_error)
                    return
                time.sleep(self.cfg["poll_seconds"])
        finally:
            self.stop()


# ---------------------------------------------------------------- commands

def cmd_init(a):
    p = os.path.expanduser(a.config or os.environ.get("OCEAN_MESH_CONFIG") or DEFAULT_CONFIG)
    if os.path.exists(p) and not a.force:
        raise MeshError(f"{p} exists; pass --force to replace it")
    seats = {}
    if a.routes_json:
        with open(os.path.expanduser(a.routes_json)) as f:
            for name, r in json.load(f).get("routes", {}).items():
                if isinstance(r.get("port"), int) and r.get("status") == "available":
                    seats[name] = {"url": f"http://127.0.0.1:{r['port']}", "model": r.get("model")}
    for spec in a.seat or []:
        name, _, url = spec.partition("=")
        if not url:
            raise MeshError(f"--seat wants NAME=URL, got {spec!r}")
        seats[name] = {"url": url}
    cfg = {
        "device": a.device or socket.gethostname().split(".")[0].lower(),
        "bedrock_url": a.bedrock_url,
        "token_file": a.token_file,
        "root": "/shared/mesh",
        "poll_seconds": 10,
        "accept_from": [],
        "seats": seats,
    }
    os.makedirs(os.path.dirname(p), mode=0o700, exist_ok=True)
    with open(p, "w") as f:
        json.dump(cfg, f, indent=2)
        f.write("\n")
    print(f"wrote {p}: device {cfg['device']}, {len(seats)} seat(s): {', '.join(sorted(seats)) or 'none'}")


def cmd_agent(a):
    Agent(load_config(a.config)).run(once=a.once)


LAUNCHD_LABEL = "com.risingtides.ocean-mesh"


def cmd_launchd(a):
    """Print a LaunchAgent plist for this device's agent. Installs nothing."""
    cfg = load_config(a.config)
    from xml.sax.saxutils import escape
    log = os.path.expanduser("~/Library/Logs/ocean-mesh.log")
    args = [sys.executable, os.path.abspath(__file__), "--config", cfg["_path"], "agent"]
    items = "\n".join(f"    <string>{escape(x)}</string>" for x in args)
    print(f"""<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LAUNCHD_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
{items}
  </array>
  <key>EnvironmentVariables</key>
  <dict><key>PATH</key><string>/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/Applications/Tailscale.app/Contents/MacOS</string></dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>30</integer>
  <key>ExitTimeOut</key><integer>20</integer>
  <key>StandardOutPath</key><string>{escape(log)}</string>
  <key>StandardErrorPath</key><string>{escape(log)}</string>
</dict>
</plist>""")


def age(ts):
    try:
        t = dt.datetime.strptime(ts, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=dt.timezone.utc)
        return (now() - t).total_seconds()
    except (TypeError, ValueError):
        return float("inf")


def cmd_ps(a):
    b = Bedrock(load_config(a.config))
    docs = [d for d in (b.get(f"devices/{n}") for n in sorted(b.list("devices")) if n.endswith(".json")) if d]
    if a.json:
        print(json.dumps(docs, indent=1))
        return
    if not docs:
        print("no devices have reported yet")
        return
    rows = [("ADDRESS", "STATE", "BACKEND", "RUNNING")]
    for d in docs:
        secs = age(d.get("updated"))
        live = secs < STALE_SECONDS
        for s in d.get("seats", []):
            state = ("up" if s.get("ok") else "down") if live else "device silent"
            rows.append((s.get("address", "?"), state, s.get("backend") or "-", s.get("busy") or "-"))
        if not d.get("seats"):
            rows.append((f"(no seats)@{d.get('device')}", "up" if live else "device silent", "-", "-"))
    widths = [max(len(str(r[i])) for r in rows) for i in range(4)]
    for r in rows:
        print("  ".join(str(c).ljust(w) for c, w in zip(r, widths)).rstrip())
    print()
    for d in docs:
        secs = age(d.get("updated"))
        seen = "never" if secs == float("inf") else f"{int(secs)}s ago"
        other = ", ".join(f"{k}={v if not isinstance(v, list) else len(v)}" for k, v in sorted((d.get("other") or {}).items()))
        print(f"{d.get('device')}: last heartbeat {seen}{'; ' + other if other else ''}")


def split_id(mid):
    return mid.split("-", 1)[0]


def cmd_send(a):
    cfg = load_config(a.config)
    b = Bedrock(cfg)
    seat, _, device = a.address.partition("@")
    if not seat or not device:
        raise MeshError("address must be seat@device")
    prompt = sys.stdin.read() if a.prompt == "-" else a.prompt
    t = now()
    mid = f"{t.strftime('%Y%m%d')}-{t.strftime('%H%M%S')}-{secrets.token_hex(3)}"
    msg = {"id": mid, "to": a.address, "from": b.whoami(), "from_device": cfg["device"],
           "created": iso(t), "prompt": prompt}
    if a.cwd:
        msg["cwd"] = a.cwd
    if a.session:
        msg["session"] = a.session
    if not b.put(f"inbox/{device}/{split_id(mid)}/{mid}.json", msg, create_only=True):
        raise MeshError("message id collision; send again")
    if not a.wait:
        print(mid)
        return
    print(f"sent {mid}; waiting for {a.address}", file=sys.stderr)
    deadline = time.time() + a.timeout
    while time.time() < deadline:
        r = b.get(f"results/{split_id(mid)}/{mid}.json")
        if r and r.get("status") != "claimed":
            return print_result(r)
        time.sleep(3)
    raise MeshError(f"no result for {mid} after {a.timeout}s; check later with `oceanmesh result {mid}`")


def print_result(r):
    if r.get("status") == "done":
        print(r.get("stdout", ""))
        return
    print(f"{r.get('status')}: {r.get('error') or ''}".rstrip(), file=sys.stderr)
    if r.get("stderr"):
        print(r["stderr"], file=sys.stderr)
    sys.exit(1 if r.get("status") != "claimed" else 3)


def cmd_result(a):
    b = Bedrock(load_config(a.config))
    r = b.get(f"results/{split_id(a.id)}/{a.id}.json")
    if r is None:
        print("pending: no device has claimed it yet", file=sys.stderr)
        sys.exit(3)
    if a.json:
        print(json.dumps(r, indent=1))
        return
    if r.get("status") == "claimed":
        print(f"running on {r.get('by')} since {r.get('started')}", file=sys.stderr)
        sys.exit(3)
    print_result(r)


def main():
    ap = argparse.ArgumentParser(prog="oceanmesh", description="Fleet-wide Ocean seats over Bedrock.")
    ap.add_argument("--config", help=f"config file (default {DEFAULT_CONFIG}, or OCEAN_MESH_CONFIG)")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("init", help="write this device's config")
    p.add_argument("--device", help="short device name used in addresses (default: hostname)")
    p.add_argument("--bedrock-url", required=True)
    p.add_argument("--token-file", required=True, help="0600 file holding this device's Bedrock token")
    p.add_argument("--routes-json", help="an Ocean provider-routes.json; every available route with a port becomes a seat")
    p.add_argument("--seat", action="append", metavar="NAME=URL", help="add a seat by hand (repeatable)")
    p.add_argument("--force", action="store_true")
    p.set_defaults(fn=cmd_init)

    p = sub.add_parser("agent", help="run this device's agent (heartbeat + deliver work to local seats)")
    p.add_argument("--once", action="store_true", help="one heartbeat and one inbox pass, then exit")
    p.set_defaults(fn=cmd_agent)

    p = sub.add_parser("launchd", help="print a macOS LaunchAgent plist for the agent (installs nothing)")
    p.set_defaults(fn=cmd_launchd)

    p = sub.add_parser("ps", help="every device and seat on the mesh")
    p.add_argument("--json", action="store_true")
    p.set_defaults(fn=cmd_ps)

    p = sub.add_parser("send", help="send a prompt to seat@device")
    p.add_argument("address")
    p.add_argument("prompt", help="the prompt, or - to read it from stdin")
    p.add_argument("--wait", action="store_true", help="wait and print the answer")
    p.add_argument("--timeout", type=int, default=1800)
    p.add_argument("--cwd", help="working directory on the target device")
    p.add_argument("--session", help="continue an existing session on that seat")
    p.set_defaults(fn=cmd_send)

    p = sub.add_parser("result", help="print the result of a sent message")
    p.add_argument("id")
    p.add_argument("--json", action="store_true")
    p.set_defaults(fn=cmd_result)

    a = ap.parse_args()
    try:
        a.fn(a)
    except MeshError as e:
        print(f"oceanmesh: {e}", file=sys.stderr)
        sys.exit(2)
    except KeyboardInterrupt:
        sys.exit(130)


if __name__ == "__main__":
    main()
