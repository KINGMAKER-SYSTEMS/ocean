"""Voice glue: helper speech events -> pilot utterances, and a file-based
speech-to-text path that needs no microphone.

The STT engine is an external command (DESKTOP_PILOT_STT_CMD or --stt-cmd)
that receives the audio path and prints the transcript, so the stdlib-only
pilot never imports an ML library. With `serve` mode the command is started
once and fed one path per line on stdin, which keeps the model warm."""

import json
import os
import shlex
import subprocess
import threading
import time
from typing import Optional, Tuple

DEFAULT_STT_SCRIPT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "stt_faster_whisper.py")


def default_stt_cmd() -> Optional[str]:
    env = os.environ.get("DESKTOP_PILOT_STT_CMD")
    if env:
        return env
    py = "/opt/homebrew/bin/python3.13"
    if os.path.exists(py):
        return "%s %s --model tiny.en {path}" % (py, shlex.quote(DEFAULT_STT_SCRIPT))
    return None


class SttEngine(object):
    def __init__(self, cmd: str, serve: bool = False, timeout_s: float = 120.0):
        self.cmd = cmd
        self.serve = serve
        self.timeout_s = timeout_s
        self._proc = None
        self._lock = threading.Lock()

    def _argv(self, path: Optional[str]):
        argv = shlex.split(self.cmd)
        if path is None:
            return [a for a in argv if a != "{path}"]
        if any("{path}" in a for a in argv):
            return [a.replace("{path}", path) for a in argv]
        return argv + [path]

    def transcribe(self, path: str) -> Tuple[str, float]:
        t0 = time.monotonic()
        if self.serve:
            text = self._serve_one(path)
        else:
            r = subprocess.run(self._argv(path), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                               timeout=self.timeout_s)
            if r.returncode != 0:
                raise RuntimeError("stt failed (%d): %s" % (r.returncode, r.stderr.decode()[-400:]))
            text = r.stdout.decode("utf-8", "replace").strip()
        return text, (time.monotonic() - t0) * 1000

    def start(self):
        """Start the serve-mode process now so the model is loaded before the
        first utterance (the first transcription is otherwise cold)."""
        if self.serve:
            with self._lock:
                self._spawn()

    def _spawn(self):
        if self._proc is None or self._proc.poll() is not None:
            argv = self._argv(None) + ["--serve"]
            self._proc = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                          stderr=subprocess.DEVNULL)

    def _serve_one(self, path: str) -> str:
        with self._lock:
            self._spawn()
            self._proc.stdin.write((path + "\n").encode())
            self._proc.stdin.flush()
            line = self._proc.stdout.readline()
            if not line:
                raise RuntimeError("stt server exited")
            obj = json.loads(line)
            if obj.get("error"):
                raise RuntimeError(obj["error"])
            return obj.get("text", "").strip()

    def close(self):
        with self._lock:
            if self._proc is not None:
                try:
                    self._proc.stdin.close()
                    self._proc.wait(timeout=5)
                except Exception:
                    self._proc.kill()
                self._proc = None


# What a speech recogniser makes of a cough, a chair or a far-off voice. None of them is an instruction.
NOISE = {"", "you", "uh", "um", "hmm", "mm", "so", "bye", "great", "thank you", "thanks", "thank you very much"}
CASUAL = {"okay", "ok", "yeah"}      # an answer when something was asked, and nothing otherwise
ECHO_TAIL_S = 0.8          # our own voice is still in the room this long after it ends


class VoiceGlue(object):
    """Maps helper hearing events to the pilot. Runs on the helper reader
    thread, so it never calls deskd.call() itself."""

    def __init__(self, pilot, stt: Optional[SttEngine] = None):
        self.pilot = pilot
        self.stt = stt
        self._ours = False          # what is being heard now began while we were talking
        self._quiet_at = 0.0
        pilot.deskd.add_listener(self.on_event)

    def on_event(self, ev):
        name = ev.get("event")
        p = self.pilot
        if name == "speak_done":
            self._quiet_at = time.monotonic() + ECHO_TAIL_S
        elif name == "speech_start":
            # The microphone hears our own speakers: live, "Replaced by a new instruction" came back as
            # "Great.", replaced the task, and was said again, for as long as it was left running.
            self._ours = bool(p._speaking) or time.monotonic() < self._quiet_at
            p.emit("heard", text="", source="voice", final=False)
        elif name == "partial":
            txt = ev.get("text") or ""
            p.emit("heard", text=txt, source="voice", final=False)
            if p.cfg.captions:
                p._overlay("overlay.caption", text=txt[:200], role="user", ttl_ms=2000)
        elif name == "final":
            txt = (ev.get("text") or "").strip()
            if txt:
                threading.Thread(target=self._say, args=(txt, None, self._ours), daemon=True).start()
        elif name == "utterance" and self.stt is not None and ev.get("path"):
            threading.Thread(target=self._transcribe, args=(ev["path"], self._ours), daemon=True).start()

    def _transcribe(self, path, ours=False):
        try:
            text, ms = self.stt.transcribe(path)
        except Exception as e:
            self.pilot._set_error("speech-to-text failed: %s" % e)
            return
        if text:
            self._say(text, ms, ours)

    def _say(self, text, stt_ms, ours=False):
        from .loop import STOP_WORDS, PilotError, _norm_words
        words, p = _norm_words(text), self.pilot
        if words not in STOP_WORDS:     # "stop" is heard whatever else is going on
            review, task = getattr(p, "_review", None), getattr(p, "task", None)
            asked = (review is not None and not review.event.is_set()) or bool(task and task.waiting_answer)
            if ours or words in NOISE or (words in CASUAL and not asked):
                return None
        if p._speaking:
            p.deskd.notify("speak_stop", {})
        try:
            r = self.pilot.say(text, "voice")
            if stt_ms is not None:
                self.pilot.emit("caption", text=text, role="user", stt_ms=round(stt_ms, 1),
                                journal_only=False)
            return r
        except PilotError as e:
            self.pilot._caption("I'm stopped. Use resume to go on." if e.code == "stopped" else e.message,
                                "status")
