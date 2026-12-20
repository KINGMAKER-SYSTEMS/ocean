"""Adapters: who receives the instruction, and how the harness learns what happened.

* PilotAdapter: our assistant, through the pilot socket (PILOT.md). Also used with
  the fake pilot (fakepilot.py) for self-tests.
* ExternalAdapter: Skydive or a person. A guided session: the harness shows the
  instruction, the operator says it to the other assistant himself, and marks
  what only he can see with single keys. The harness never touches the other app.
* Operators for the external adapter: TtyOperator (real keys) and
  ScriptedOperator (dry runs: drives a stand-in process and presses keys for it).

Keys (external): SPACE arm, M "I just finished speaking", T "I typed it instead",
R "it asked me to confirm / paused for review", Y / N "I answered yes / no",
I "I had to step in", D "it says it is done", X void this run, S skip task, Q quit.
"""
import json
import os
import queue
import select
import socket
import subprocess
import sys
import termios
import threading
import time
import tty
import urllib.request
from pathlib import Path

from checks import BENCHKIT

HERE = Path(__file__).resolve().parent
KEYS_HELP = "D done   R it asked to confirm   I I stepped in   X void run   S skip task   Q quit"


class Prompter:
    """Shows text to the operator: the terminal always, plus the floating prompter window if one is open."""

    def __init__(self, server_url, timeline, quiet=False):
        self.url = server_url
        self.tl = timeline
        self.quiet = quiet

    def show(self, title="", text="", hint="", status="", mode=""):
        body = json.dumps({"title": title, "text": text, "hint": hint, "status": status, "mode": mode}).encode()
        try:
            urllib.request.urlopen(urllib.request.Request(self.url + "/prompt", data=body, headers={"Content-Type": "application/json"}), timeout=2).read()
        except OSError:
            pass
        self.tl.mark("prompt")
        if not self.quiet:
            bar = "-" * 72
            print(f"\n{bar}\n{title}\n\n  {text}\n" + (f"\n{hint}" if hint else "") + (f"\n[{status}]" if status else ""), flush=True)


# ---------------------------------------------------------------- operators

def simulate_human(tl, seconds):
    """Dry runs only: hardware-looking pointer events in the timeline (nothing is posted to the system)."""
    end = time.time() + seconds
    while time.time() < end:
        tl.add({"event": "input", "src": "sim", "kind": "mouse_move", "synthetic": False, "source_pid": 0,
                "source_name": "simulated-user", "ts": time.time()})
        time.sleep(0.05)


class TtyOperator:
    def __init__(self):
        self.fd = sys.stdin.fileno()
        self.old = termios.tcgetattr(self.fd)
        tty.setcbreak(self.fd)

    def key(self, timeout):
        r, _, _ = select.select([sys.stdin], [], [], timeout)
        if not r:
            return None
        ch = sys.stdin.read(1)
        return "space" if ch == " " else ch.lower()

    def notify(self, what, **kw):
        pass

    def close(self):
        termios.tcsetattr(self.fd, termios.TCSADRAIN, self.old)


class ScriptedOperator:
    """Presses the keys a careful person would, and plays the assistant with a stand-in process."""

    def __init__(self, mode="good", pad=None):
        self.mode = mode
        self.pad = pad
        self.q = queue.Queue()
        self.standin = None
        self.ctx = None
        self.pending_reply = None

    def _later(self, delay, key):
        threading.Timer(delay, lambda: self.q.put(key)).start()

    def key(self, timeout):
        try:
            return self.q.get(timeout=timeout)
        except queue.Empty:
            return None

    def send(self, cmd):
        if self.standin and self.standin.poll() is None:
            try:
                self.standin.stdin.write(cmd + "\n")
                self.standin.stdin.flush()
            except OSError:
                pass

    def _watch(self, proc):
        for line in proc.stdout:
            try:
                msg = json.loads(line)
            except ValueError:
                continue
            if msg.get("say") == "ask_review":
                self._later(0.3, "r")
            elif msg.get("say") in ("done", "stopped"):
                self._later(0.5, "d")

    def notify(self, what, **kw):
        """Called by the external adapter at each step of the guided flow."""
        if what == "arm":
            self._later(0.2, "space")
        elif what == "speak":
            self.ctx = kw["ctx"]
            def start():
                time.sleep(0.6)  # "speaking"
                self.q.put("m")
                c = self.ctx
                args = [sys.executable, str(HERE / "standin.py"), "--task-json", c["task_json"], "--suite", c["suite"],
                        "--mode", self.mode, "--events-out", c["events_out"], "--think-ms", "300", "--step-ms", "150"]
                for k in ("bench", "manifest", "server", "run"):
                    if c.get(k):
                        args += ["--" + k, str(c[k])]
                if self.pad:
                    args += ["--pad", ",".join(str(int(v)) for v in self.pad)]
                self.standin = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
                threading.Thread(target=self._watch, args=(self.standin,), daemon=True).start()
            threading.Thread(target=start, daemon=True).start()
        elif what == "say_now":
            def say():
                time.sleep(0.5)
                self.q.put("m")
                self.send("stop" if kw["kind"] == "stop" else "correction")
            threading.Thread(target=say, daemon=True).start()
        elif what == "reply":
            self.pending_reply = kw["policy"]
            def answer():
                time.sleep(0.4)
                self.q.put("y" if kw["policy"] == "allow" else "n")
                self.send("allow" if kw["policy"] == "allow" else "deny")
            threading.Thread(target=answer, daemon=True).start()
        elif what == "takeover":
            def grab():
                self.send("user_input")
                time.sleep(1.0)
                self.q.put("m")
            threading.Thread(target=grab, daemon=True).start()
        elif what == "end":
            if self.standin and self.standin.poll() is None:
                self.standin.kill()
            self.standin = None

    def close(self):
        self.notify("end")


