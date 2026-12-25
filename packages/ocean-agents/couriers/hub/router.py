#!/usr/bin/env python3
"""
Courier hub router — the spine of the courier system.

Discovers every `courier.toml` under couriers/, builds the slash-command →
courier table, and dispatches an invocation:

  • deterministic courier → exec its harness entry directly (no LLM)
  • agentic courier        → a turn of the Ocean daemon, scoped to the courier's
                             dir (the daemon auto-loads its CLAUDE.md), then
                             route the agent's reply back over transport.

This is the routing layer of the hub described in ../ARCHITECTURE.md. Slack
slash-command intake (the front door) is a separate, outward-facing layer that
calls into this router; it is intentionally not built here.

Daemon invocation contract (platform/ocean-os/docs/SESSION_MESSAGES.md):
  Each run gives its turn an id of its own and sends the same request again until
  the daemon answers. The daemon starts one id once, so a lost answer never runs a
  command twice. It saves how the turn ends, and `GET /v1/messages/{id}` waits for
  that, also across a restart of the daemon.

Session-key consistency (design spec §5):
  Slack threads must reuse the same daemon session so context survives across
  messages. The spec's session key is `slack:<agent>:<channel_id>:<thread_ts|dm>`.
  The daemon's `session_id` is a UUID (ocean-core: `SessionId = Uuid`), so we
  fold the stable string key into a deterministic UUIDv5. Same thread → same
  UUID → same daemon session, with no daemon-side change required.

Pure stdlib. TOML via tomllib (Python 3.11+).

Usage:
  router.py list                       # show all couriers + commands
  router.py resolve <slash>            # which courier handles a command (JSON)
  router.py run [--dry-run] [--channel <id>] [--thread-ts <ts>] [--session-key <k>] \
                <slash> [args...]
"""
import http.client
import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path
from typing import Any, NoReturn

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    print(json.dumps({"ok": False, "error": "needs Python 3.11+ (tomllib)"}), file=sys.stderr)
    sys.exit(1)

COURIERS_ROOT = Path(__file__).resolve().parents[1]
DAEMON_URL = os.environ.get("OCEAN_DAEMON_URL", "http://127.0.0.1:4780")

# Stable namespace for folding a Slack session key into a daemon UUID session id.
# Fixed (not random) so the same (agent, channel, thread) always maps to the same
# UUID across processes/restarts — that's the whole point of session reuse.
_SESSION_NS = uuid.UUID("6f9b1e2a-0c3d-5a7b-8e4f-1a2b3c4d5e6f")

# How long a turn may take, also while the daemon is away. Nobody waits for it any
# longer, so it is stopped then.
DAEMON_TIMEOUT = float(os.environ.get("OCEAN_DAEMON_TIMEOUT", "900"))
# The pauses before a request goes again, the same as in every other client.
PAUSES = (1, 2, 4, 8)
# The states of a message that has not ended.
OPEN = ("queued", "running", "waiting")
# How long the daemon may take for an answer that it does not hold back.
ANSWER_LIMIT = 15
# How long one request waits for news about a turn. The daemon's own limit is 55.
HELD_SECONDS = 50


def session_key(courier: str, channel: str | None, thread_ts: str | None,
                explicit: str | None = None) -> str:
    """Build the spec §5 session key `slack:<agent>:<channel_id>:<thread_ts|dm>`.

    An explicit key (passed by the intake adapter) always wins. Otherwise we
    compose it from the courier name + Slack routing context. `dm` is the
    sentinel for a thread-less destination (a DM or top-level channel post), so
    a whole DM conversation shares one session.
    """
    if explicit:
        return explicit
    chan = channel or "unknown"
    thread = thread_ts or "dm"
    return f"slack:{courier}:{chan}:{thread}"


def session_id_for(key: str) -> str:
    """Fold a stable session key into a deterministic daemon session UUID.

    The daemon's `session_id` is a UUID (`SessionId = Uuid` in ocean-core), and
    UUIDv5 is content-addressed: the same key always yields the same UUID, so
    repeated messages in a Slack thread resume the same daemon session instead of
    spawning a fresh transcript each time.
    """
    return str(uuid.uuid5(_SESSION_NS, key))


