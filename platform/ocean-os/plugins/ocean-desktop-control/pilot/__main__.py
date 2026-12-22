"""Command line: `python3 -m pilot <command>` from the plugin directory."""

import argparse
import json
import os
import signal
import sys
import threading
import time

from .config import Config, default_deskd_argv, default_state_dir, resolve_models


def _socket_path(a) -> str:
    return a.socket or os.environ.get("DESKTOP_PILOT_SOCKET") or \
        os.path.join(a.state_dir or default_state_dir(), "pilot.sock")


def cmd_serve(a) -> int:
    from .deskd_client import DeskdClient
    from .journal import Journal
    from .loop import Pilot
    from .model import ModelClient
    from .server import ControlServer
    from .voice import SttEngine, VoiceGlue, default_stt_cmd

    cfg = Config()
    cfg.state_dir = a.state_dir or default_state_dir()
    cfg.socket_path = _socket_path(a)
    cfg.mode = a.mode
    cfg.vision_style = a.vision_style
    if a.max_steps:
        cfg.max_steps = a.max_steps
    cfg.max_candidates = a.max_candidates
    cfg.model_timeout_s = a.model_timeout
    cfg.speak = a.speak
    cfg.captions = not a.no_captions
    cfg.show_answers = a.no_captions
    cfg.steer = not a.no_steer
    if a.settle_ms is not None:
        cfg.settle_ms = max(30, min(1000, a.settle_ms))
    cfg.memory_file = os.path.expanduser(a.memory or "")
    cfg.skills_dirs = ([] if a.no_skills else [os.path.join(os.path.dirname(os.path.abspath(__file__)), "skills")]) + \
        [os.path.expanduser(d) for d in (a.skills or [])]
    cfg.speak_done = a.speak        # out loud only when asked: on a laptop's own speakers it heard itself and looped
    cfg.keep_frames = a.keep_frames
    if getattr(a, "no_notebook", False):
        cfg.notebook = False
    if getattr(a, "no_instant", False):
        cfg.instant = False
    if getattr(a, "think_always", False):
        cfg.think_always = True
    if getattr(a, "no_plan", False):
        cfg.plan_first = False
    if getattr(a, "earlier_steps", None) is not None:
        cfg.earlier_steps = max(0, min(80, a.earlier_steps))
    if getattr(a, "owl_image_turns", None) is not None:
        cfg.owl_image_turns = max(0, min(5, a.owl_image_turns))
    if getattr(a, "help_lookup", False):
        cfg.help_lookup = True
    if getattr(a, "help_fetch", False):
        cfg.help_fetch = True
    cfg.resume_after_idle_ms = a.resume_after_idle_ms
    m = resolve_models(a.model_url, a.model, a.vision_model_url, a.vision_model, a.model_peer)
    if not m["url"]:
        sys.stderr.write("pilot: no model endpoint. Give --model-url, set DESKTOP_PILOT_MODEL_URL, "
                         "or name a mesh peer with --model-peer / DESKTOP_PILOT_MODEL_PEER.\n")
        return 2
    api_key = os.environ.get("DESKTOP_PILOT_API_KEY")
    planner = ModelClient(m["url"], m["model"], api_key, cfg.model_timeout_s, cfg.model_total_timeout_s,
                          cfg.max_tokens)
    vision = None
    if m["vision_url"] or m["vision_model"]:
        vision = ModelClient(m["vision_url"] or m["url"], m["vision_model"] or m["model"], api_key,
                             cfg.model_timeout_s, cfg.model_total_timeout_s, cfg.max_tokens)
    argv = [a.deskd] if a.deskd else default_deskd_argv()
    if not argv and not a.deskd_socket:
        sys.stderr.write("pilot: no deskd helper found (build native/ or pass --deskd / DESKD_BIN).\n")
        return 2
    deskd = DeskdClient(argv=None if a.deskd_socket else argv, socket_path=a.deskd_socket,
                        stderr=sys.stderr).start()
    journal = Journal(cfg.state_dir)
    try:
        journal.prune(cfg.retain_tasks, cfg.retain_days)
    except OSError as e:
        sys.stderr.write("pilot: could not prune old task journals: %s\n" % e)
    pilot = Pilot(cfg, deskd, planner, vision, journal)
    sight_url = a.sight_url or os.environ.get("DESKTOP_PILOT_SIGHT_URL")
    sight_model = a.sight_model or os.environ.get("DESKTOP_PILOT_SIGHT_MODEL")
    if sight_url and sight_model:
        cfg.sight_family = a.sight_family or os.environ.get("DESKTOP_PILOT_SIGHT_FAMILY") or "qwen"
        pilot.sight = ModelClient(sight_url, sight_model, None, 30.0, 45.0, 160)
        if (pilot.sight.scheme, pilot.sight.host) == (planner.scheme, planner.host):
            pilot.sight.api_key = api_key       # the key is the planner's: no other server is shown it
        # one model for both jobs: it can look at the picture while it decides
        one = (planner.host, planner.port, planner.base_path, planner.model) == \
            (pilot.sight.host, pilot.sight.port, pilot.sight.base_path, pilot.sight.model)
        cfg.planner_sees = one and not a.no_planner_sees
        backup_url = a.backup_sight_url or os.environ.get("DESKTOP_PILOT_BACKUP_SIGHT_URL")
        backup_model = a.backup_sight_model or os.environ.get("DESKTOP_PILOT_BACKUP_SIGHT_MODEL")
        if backup_url and backup_model:
            pilot.backup_sight = ModelClient(backup_url, backup_model, None, 15.0, 30.0, 160)
            if a.backup_after is not None:
                cfg.backup_after_s = a.backup_after
    sys.stderr.write("pilot: eyes: %s%s\n" % (
        "none, it cannot look at the screen (set --sight-url and --sight-model)" if pilot.sight is None and vision is None
        else "%s%s" % ((pilot.sight or vision).model, ", in the planner's own request" if cfg.planner_sees else ""),
        "" if pilot.backup_sight is None else "; backup eyes %s after %.1fs" % (pilot.backup_sight.model, cfg.backup_after_s)))
    pilot.start()
    stt_cmd = a.stt_cmd or default_stt_cmd()
    glue = VoiceGlue(pilot, SttEngine(stt_cmd, serve=True) if stt_cmd else None)
    if glue.stt is not None and a.listen and a.listen_engine == "pcm":
        glue.stt.start()   # keep the recogniser warm only when we will need it
    if a.listen:
        try:
            deskd.call("listen.start", {"engine": a.listen_engine})
            pilot._listening = True
            pilot._set_state("idle")
        except Exception as e:
            sys.stderr.write("pilot: listen.start failed: %s\n" % e)
    srv = ControlServer(pilot, cfg.resolved_socket()).start()
    sys.stderr.write("pilot: serving on %s (model %s via %s)\n" % (cfg.resolved_socket(), planner.model,
                                                                    m["source"]))
    done = threading.Event()
    signal.signal(signal.SIGINT, lambda *_: done.set())
    signal.signal(signal.SIGTERM, lambda *_: done.set())
    while not done.is_set() and not srv.stopped.is_set() and not deskd.closed.is_set():
        done.wait(0.5)
    srv.close()
    pilot.shutdown()
    if glue.stt:
        glue.stt.close()
    deskd.close()
    return 0