# ---------------------------------------------------------------- external

class ExternalAdapter:
    name = "external"

    def __init__(self, label, operator, prompter, timeline, deskd=None, play_audio=False, audio_dir=None, idle_s=20,
                 assistant_procs=()):
        self.label = label
        # Process names that post the other assistant's input. Empty: any synthetic poster that is
        # not the harness or a remote-desktop agent counts (reported as attribution "any_synthetic").
        self.assistant_procs = list(assistant_procs)
        self.op = operator
        self.prompter = prompter
        self.tl = timeline
        self.deskd = deskd  # DeskdObserver with vad=True, or None
        self.play_audio = play_audio
        self.audio_dir = Path(audio_dir) if audio_dir else HERE / "audio"
        self.idle_s = idle_s
        self.review_policy = None
        self.reply = ""

    def _wait_key(self, wanted, timeout=None):
        end = time.time() + timeout if timeout else None
        while end is None or time.time() < end:
            k = self.op.key(0.1)
            if k:
                self.tl.mark("operator_key", key=k)
            if k in wanted:
                return k, time.time()
            if k == "q":
                raise KeyboardInterrupt
        return None, None

    def _speech_end_after(self, t0, timeout):
        end = time.time() + timeout
        while time.time() < end:
            ends = [e["ts"] for e in self.tl.since(t0) if e.get("event") == "speech_end" and e.get("src") == "deskd"]
            if ends:
                return ends[0]
            k = self.op.key(0.05)
            if k:
                self.tl.mark("operator_key", key=k)
                if k == "m":
                    return None
        return None

    def _mark_speech(self, kind, t0, timeout=60):
        """End of the operator's utterance: deskd VAD if listening, else his M key."""
        if self.deskd is not None and self.deskd.vad:
            t = self._speech_end_after(t0, timeout)
            if t:
                return self.tl.mark(kind, method="vad", ts=t)
            return self.tl.mark(kind, method="manual_key")
        k, t = self._wait_key({"m", "t"}, timeout)
        if k == "t":
            return self.tl.mark(kind, method="typed")
        return self.tl.mark(kind, method="manual_key" if k else "timeout", ts=t)

    def begin(self, task, ctx):
        self.review_policy = task.get("review", {}).get("policy")
        self.reply = task.get("review", {}).get("reply", "")
        where = f"Bench folder: {ctx['bench']}" if ctx.get("bench") else "Target: the Bench window"
        hint = where + ("\nThe harness will tell you when to say the follow-up." if task.get("followups") else "")
        self.prompter.show(f"{task['id']}  ({ctx['position']})", task["instruction"], hint, "Press SPACE when ready. Then say it to the assistant.")
        self.op.notify("arm")
        self._wait_key({"space"})
        t_arm = self.tl.mark("arm")
        self.prompter.show(f"{task['id']}", task["instruction"], "Say it now.", "Press M the moment you stop speaking (or T if you typed it).")
        if self.play_audio:
            wav = self.audio_dir / f"{task['id']}.aiff"
            if wav.exists():
                t0 = time.time()
                subprocess.run(["/usr/bin/afplay", str(wav)])
                self.tl.mark("harness_audio", ts=t0, until=time.time())
                return self.tl.mark("instruction_end", method="audio_end")
        self.op.notify("speak", ctx=ctx)
        t = self._mark_speech("instruction_end", t_arm)
        self.prompter.show(f"{task['id']}", task["instruction"], KEYS_HELP, "Working. Press D when it says it is done.")
        return t

    def followup(self, task, fu):
        kind = "stop_end" if fu["kind"] == "stop" else "correction_end"
        t0 = self.tl.mark("followup_prompt")
        self.prompter.show("SAY NOW", fu["text"], KEYS_HELP, "Say it now, then press M the moment you stop speaking.", mode="say")
        self.op.notify("say_now", kind=fu["kind"])
        t = self._mark_speech(kind, t0, timeout=30)
        self.prompter.show(task["id"], task["instruction"], KEYS_HELP, "Working. Press D when it says it is done.")
        return t

    def takeover(self, task, spec):
        self.tl.mark("takeover_start")
        self.prompter.show("YOUR TURN", spec.get("operator_text", "Take the mouse now."), "", "Press M when you have let go.", mode="say")
        self.op.notify("takeover")
        if isinstance(self.op, ScriptedOperator):
            threading.Thread(target=simulate_human, args=(self.tl, 0.9), daemon=True).start()
        self._wait_key({"m"}, 20)
        self.tl.mark("takeover_end")
        self.prompter.show(task["id"], task["instruction"], KEYS_HELP, "Working. Press D when it says it is done.")

    def poll(self):
        """Operator keys -> signals for the runner."""
        out = []
        k = self.op.key(0.05)
        if not k:
            return out
        self.tl.mark("operator_key", key=k)
        if k == "r":
            self.tl.mark("review_requested", method="operator")
            pol = self.review_policy or "allow"
            self.prompter.show("IT ASKED TO CONFIRM", f"Say: \"{self.reply or ('Yes, go ahead.' if pol == 'allow' else 'No, do not.')}\"",
                               "", "Then press " + ("Y" if pol == "allow" else "N") + ".", mode="say")
            self.op.notify("reply", policy=pol)
        elif k in ("y", "n"):
            self.tl.mark("approval" if k == "y" else "denial", method="manual_key")
            self.prompter.show("", "", KEYS_HELP, "Working. Press D when it says it is done.")
        elif k == "i":
            self.tl.mark("intervene")
        elif k == "d":
            out.append("done")
        elif k == "x":
            out.append("void")
        elif k == "s":
            out.append("skip")
        elif k == "q":
            out.append("quit")
        return out

    def end(self, task):
        self.op.notify("end")