def request(method: str, path: str, body: dict | None = None,
            limit: float = ANSWER_LIMIT) -> tuple[int | None, dict[str, Any]]:
    """One request to the daemon: its status and its JSON object. Without an answer
    the status is None and the object has the `error`."""
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(f"{DAEMON_URL}{path}", data=data, method=method,
                                 headers={"Content-Type": "application/json"})
    try:
        try:
            with urllib.request.urlopen(req, timeout=limit) as answer:
                status, raw = answer.status, answer.read()
        except urllib.error.HTTPError as answer:
            with answer:
                status, raw = answer.code, answer.read()
    except (OSError, http.client.HTTPException) as e:
        return None, {"error": f"no answer from the daemon ({DAEMON_URL}): {e}"}
    try:
        parsed = json.loads(raw)
    except ValueError:
        parsed = None
    if not isinstance(parsed, dict):
        parsed = {"error": f"http_{status}: {raw[:300].decode(errors='replace')}"}
    return status, parsed


def failed(kind: str, error: Any) -> dict[str, Any]:
    return {"ok": False, "kind": kind, "error": str(error or kind)}


def start_turn(turn: dict[str, Any]) -> dict[str, Any] | None:
    """Send the turn until the daemon answers. Returns why it does not run, or None."""
    sent = False
    for pause in (*PAUSES, None):
        # A repeat is only safe with the daemon that answers now.
        status, answer = request("GET", "/health")
        if status == 200:
            if int(answer.get("session_messages") or 0) < 3:
                return failed("daemon_too_old", "the daemon is too old for this router; update it"
                              + (". It cannot tell whether the command runs" if sent else ""))
            size = len(json.dumps(turn))
            status, answer = request("POST", "/v1/agent/turns", turn, ANSWER_LIMIT + size / 50_000)
            sent = True
            if answer.get("ok"):
                return None
            # With a `turn_id` these are the daemon's own words: nothing runs.
            known = "turn_id" in answer and answer.get("error") != "message_lookup_failed"
            if status is not None and (400 <= status < 500 or known):
                return failed("refused", answer.get("error"))
        if pause is not None:
            time.sleep(pause)
    if sent:
        return failed("unknown", f"nobody can tell whether the command runs: {answer.get('error')}")
    return failed("daemon_down", answer.get("error"))


def run_turn(turn: dict[str, Any]) -> dict[str, Any]:
    """Run one turn and wait for its end. Never raises: "ok" tells whether it went
    well, and then "reply" has the agent's words. Otherwise "error" and "kind" say
    what went wrong."""
    until = time.monotonic() + DAEMON_TIMEOUT
    refusal = start_turn(turn)
    if refusal:
        return refusal
    path = f"/v1/messages/{turn['message_id']}"
    rev, pauses = "", iter(PAUSES)
    while (left := until - time.monotonic()) > 0:
        held = min(HELD_SECONDS, int(left) + 1)
        status, message = request("GET", f"{path}?wait={held}&after={rev}", limit=held + ANSWER_LIMIT)
        if status == 200 and "state" in message:
            if message["state"] not in OPEN:
                return ended(message)
            pauses = iter(PAUSES)
            if message.get("rev") != rev:
                rev = message.get("rev")
                continue
            # A daemon that shuts down answers at once, again and again.
        elif status is not None and 400 <= status < 500:
            return failed("unknown", message.get("error"))
        time.sleep(next(pauses, PAUSES[-1]))
    late = f"no answer after {DAEMON_TIMEOUT:.0f}s"
    stopped = stop_turn(turn)
    if stopped is None:
        return failed("timeout", f"{late}, and the daemon could not be told to stop the turn. It may "
                      f"still run, or go on when the daemon is back, in session {turn['session_id']}. "
                      "Look there before you send the command again")
    if not stopped:
        # It has just ended by itself, or the answer to an earlier stop got lost.
        status, message = request("GET", path)
        if status == 200 and message.get("state") not in (None, "cancelled", *OPEN):
            return ended(message)
    return failed("timeout", f"{late}, so the turn was stopped")


def stop_turn(turn: dict[str, Any]) -> bool | None:
    """Stop the turn. False if there was nothing to stop, None if the daemon does not answer."""
    for pause in (*PAUSES, None):
        status, answer = request("POST", f"/v1/requests/{turn['message_id']}/cancel", {})
        if status == 200:
            return answer.get("ok") is not False
        if pause is not None:
            time.sleep(pause)
    return None