def _client(a):
    from .server import ControlClient
    return ControlClient(_socket_path(a))


def _print(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def _wait_done(c, task_id, timeout):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        ev = c.next_event(timeout=max(0.1, deadline - time.monotonic()))
        if ev is None:
            continue
        if ev.get("task_id") not in (None, task_id) and ev.get("event") != "task_done":
            continue
        if ev.get("event") == "caption" and ev.get("task_id") == task_id and ev.get("role") == "assistant":
            sys.stderr.write("  %s\n" % ev.get("text"))
        if ev.get("event") == "state" and ev.get("detail") == "waiting for your answer" \
                and ev.get("task_id") == task_id:
            _print({"waiting_for_answer": True, "task_id": task_id})
            return 0
        if ev.get("event") == "task_done" and ev.get("task_id") == task_id:
            _print({"task_id": task_id, "ok": ev.get("ok"), "summary": ev.get("summary"),
                    "steps": ev.get("steps"), "ms": ev.get("ms"),
                    "first_action_ms": ev.get("first_action_ms"), "ack_ms": ev.get("ack_ms")})
            return 0 if ev.get("ok") else 1
    _print({"timeout": True, "task_id": task_id})
    return 3


def _req(a, method, params=None):
    c = _client(a)
    r = c.request(method, params)
    c.close()
    _print(r.get("result") if "result" in r else r)
    return 0 if "result" in r else 1


def cmd_say(a) -> int:
    c = _client(a)
    r = c.request("say", {"text": a.text, "source": a.source})
    if "error" in r:
        _print(r)
        return 1
    _print(r["result"])
    if a.wait:
        return _wait_done(c, r["result"]["task_id"], a.timeout)
    return 0


def cmd_continue(a) -> int:
    c = _client(a)
    r = c.request("continue", {"task_id": a.task_id, "text": a.text, "source": a.source})
    if "error" in r:
        _print(r)
        return 1
    _print(r["result"])
    if a.wait:
        return _wait_done(c, r["result"]["task_id"], a.timeout)
    return 0


def cmd_watch(a) -> int:
    c = _client(a)
    c.request("status")
    try:
        while True:
            ev = c.next_event(timeout=1.0)
            if ev is not None:
                _print(ev)
    except KeyboardInterrupt:
        return 0


def cmd_hear(a) -> int:
    from .voice import SttEngine, default_stt_cmd
    cmd = a.stt_cmd or default_stt_cmd()
    if not cmd:
        sys.stderr.write("pilot: no STT command (set DESKTOP_PILOT_STT_CMD or --stt-cmd)\n")
        return 2
    text, ms = SttEngine(cmd).transcribe(os.path.abspath(a.audio))
    out = {"text": text, "stt_ms": round(ms, 1)}
    if a.no_send:
        _print(out)
        return 0
    c = _client(a)
    r = c.request("say", {"text": text, "source": "voice"})
    out.update(r.get("result") or {"error": r.get("error")})
    _print(out)
    if a.wait and "result" in r:
        return _wait_done(c, r["result"]["task_id"], a.timeout)
    return 0 if "result" in r else 1


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(prog="python3 -m pilot")
    ap.add_argument("--socket", help="pilot control socket (env DESKTOP_PILOT_SOCKET)")
    ap.add_argument("--state-dir", help="state directory (env DESKTOP_PILOT_STATE_DIR)")
    sub = ap.add_subparsers(dest="cmd")

    s = sub.add_parser("serve")
    s.add_argument("--deskd", help="helper binary (env DESKD_BIN, default native/.build/*/deskd)")
    s.add_argument("--deskd-socket", help="connect to a running helper's socket instead")
    s.add_argument("--model-url")
    s.add_argument("--model")
    s.add_argument("--sight-url", help="OpenAI-compatible endpoint of a local screen-pointing model, used "
                                       "only to find something the element list does not show")
    s.add_argument("--sight-model")
    s.add_argument("--backup-sight-url", help="OpenAI-compatible endpoint of a second screen model, asked a look the "
                                              "main one has not begun to answer in time (env DESKTOP_PILOT_BACKUP_SIGHT_URL)")
    s.add_argument("--backup-sight-model", help="its model name (env DESKTOP_PILOT_BACKUP_SIGHT_MODEL); the look prompts "
                                                "are the Qwen3-VL family's, boxes in 0..1000 of the picture")
    s.add_argument("--backup-after", type=float, help="seconds to wait for the main screen model to begin (default 4)")
    s.add_argument("--no-planner-sees", action="store_true",
                   help="when the planner and the screen-pointing model are the same model, do not put the front "
                        "window's picture in the planner's own request")
    s.add_argument("--sight-family", choices=("qwen", "holo2", "guiowl", "tars"))
    s.add_argument("--vision-model-url")
    s.add_argument("--vision-model")
    s.add_argument("--model-peer", help="name of a peer in Ocean's mesh configuration")
    s.add_argument("--mode", choices=("ax", "vision", "auto"), default="auto")
    s.add_argument("--vision-style", choices=("auto", "generic", "tars", "owl"), default="auto",
                   help="reply format of the vision model (auto: by model name)")
    s.add_argument("--max-steps", type=int, default=None, help="steps before a task is stopped (default 150)")
    s.add_argument("--max-candidates", type=int, default=120)
    s.add_argument("--model-timeout", type=float, default=20.0)
    s.add_argument("--resume-after-idle-ms", type=int, default=1500)
    s.add_argument("--speak", action="store_true", help="say replies out loud (they are always shown as captions)")
    s.add_argument("--settle-ms", type=int, help="how long the screen must be still before the next look (default 150)")
    s.add_argument("--memory", help="a Markdown file it keeps lasting facts about you in, and reads before each request")
    s.add_argument("--skills", action="append", help="a folder of your own skills (SKILL.md files); may be given more than once")
    s.add_argument("--no-steer", action="store_true", help="stop and think again at anything said while it works")
    s.add_argument("--no-skills", action="store_true", help="leave out the general skills that come with it")
    s.add_argument("--no-captions", action="store_true", help="show only questions and failures on screen")
    s.add_argument("--keep-frames", action="store_true")
    s.add_argument("--no-notebook", action="store_true",
                   help="neither recall what earlier tasks on this Mac taught nor learn from this run")
    s.add_argument("--owl-image-turns", type=int, default=None,
                   help="earlier screenshots replayed to a GUI-Owl acting model (default 2; fewer is faster)")
    s.add_argument("--think-always", action="store_true",
                   help="let the planner reason before every reply, not only when stuck (slower)")
    s.add_argument("--help-lookup", action="store_true",
                   help="read this Mac's own help books for how an app does a task, as hints for the planner")
    s.add_argument("--help-fetch", action="store_true",
                   help="with --help-lookup: also fetch a help topic's page from Apple's help site (sends only the book and topic id)")
    s.add_argument("--earlier-steps", type=int, default=None,
                   help="lines of the task's own earlier steps shown with every look (default 36; 0 shows only the last six)")
    s.add_argument("--no-plan", action="store_true",
                   help="do not think a long goal through before the first step (faster to start, worse at long tasks)")
    s.add_argument("--no-instant", action="store_true",
                   help="ask the planner even for one plain command (open an app, scroll, press a key)")
    s.add_argument("--listen", action="store_true", help="open the microphone through the helper")
    s.add_argument("--listen-engine", default="apple", choices=("apple", "pcm"))
    s.add_argument("--stt-cmd")
    s.set_defaults(fn=cmd_serve)

    s = sub.add_parser("say")
    s.add_argument("text")
    s.add_argument("--source", default="text", choices=("text", "voice", "agent"))
    s.add_argument("--wait", action="store_true")
    s.add_argument("--timeout", type=float, default=600)
    s.set_defaults(fn=cmd_say)

    for name in ("stop", "resume", "status", "tasks"):
        s = sub.add_parser(name)
        s.set_defaults(fn=lambda a, n=name: _req(a, n))
    s = sub.add_parser("decide")
    s.add_argument("decision", choices=("allow", "deny"))
    s.set_defaults(fn=lambda a: _req(a, "decide", {"decision": a.decision}))
    s = sub.add_parser("history")
    s.add_argument("task_id", nargs="?")
    s.add_argument("--limit", type=int, default=200)
    s.set_defaults(fn=lambda a: _req(a, "history", {"task_id": a.task_id, "limit": a.limit}))
    s = sub.add_parser("continue")
    s.add_argument("task_id")
    s.add_argument("text")
    s.add_argument("--source", default="text", choices=("text", "voice", "agent"))
    s.add_argument("--wait", action="store_true")
    s.add_argument("--timeout", type=float, default=600)
    s.set_defaults(fn=cmd_continue)
    s = sub.add_parser("watch")
    s.set_defaults(fn=cmd_watch)
    s = sub.add_parser("shutdown")
    s.set_defaults(fn=lambda a: _req(a, "shutdown"))
    s = sub.add_parser("hear")
    s.add_argument("audio")
    s.add_argument("--stt-cmd")
    s.add_argument("--no-send", action="store_true", help="only print the transcript")
    s.add_argument("--wait", action="store_true")
    s.add_argument("--timeout", type=float, default=600)
    s.set_defaults(fn=cmd_hear)

    a = ap.parse_args(argv)
    if not getattr(a, "fn", None):
        ap.print_help()
        return 2
    return a.fn(a)


if __name__ == "__main__":
    sys.exit(main())