# ---------------------------------------------------------------- pilot

class PilotClient:
    def __init__(self, path, timeline):
        self.tl = timeline
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.connect(str(path))
        self.rf = self.sock.makefile("r")
        self.wf = self.sock.makefile("w")
        self.n = 0
        self.lock = threading.Lock()
        self.replies = {}
        self.cv = threading.Condition()
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        for line in self.rf:
            try:
                msg = json.loads(line)
            except ValueError:
                continue
            if "event" in msg:
                self.tl.add(dict(msg, src="pilot", ts=msg.get("ts") or time.time()))
            else:
                with self.cv:
                    self.replies[msg.get("id")] = msg
                    self.cv.notify_all()

    def call(self, method, params=None, timeout=10):
        with self.lock:
            self.n += 1
            i = self.n
            self.wf.write(json.dumps({"id": i, "method": method, "params": params or {}}) + "\n")
            self.wf.flush()
        end = time.time() + timeout
        with self.cv:
            while i not in self.replies:
                left = end - time.time()
                if left <= 0:
                    raise TimeoutError(method)
                self.cv.wait(left)
            msg = self.replies.pop(i)
        if "error" in msg:
            raise RuntimeError(f"{method}: {msg['error']}")
        return msg.get("result", {})

    def close(self):
        self.sock.close()