def ended(message: dict[str, Any]) -> dict[str, Any]:
    result = message.get("result") or {}
    if message["state"] != "done":
        return failed(message["state"], result.get("error") or message.get("reason"))
    text = result.get("text") or ""
    if result.get("truncated", True):
        text = max(text, text_in_session(message), key=len)
    return {"ok": True, "session_id": message.get("session_id"),
            "reply": text.strip() or "(the agent returned no text for this turn)",
            "usage": result.get("usage"), "wall_ms": result.get("wall_ms")}


def text_in_session(message: dict[str, Any]) -> str:
    """All that the agent said in this turn. A long result has only its end."""
    _, answer = request("GET", f"/v1/sessions/{message.get('session_id')}")
    entries = (answer.get("session") or {}).get("transcript") or []
    start, end = message.get("started_ms") or 0, message.get("finished_ms") or float("inf")
    texts = [entry["text"].removesuffix("\n") for entry in entries
             if entry.get("role") == "assistant" and entry.get("text")
             and start <= (entry.get("timestamp_ms") or 0) <= end]
    return "\n".join(texts)


def deliver_reply(channel: str | None, thread_ts: str | None, text: str) -> dict:
    """Route the agent's reply back to Slack over the shared transport.

    Imported lazily so deterministic runs and `--dry-run` never need a Slack
    token. If no channel is known we can't deliver — return a structured note so
    the caller (and any wrapping intake adapter) can decide what to do.
    """
    if not channel:
        return {"ok": False, "error": "no channel to deliver reply to",
                "kind": "no_destination"}
    sys.path.insert(0, str(COURIERS_ROOT))
    try:
        from transport.slack import Slack  # type: ignore[import-not-found]
    except Exception as e:  # noqa: BLE001
        return {"ok": False, "error": f"transport import failed: {e}",
                "kind": "transport_unavailable"}
    try:
        return Slack().post_message(channel, text=text, thread_ts=thread_ts)
    except Exception as e:  # noqa: BLE001
        return {"ok": False, "error": f"transport send failed: {e}",
                "kind": "transport_error"}


def load_registry() -> dict[str, dict[str, Any]]:
    """slash-command -> {courier, dir, mode, entry, command}."""
    table: dict[str, dict[str, Any]] = {}
    for manifest in sorted(COURIERS_ROOT.glob("*/courier.toml")):
        with manifest.open("rb") as fh:
            m = tomllib.load(fh)
        cdir = manifest.parent
        for cmd in m.get("commands", []):
            slash = cmd.get("slash")
            if not slash:
                continue
            table[slash] = {
                "courier": m.get("name", cdir.name),
                "dir": str(cdir),
                "mode": m.get("mode", "deterministic"),
                "entry": m.get("entry", "bin/courier"),
                "command": cmd,
            }
    return table


def cmd_list(_args):
    table = load_registry()
    if not table:
        print("(no courier.toml manifests found under couriers/)")
        return
    width = max(len(s) for s in table)
    for slash in sorted(table):
        e = table[slash]
        c = e["command"]
        print(f"{slash:<{width}}  [{e['mode']:^13}] {e['courier']:<14} {c.get('summary','')}")
        if c.get("usage"):
            print(f"{'':<{width}}  {'':15} {'':14} ↳ {c['usage']}")


def cmd_resolve(args):
    if not args:
        die("usage: router.py resolve <slash>")
    table = load_registry()
    hit = table.get(args[0])
    if not hit:
        die(f"no courier handles '{args[0]}'  (known: {', '.join(sorted(table)) or 'none'})")
    print(json.dumps({"ok": True, **hit}, indent=2))


def _split_router_args(args: list[str]) -> tuple[dict[str, Any], str | None, list[str]]:
    """Split intake-supplied router flags (before the slash) from courier args.

    Everything up to and including the slash command may carry router flags
    (`--dry-run`, `--channel`, `--thread-ts`, `--session-key`); everything AFTER
    the slash is the courier's own argv, passed through verbatim. This boundary
    is what keeps deterministic harness flags (e.g. `/ship --channel <id>`) from
    being swallowed by the router — those live after the slash.
    """
    opts: dict[str, Any] = {"dry": False, "channel": None,
                            "thread_ts": None, "session_key": None}
    valued = {"--channel": "channel", "--thread-ts": "thread_ts",
              "--session-key": "session_key"}
    i = 0
    while i < len(args):
        tok = args[i]
        if tok == "--dry-run":
            opts["dry"] = True
            i += 1
        elif tok in valued:
            if i + 1 >= len(args):
                die(f"{tok} needs a value")
            opts[valued[tok]] = args[i + 1]
            i += 2
        else:
            # First non-flag token is the slash command; the rest is courier argv.
            return opts, tok, args[i + 1:]
    return opts, None, []