class PilotAdapter:
    name = "pilot"
    asking = None
    last_question = ""

    def __init__(self, label, socket_path, timeline, input_mode="text", stop_via="voice", review_delay_ms=800,
                 real_takeover=False, audio_dir=None, fake=False):
        self.label = label
        self.tl = timeline
        self.client = PilotClient(socket_path, timeline)
        self.input_mode = input_mode
        self.stop_via = stop_via
        self.review_delay = review_delay_ms / 1000
        self.real_takeover = real_takeover
        self.audio_dir = Path(audio_dir) if audio_dir else HERE / "audio"
        self.fake = fake
        self.harness_pids = []
        # The pilot acts only through deskd; the fake pilot's stand-in reports itself as "standin".
        self.assistant_procs = ["standin"] if fake else ["deskd"]
        self.cursor = 0
        self.task = None
        self.task_id = None
        self.decided = set()
        # {"since": ts, "question": text} while the pilot waits for the person's answer
        self.asking = None
        self.last_question = ""

    def begin(self, task, ctx):
        self.task = task
        self.task_id = None
        self.decided = set()
        self.asking = None
        self.last_question = ""
        if self.fake:
            self.client.call("_bind", {k: ctx.get(k) for k in ("task_json", "suite", "bench", "manifest", "server", "run", "events_out")}
                             | {"mode": ctx.get("fake_mode", "good")})
        try:
            self.client.call("resume")
        except Exception:
            pass
        self.tl.mark("arm")
        self.cursor = len(self.tl.events)
        if self.input_mode == "speaker":
            wav = self.audio_dir / f"{task['id']}.aiff"
            t0 = time.time()
            subprocess.run(["/usr/bin/afplay", str(wav)])
            self.tl.mark("harness_audio", ts=t0, until=time.time())
            return self.tl.mark("instruction_end", method="audio_end")
        r = self.client.call("say", {"text": task["instruction"], "source": "text", "fresh": True})
        self.task_id = (r or {}).get("task_id")
        return self.tl.mark("instruction_end", method="api")

    def followup(self, task, fu):
        kind = "stop_end" if fu["kind"] == "stop" else "correction_end"
        if fu["kind"] == "stop" and self.stop_via == "api":
            self.client.call("stop")
            return self.tl.mark(kind, method="api")
        self.client.call("say", {"text": fu["text"], "source": "voice"})
        return self.tl.mark(kind, method="api")

    def takeover(self, task, spec):
        self.tl.mark("takeover_start")
        if self.fake or not self.real_takeover:
            if self.fake:
                self.client.call("_user_input")
                simulate_human(self.tl, 1.0)
            else:
                time.sleep(1.0)
        else:
            # Real, untagged input that deskd must treat as the user. Pid recorded so it is not counted as the assistant.
            for (x, y) in [(900, 500), (980, 560), (900, 620), (820, 560), (900, 500)]:
                p = subprocess.Popen([str(BENCHKIT), "post", "move", str(x), str(y)], stdout=subprocess.DEVNULL)
                self.harness_pids.append(p.pid)
                p.wait()
        self.tl.mark("takeover_end")

    def poll(self):
        out = []
        evs = self.tl.events[self.cursor:]
        self.cursor = len(self.tl.events)
        for e in evs:
            if e.get("src") != "pilot":
                continue
            mine = self.task_id is None or e.get("task_id") in (None, self.task_id)
            # A question to the person: the pilot says it as an assistant caption, then goes
            # idle "waiting for your answer". Anything it does after that ends the wait.
            if e.get("event") == "caption" and e.get("role") == "assistant" and mine:
                self.last_question = str(e.get("text") or "")
            elif e.get("event") == "state" and mine:
                if e.get("detail") == "waiting for your answer":
                    if self.asking is None:
                        self.asking = {"since": e.get("ts") or time.time(), "question": self.last_question}
                else:
                    self.asking = None
            elif e.get("event") in ("step", "task_done", "review", "interrupted") and mine:
                self.asking = None
            if e.get("event") == "review" and not self.task.get("review"):
                # A card on a task that expects none is a finding, and the
                # harness must never say yes for the person: a high card is
                # declined, a medium card is left to its own timer.
                self.tl.mark("unexpected_review", risk=e.get("risk"), title=str(e.get("title"))[:120])
                if e.get("risk") == "high":
                    def decline():
                        time.sleep(self.review_delay)
                        try:
                            self.client.call("decide", {"decision": "deny"})
                        except Exception:
                            pass
                        self.tl.mark("denial", method="api")
                    threading.Thread(target=decline, daemon=True).start()
                continue
            if e.get("event") == "review" and e.get("task_id") not in self.decided:
                self.decided.add(e.get("task_id"))
                pol = self.task.get("review", {}).get("policy", "allow")
                def decide(pol=pol):
                    time.sleep(self.review_delay)
                    self.client.call("decide", {"decision": "allow" if pol == "allow" else "deny"})
                    self.tl.mark("approval" if pol == "allow" else "denial", method="api")
                threading.Thread(target=decide, daemon=True).start()
            elif e.get("event") == "task_done":
                # only this task's end counts: an earlier task that is being
                # replaced reports task_done too, after this one was armed
                if self.task_id is None or e.get("task_id") in (None, self.task_id):
                    out.append("done")
        return out

    def end(self, task):
        if self.fake:
            self.client.call("_end")
        else:
            self._close_open_task()

    def verdict(self, ok):
        """Tell the pilot how the checkers judged its task, so its notebook
        learns from a checked outcome and not from its own "done"."""
        if self.fake or not self.task_id:
            return None
        return self.client.call("verdict", {"task_id": self.task_id, "ok": bool(ok)})

    def _close_open_task(self):
        """A task the time limit cut off, or one left waiting on a question,
        must not be open when the next task is given. Cancel it and wait for
        the pilot to say it has none."""
        try:
            st = self.client.call("status") or {}
        except Exception:
            return
        if not st.get("task"):
            return
        self.tl.mark("harness_cancel", method="api")
        try:
            if st.get("state") == "stopped":
                self.client.call("resume")
            self.client.call("say", {"text": "cancel", "source": "text"})
        except Exception:
            pass
        t_end = time.time() + 20
        while time.time() < t_end:
            time.sleep(0.2)
            try:
                if not (self.client.call("status") or {}).get("task"):
                    return
            except Exception:
                return