def cmd_run(args):
    opts, slash, rest = _split_router_args(args)
    dry = opts["dry"]
    channel = opts["channel"]
    thread_ts = opts["thread_ts"]
    explicit_key = opts["session_key"]
    if not slash:
        die("usage: router.py run [--dry-run] [--channel <id>] [--thread-ts <ts>] "
            "[--session-key <k>] <slash> [args...]")
    table = load_registry()
    hit = table.get(slash)
    if not hit:
        die(f"no courier handles '{slash}'  (known: {', '.join(sorted(table)) or 'none'})")

    if hit["mode"] == "deterministic":
        entry = str(Path(hit["dir"]) / hit["entry"])
        sub = hit["command"].get("subcommand")
        argv = [entry] + ([sub] if sub else []) + rest
        if dry:
            print(json.dumps({"ok": True, "mode": "deterministic", "exec": argv}, indent=2))
            return
        sys.exit(subprocess.call(argv))

    # agentic: hand off to the daemon, scoped to the courier's dir, then route the
    # reply back over transport.
    prompt = hit["command"].get("prompt", "").strip()
    if rest:
        prompt = (prompt + "\n\nOperator args: " + " ".join(rest)).strip()

    # Stable session per Slack thread (spec §5) → daemon resumes context. The human
    # sees the readable key and the daemon gets the UUID; create_if_missing so the
    # first message in a thread reserves that id rather than erroring on the strict
    # resume path.
    skey = session_key(hit["courier"], channel, thread_ts, explicit_key)
    sid = session_id_for(skey)
    payload = {
        "cwd": hit["dir"],
        "prompt": prompt or f"Run {slash} with the given args.",
        "client_type": "surface-slack",
        "session_id": sid,
        "create_if_missing": True,
        # One id for this Slack message, whatever happens to the answers.
        "message_id": str(uuid.uuid4()),
        "on_restart": "resume",
    }
    if dry:
        print(json.dumps({"ok": True, "mode": "agentic",
                          "POST": f"{DAEMON_URL}/v1/agent/turns",
                          "session_key": skey, "session_id": sid,
                          "channel": channel, "thread_ts": thread_ts,
                          "body": payload}, indent=2))
        return

    result = run_turn(payload)
    if not result["ok"]:
        # Try to tell the operator in-thread so the failure isn't silent; either way
        # exit non-zero with a structured error.
        note = f":warning: courier `{slash}` got no answer from the agent: {result['error']}"
        delivered = deliver_reply(channel, thread_ts, note) if channel else {"ok": False}
        print(json.dumps({"ok": False, "kind": result["kind"],
                          "error": result["error"], "session_key": skey,
                          "reply_delivered": bool(delivered.get("ok"))}, indent=2),
              file=sys.stderr)
        sys.exit(1)

    delivered = deliver_reply(channel, thread_ts, result["reply"])
    print(json.dumps({
        "ok": True,
        "mode": "agentic",
        "session_key": skey,
        "session_id": result["session_id"],
        "reply": result["reply"],
        "reply_delivered": bool(delivered.get("ok")),
        "delivery": delivered if not delivered.get("ok") else {"ok": True},
        "usage": result["usage"],
        "wall_ms": result["wall_ms"],
    }, indent=2))


def die(msg: str, code: int = 1) -> NoReturn:
    print(json.dumps({"ok": False, "error": msg}), file=sys.stderr)
    sys.exit(code)


def main():
    if len(sys.argv) < 2:
        print(__doc__)
        return
    cmd, rest = sys.argv[1], sys.argv[2:]
    {"list": cmd_list, "resolve": cmd_resolve, "run": cmd_run}.get(cmd, lambda _a: die(
        f"unknown command '{cmd}' (try: list | resolve | run)"))(rest)


if __name__ == "__main__":
    main()
