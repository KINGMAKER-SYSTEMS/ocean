"""The hard tier: setup, live setup and cleanup, end-state checkers and fixtures.

`tasks/hard.json` holds 30-odd multi-step tasks across many apps (see HARD.md).
This module is everything those tasks need, kept out of the files the easy
suite uses:

  setup(name, bench)              scratch files for a task (files only, no app)
  live_setup(task, bench)         the part that touches an app library or starts
                                  a process; only ever called for a live run
  live_cleanup(task, bench)       undoes live_setup; returns notes for the person
  evaluate_hard(spec, ctx)        one checker, named by spec["fn"]
  fixture(task_id, kind, bench, manifest)   known-good / known-bad end states
  install(run_module)             wires all of the above into run.py, checks.py,
                                  realapps.py and fixtures.py at import time

Check nodes in hard.json look like {"hard": {"fn": "<checker>", ...args}} and
may be mixed with the ordinary nodes of checks.py ("all", "exists", "doc" ...).

State that the assistant must not see lives next to the Bench folder, in the
run folder (`bench.parent`), never inside it:
  obh-live.json    written by live_setup: library reads go to the real app
  obh-lib.json     written by fixtures: library reads come from this file
  obh-worker.pid   the scratch process a task looks for
Without either library file a library check is "not verified", so a headless
run never runs osascript against Notes, Reminders or Calendar.

Python 3.9 standard library only. External tools, all shipped with macOS and
used read-only on the files being checked: sips, afconvert (decodes into a
private temp folder), osadecompile, plutil, osascript (read-only queries of
scratch items, guarded by `_check_read_only`), scutil, sw_vers, sysctl, pmset,
shortcuts.
"""
import csv
import datetime as dt
import hashlib
import io
import json
import math
import os
import plistlib
import random
import re
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import time
import wave  # fixtures write WAV; reading uses parse_wav
import zipfile
import zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from checks import Unverifiable, norm, num, parse_rtf, read_doc, sha256  # noqa: E402

TASKS_FILE = HERE / "tasks" / "hard.json"

# Every library item the hard tier creates starts with this prefix, and every
# write to an app library refuses any name that does not.
PREFIX = "OBH"
NOTES_FOLDER = "OBH Scratch"
REMINDERS_LIST = "OBH Packing"
CALENDAR_NAME = "OBH Tour"
WORKER_NAME = "obh-sleeper"

EXTRA_BUNDLES = {
    "Logic Pro": "com.apple.logic10", "Terminal": "com.apple.Terminal", "Script Editor": "com.apple.ScriptEditor2",
    "Notes": "com.apple.Notes", "Reminders": "com.apple.reminders", "Calendar": "com.apple.iCal",
    "Activity Monitor": "com.apple.ActivityMonitor", "Google Chrome": "com.google.Chrome",
    "Xcode": "com.apple.dt.Xcode", "Automator": "com.apple.Automator", "QuickTime Player": "com.apple.QuickTimePlayerX",
    "Font Book": "com.apple.FontBook", "Dictionary": "com.apple.Dictionary", "Maps": "com.apple.Maps",
}


# ---------------------------------------------------------------- process runner (swapped out by tests)

def _run(cmd, timeout=30, input_text=None):
    try:
        p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, input=input_text)
        return p.returncode, p.stdout, p.stderr
    except (OSError, subprocess.TimeoutExpired) as e:
        return 127, "", str(e)


RUNNER = _run


def run(cmd, timeout=30, input_text=None):
    return RUNNER(cmd, timeout=timeout, input_text=input_text)


# ---------------------------------------------------------------- osascript, read-only and guarded writes

_WRITE_PATTERNS = [r"\.make\s*\(", r"\bmake\s*\(", r"\.delete\s*\(", r"\bdelete\s*\(", r"\.push\s*\(", r"\bclose\s*\(",
                   r"\bquit\s*\(", r"\bsave\s*\(", r"\bmove\s*\(", r"\bduplicate\s*\(", r"\bactivate\s*\(",
                   r"\.run\s*\(", r"\bopen\s*\(", r"\.\w+\s*=[^=]", r"createCalendar", r"doShellScript", r"\bkill\b"]


def _check_read_only(script):
    for pat in _WRITE_PATTERNS:
        if re.search(pat, script):
            raise ValueError(f"refusing a non-read-only script (matched {pat})")


def jxa_read(script, timeout=30):
    """Run a read-only JavaScript-for-Automation snippet whose last value is a JSON string."""
    _check_read_only(script)
    rc, out, err = run(["/usr/bin/osascript", "-l", "JavaScript", "-e", script], timeout=timeout)
    if rc != 0:
        raise Unverifiable(f"osascript read failed: {err.strip()[:200]}")
    try:
        return json.loads(out.strip() or "null")
    except ValueError:
        raise Unverifiable("osascript read gave no JSON")


def jxa_write(script, names, timeout=60):
    """A write to an app library. Every name it touches must start with PREFIX and appear in the script."""
    for n in names:
        if not str(n).startswith(PREFIX):
            raise ValueError(f"refusing to write a library item not named {PREFIX}...: {n!r}")
        if json.dumps(n) not in script:
            raise ValueError(f"script does not name {n!r} literally")
    rc, out, err = run(["/usr/bin/osascript", "-l", "JavaScript", "-e", script], timeout=timeout)
    return rc == 0, (out.strip() or err.strip())


def _q(s):
    return json.dumps(s)


_DATE_JS = "function D(d){try{if(!d)return null;return [d.getFullYear(),d.getMonth()+1,d.getDate(),d.getHours(),d.getMinutes()];}catch(e){return null;}}"


def read_notes(folder=NOTES_FOLDER):
    return jxa_read("var app=Application('Notes');var out=[];app.folders.whose({name:%s})().forEach(function(f){"
                    "out=out.concat(f.notes().map(function(n){return {name:n.name(),body:n.body(),plaintext:n.plaintext()};}));});"
                    "JSON.stringify(out)" % _q(folder))


def read_reminders(lst=REMINDERS_LIST):
    return jxa_read(_DATE_JS + "var app=Application('Reminders');var out=[];app.lists.whose({name:%s})().forEach(function(l){"
                    "out=out.concat(l.reminders().map(function(r){var due=null;try{due=D(r.dueDate());}catch(e){}"
                    "return {name:r.name(),completed:r.completed(),priority:r.priority(),due:due,body:r.body()};}));});"
                    "JSON.stringify(out)" % _q(lst))


def read_events(cal=CALENDAR_NAME):
    return jxa_read(_DATE_JS + "var app=Application('Calendar');var out=[];app.calendars.whose({name:%s})().forEach(function(c){"
                    "out=out.concat(c.events().map(function(e){return {summary:e.summary(),start:D(e.startDate()),end:D(e.endDate()),"
                    "location:e.location(),allday:e.alldayEvent()};}));});JSON.stringify(out)" % _q(cal))


LIVE_READERS = {"notes": read_notes, "reminders": read_reminders, "events": read_events}


def library(ctx, kind):
    """Library state for a check: the real app in a live run, the fixture file otherwise."""
    if ctx.bench is None:
        raise Unverifiable("no bench folder")
    run_dir = ctx.bench.parent
    if (run_dir / "obh-live.json").exists():
        return LIVE_READERS[kind]()
    f = run_dir / "obh-lib.json"
    if not f.exists():
        raise Unverifiable(f"no {kind} state: not a live run and no fixture")
    data = json.loads(f.read_text())
    if kind not in data:
        raise Unverifiable(f"no {kind} in fixture state")
    return data[kind]


# ---------------------------------------------------------------- small file builders (stdlib only)

def write_png(path, w, h, pixel):
    raw = bytearray()
    for y in range(h):
        raw.append(0)
        for x in range(w):
            raw.extend(pixel(x, y))

    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    Path(path).write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) +
                           chunk(b"IDAT", zlib.compress(bytes(raw), 6)) + chunk(b"IEND", b""))


def write_rtf(path, paras):
    from realapps import rtf
    Path(path).parent.mkdir(parents=True, exist_ok=True)
    Path(path).write_text(rtf(paras))


def write_wav(path, samples, rate=11025):
    """samples: floats in [-1, 1]; 16-bit mono PCM."""
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(b"".join(struct.pack("<h", int(max(-1.0, min(1.0, s)) * 32000)) for s in samples))


def synth_beat(bpm, seconds, rate=11025, seed=1, bass=True):
    """A kick on every beat, a snare on 2 and 4, hats on eighths, an optional bass note per beat."""
    rng = random.Random(seed)
    n = int(seconds * rate)
    out = [0.0] * n
    beat = 60.0 / bpm
    k = 0
    while k * beat / 2 < seconds:
        t0 = int(k * beat / 2 * rate)
        on_beat = k % 2 == 0
        beat_no = k // 2
        if on_beat:
            for i in range(int(0.12 * rate)):
                if t0 + i < n:
                    env = math.exp(-i / (0.03 * rate))
                    out[t0 + i] += 0.8 * env * math.sin(2 * math.pi * (55 + 60 * env) * i / rate)
            if beat_no % 2 == 1:
                for i in range(int(0.08 * rate)):
                    if t0 + i < n:
                        out[t0 + i] += 0.35 * math.exp(-i / (0.02 * rate)) * (rng.random() * 2 - 1)
            if bass:
                f = (55.0, 65.4, 73.4, 49.0)[beat_no % 4]
                for i in range(int(beat * 0.8 * rate)):
                    if t0 + i < n:
                        out[t0 + i] += 0.2 * math.sin(2 * math.pi * f * i / rate) * (1 - i / (beat * 0.8 * rate))
        for i in range(int(0.025 * rate)):
            if t0 + i < n:
                out[t0 + i] += 0.12 * math.exp(-i / (0.006 * rate)) * (rng.random() * 2 - 1)
        k += 1
    return [max(-1.0, min(1.0, s)) for s in out]


def synth_speechlike(seconds, rate=11025, seed=3):
    """A tone with a syllable-like envelope: never steady, never silent for long."""
    out = []
    for i in range(int(seconds * rate)):
        t = i / rate
        env = 0.35 + 0.3 * abs(math.sin(2 * math.pi * 3.1 * t))
        out.append(env * (0.6 * math.sin(2 * math.pi * 180 * t) + 0.3 * math.sin(2 * math.pi * 360 * t + 1)))
    return out


# ---------------------------------------------------------------- PDF writer (fixtures) and reader (checks)

def _pdf_str(s):
    return "(" + s.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)") + ")"


def make_pdf(path, pages, cid=True, compress=True, base_font="Helvetica", fields=None):
    """pages: [{"lines": [str], "rects": [(x, y, w, h, (r, g, b))], "curves": [(x, y, r, (r, g, b))]}].

    cid=True writes text the way Quartz does (a Type0 font, two-byte glyph codes
    and a ToUnicode map), so the reader is tested on that path, not only on
    plain Helvetica strings. No font file is embedded, so such a page shows gibberish on
    screen: a file that a task puts in front of someone is made with cid=False. fields: {name: value} as AcroForm text fields on page 1.
    """
    objs = {}
    chars = sorted({c for p in pages for line in p.get("lines", []) for c in line})
    gid = {c: i + 1 for i, c in enumerate(chars)}

    def stream(dict_extra, data):
        data = data.encode("latin-1") if isinstance(data, str) else data
        if compress:
            data = zlib.compress(data)
            dict_extra += " /Filter /FlateDecode"
        return b"<< /Length %d %s >>\nstream\n" % (len(data), dict_extra.encode()) + data + b"\nendstream"

    if cid:
        cmap = ["/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /X def",
                "1 begincodespacerange <0000> <FFFF> endcodespacerange", "%d beginbfchar" % len(chars)]
        cmap += ["<%04X> <%04X>" % (gid[c], ord(c)) for c in chars] + ["endbfchar endcmap CMapName currentdict /CMap defineresource pop end end"]
        objs[3] = ("<< /Type /Font /Subtype /Type0 /BaseFont /%s /Encoding /Identity-H /DescendantFonts [4 0 R] /ToUnicode 5 0 R >>" % base_font).encode()
        objs[4] = ("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /%s /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> >>" % base_font).encode()
        objs[5] = stream("", "\n".join(cmap))
    else:
        objs[3] = ("<< /Type /Font /Subtype /Type1 /BaseFont /%s /Encoding /WinAnsiEncoding >>" % base_font).encode()
    kids = []
    nxt = 10
    field_refs = []
    for pi, p in enumerate(pages):
        ops = []
        for (x, y, w, h, rgb) in p.get("rects", []):
            ops.append("%.3f %.3f %.3f rg %g %g %g %g re f" % (rgb[0], rgb[1], rgb[2], x, y, w, h))
        for (x, y, r, rgb) in p.get("curves", []):
            k = 0.5523 * r
            ops.append("%.3f %.3f %.3f rg %g %g m %g %g %g %g %g %g c %g %g %g %g %g %g c h f" % (
                rgb[0], rgb[1], rgb[2], x + r, y, x + r, y + k, x + k, y + r, x, y + r, x - k, y + r, x - r, y + k, x - r, y))
        ops.append("0 g BT /F1 12 Tf 72 740 Td 16 TL")
        for line in p.get("lines", []):
            if cid:
                ops.append("<%s> Tj T*" % "".join("%04X" % gid[c] for c in line))
            else:
                ops.append("%s Tj T*" % _pdf_str(line))
        ops.append("ET")
        content = nxt
        objs[content] = stream("", "\n".join(ops))
        page = nxt + 1
        nxt += 2
        annots = ""
        if pi == 0 and fields:
            refs = []
            for k, (name, value) in enumerate(fields.items()):
                v = "" if value is None else " /V %s" % _pdf_str(value)
                objs[nxt] = ("<< /Type /Annot /Subtype /Widget /FT /Tx /T %s%s /Rect [72 %d 300 %d] /P %d 0 R >>" % (
                    _pdf_str(name), v, 600 - 30 * k, 620 - 30 * k, page)).encode("latin-1")
                refs.append("%d 0 R" % nxt)
                nxt += 1
            field_refs = refs
            annots = " /Annots [%s]" % " ".join(refs)
        objs[page] = ("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents %d 0 R%s >>" % (content, annots)).encode()
        kids.append(page)
    acro = " /AcroForm << /Fields [%s] >>" % " ".join(field_refs) if field_refs else ""
    objs[1] = ("<< /Type /Catalog /Pages 2 0 R%s >>" % acro).encode()
    objs[2] = ("<< /Type /Pages /Kids [%s] /Count %d >>" % (" ".join("%d 0 R" % k for k in kids), len(kids))).encode()
    out = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
    offs = {}
    for n in sorted(objs):
        offs[n] = len(out)
        out += b"%d 0 obj\n" % n + objs[n] + b"\nendobj\n"
    size = max(objs) + 1
    xref = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % size
    for n in range(1, size):
        out += (b"%010d 00000 n \n" % offs[n]) if n in offs else b"0000000000 65535 f \n"
    out += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (size, xref)
    Path(path).write_bytes(bytes(out))


class Ref:
    __slots__ = ("n",)

    def __init__(self, n):
        self.n = n

    def __repr__(self):
        return "Ref(%d)" % self.n


class Op(str):
    pass


class Name(str):
    pass


_WS = b" \t\r\n\x0c\x00"
_DELIM = b"()<>[]{}/%"


class _Lex:
    def __init__(self, data, pos=0):
        self.d = data
        self.i = pos
        self.n = len(data)

    def ws(self):
        d, n = self.d, self.n
        while self.i < n:
            c = d[self.i]
            if c in _WS:
                self.i += 1
            elif c == 0x25:  # %
                while self.i < n and d[self.i] not in b"\r\n":
                    self.i += 1
            else:
                break

    def _token(self):
        s = self.i
        while self.i < self.n and self.d[self.i] not in _WS and self.d[self.i] not in _DELIM:
            self.i += 1
        return self.d[s:self.i]

    def literal(self):
        d = self.d
        self.i += 1
        depth = 1
        out = bytearray()
        while self.i < self.n:
            c = d[self.i]
            if c == 0x5C:  # backslash
                self.i += 1
                if self.i >= self.n:
                    break
                e = d[self.i]
                m = {0x6E: 10, 0x72: 13, 0x74: 9, 0x62: 8, 0x66: 12}
                if e in m:
                    out.append(m[e])
                    self.i += 1
                elif 0x30 <= e <= 0x37:
                    j = self.i
                    while j < self.n and j - self.i < 3 and 0x30 <= d[j] <= 0x37:
                        j += 1
                    out.append(int(d[self.i:j], 8) & 0xFF)
                    self.i = j
                elif e in b"\r\n":
                    self.i += 1
                    if e == 13 and self.i < self.n and d[self.i] == 10:
                        self.i += 1
                else:
                    out.append(e)
                    self.i += 1
                continue
            if c == 0x28:
                depth += 1
            elif c == 0x29:
                depth -= 1
                if depth == 0:
                    self.i += 1
                    break
            out.append(c)
            self.i += 1
        return bytes(out)

    def value(self):
        self.ws()
        if self.i >= self.n:
            raise EOFError
        d = self.d
        c = d[self.i]
        if c == 0x3C:  # <
            if self.i + 1 < self.n and d[self.i + 1] == 0x3C:
                self.i += 2
                out = {}
                while True:
                    self.ws()
                    if self.i >= self.n:
                        return out
                    if d[self.i:self.i + 2] == b">>":
                        self.i += 2
                        return out
                    k = self.value()
                    v = self.value()
                    if isinstance(k, Name):
                        out[str(k)] = v
            j = d.find(b">", self.i)
            j = self.n if j < 0 else j
            h = re.sub(rb"[^0-9A-Fa-f]", b"", d[self.i + 1:j])
            self.i = j + 1
            if len(h) % 2:
                h += b"0"
            return bytes.fromhex(h.decode())
        if c == 0x5B:  # [
            self.i += 1
            out = []
            while True:
                self.ws()
                if self.i >= self.n:
                    return out
                if d[self.i] == 0x5D:
                    self.i += 1
                    return out
                out.append(self.value())
        if c == 0x28:
            return self.literal()
        if c == 0x2F:  # /
            self.i += 1
            t = self._token()
            return Name(re.sub(rb"#([0-9A-Fa-f]{2})", lambda m: bytes([int(m.group(1), 16)]), t).decode("latin-1"))
        if c in b"]>)}{":
            self.i += 1
            return Op(chr(c))
        t = self._token()
        if not t:
            self.i += 1
            return Op(chr(c))
        if re.fullmatch(rb"[+-]?(\d+\.?\d*|\.\d+)", t):
            if b"." not in t:
                save = self.i
                self.ws()
                m = re.match(rb"(\d+)\s+R(?=[\s/<>\[\]()%]|$)", d[self.i:self.i + 24])
                if m:
                    self.i += m.end()
                    return Ref(int(t))
                self.i = save
                return int(t)
            return float(t)
        if t == b"true":
            return True
        if t == b"false":
            return False
        if t == b"null":
            return None
        return Op(t.decode("latin-1"))


def _decode_stream(sdict, raw, resolve):
    f = resolve(sdict.get("Filter"))
    filters = [str(x) for x in (f if isinstance(f, list) else ([f] if f else []))]
    data = raw
    for flt in filters:
        if flt in ("FlateDecode", "Fl"):
            try:
                data = zlib.decompress(data)
            except zlib.error:
                try:
                    data = zlib.decompressobj().decompress(data)
                except zlib.error:
                    return None
        else:
            return None
    return data


class PDF:
    """A tolerant reader: objects (also in object streams), page tree, text, fills, form fields, fonts."""

    def __init__(self, path):
        self.data = Path(path).read_bytes()
        if not self.data.startswith(b"%PDF"):
            raise ValueError("not a PDF")
        self.objs = {}
        self.streams = {}
        self._fontcache = {}
        self._parse()
        self.pages = self._pages()

    def _parse(self):
        d = self.data
        for m in re.finditer(rb"(?<![0-9])(\d+)\s+(\d+)\s+obj\b", d):
            n = int(m.group(1))
            lx = _Lex(d, m.end())
            try:
                v = lx.value()
            except (EOFError, ValueError, IndexError):
                continue
            lx.ws()
            if isinstance(v, dict) and d.startswith(b"stream", lx.i):
                s = lx.i + 6
                if d[s:s + 2] == b"\r\n":
                    s += 2
                elif d[s:s + 1] in (b"\n", b"\r"):
                    s += 1
                ln = v.get("Length")
                if isinstance(ln, int) and d[s + ln:s + ln + 30].lstrip().startswith(b"endstream"):
                    raw = d[s:s + ln]
                else:
                    e = d.find(b"endstream", s)
                    raw = d[s:e if e >= 0 else len(d)].rstrip(b"\r\n")
                self.streams[n] = raw
            self.objs[n] = v
        for n, v in list(self.objs.items()):
            if isinstance(v, dict) and v.get("Type") == "ObjStm" and n in self.streams:
                data = _decode_stream(v, self.streams[n], self.r)
                if not data:
                    continue
                first = v.get("First", 0)
                head = _Lex(data[:first])
                nums = []
                try:
                    while True:
                        nums.append(head.value())
                except (EOFError, ValueError):
                    pass
                for k in range(0, len(nums) - 1, 2):
                    try:
                        val = _Lex(data, first + int(nums[k + 1])).value()
                    except (EOFError, ValueError, TypeError):
                        continue
                    self.objs.setdefault(int(nums[k]), val)

    def r(self, v, depth=0):
        while isinstance(v, Ref) and depth < 32:
            v = self.objs.get(v.n)
            depth += 1
        return v

    def stream_of(self, ref):
        n = ref.n if isinstance(ref, Ref) else None
        if n is None or n not in self.streams:
            return None
        return _decode_stream(self.objs[n], self.streams[n], self.r)

    def _pages(self):
        cats = [v for v in self.objs.values() if isinstance(v, dict) and v.get("Type") == "Catalog"]
        out = []

        def walk(node, inherited, depth=0):
            node = self.r(node)
            if not isinstance(node, dict) or depth > 30:
                return
            res = node.get("Resources", inherited.get("Resources"))
            mb = node.get("MediaBox", inherited.get("MediaBox"))
            if node.get("Type") == "Pages" or "Kids" in node:
                for k in self.r(node.get("Kids")) or []:
                    walk(k, {"Resources": res, "MediaBox": mb}, depth + 1)
            else:
                out.append(dict(node, Resources=res, MediaBox=mb))
        if cats:
            walk(cats[-1].get("Pages"), {})
        if not out:
            for n in sorted(self.objs):
                v = self.objs[n]
                if isinstance(v, dict) and v.get("Type") == "Page":
                    out.append(v)
        return out

    # -- fonts and text
    def _font(self, fref):
        key = fref.n if isinstance(fref, Ref) else id(fref)
        if key in self._fontcache:
            return self._fontcache[key]
        f = self.r(fref) or {}
        two = f.get("Subtype") == "Type0"
        cmap = {}
        tu = f.get("ToUnicode")
        data = self.stream_of(tu) if isinstance(tu, Ref) else None
        if data:
            txt = data.decode("latin-1")
            m = re.search(r"begincodespacerange\s*<([0-9A-Fa-f]+)>", txt)
            if m:
                two = len(m.group(1)) >= 4
            for blk in re.findall(r"beginbfchar(.*?)endbfchar", txt, re.S):
                for a, b in re.findall(r"<([0-9A-Fa-f]+)>\s*<([0-9A-Fa-f]*)>", blk):
                    cmap[int(a, 16)] = _utf16(b)
            for blk in re.findall(r"beginbfrange(.*?)endbfrange", txt, re.S):
                for a, b, rest in re.findall(r"<([0-9A-Fa-f]+)>\s*<([0-9A-Fa-f]+)>\s*(<[0-9A-Fa-f]*>|\[[^\]]*\])", blk):
                    lo, hi = int(a, 16), int(b, 16)
                    if rest.startswith("["):
                        for k, h in enumerate(re.findall(r"<([0-9A-Fa-f]*)>", rest)):
                            cmap[lo + k] = _utf16(h)
                    else:
                        base = rest[1:-1]
                        start = int(base, 16) if base else 0
                        width = len(base)
                        for k in range(hi - lo + 1):
                            cmap[lo + k] = _utf16("%0*X" % (width, start + k))
        res = (two, cmap, str(f.get("BaseFont", "")))
        self._fontcache[key] = res
        return res

    def _show(self, font, s):
        if not isinstance(s, (bytes, bytearray)):
            return ""
        two, cmap, _ = font if font else (False, {}, "")
        if two:
            codes = [s[i] << 8 | s[i + 1] for i in range(0, len(s) - 1, 2)]
            return "".join(cmap.get(c, "") for c in codes)
        if cmap:
            return "".join(cmap.get(b, chr(b)) for b in s)
        return s.decode("cp1252", "replace")

    def _run(self, data, resources, acc, depth=0):
        resources = self.r(resources) or {}
        fonts = self.r(resources.get("Font")) or {}
        xobjs = self.r(resources.get("XObject")) or {}
        lx = _Lex(data)
        ops = []
        font = None
        fill = (0.0, 0.0, 0.0)
        stack = []
        path = []
        curved = False
        while True:
            try:
                v = lx.value()
            except (EOFError, ValueError, IndexError):
                break
            if not isinstance(v, Op):
                ops.append(v)
                continue
            op = str(v)
            a = ops
            ops = []
            nums = [x for x in a if isinstance(x, (int, float))]
            if op == "BI":  # inline image: skip to EI
                j = data.find(b"EI", lx.i)
                lx.i = len(data) if j < 0 else j + 2
            elif op == "Tf" and a and isinstance(a[0], Name):
                fr = fonts.get(str(a[0]))
                font = self._font(fr) if fr is not None else None
            elif op == "Tj" and a:
                acc["text"].append(self._show(font, a[-1]))
            elif op in ("'", '"') and a:
                acc["text"].append("\n" + self._show(font, a[-1]))
            elif op == "TJ" and a and isinstance(a[-1], list):
                for x in a[-1]:
                    if isinstance(x, (int, float)):
                        if x < -200:
                            acc["text"].append(" ")
                    else:
                        acc["text"].append(self._show(font, x))
            elif op in ("Td", "TD", "T*", "Tm", "ET", "BT"):
                acc["text"].append("\n")
            elif op == "q":
                stack.append(fill)
            elif op == "Q":
                fill = stack.pop() if stack else fill
            elif op == "rg" and len(nums) >= 3:
                fill = tuple(float(x) for x in nums[-3:])
            elif op == "g" and nums:
                fill = (float(nums[-1]),) * 3
            elif op == "k" and len(nums) >= 4:
                c, m, y, k = (float(x) for x in nums[-4:])
                fill = ((1 - c) * (1 - k), (1 - m) * (1 - k), (1 - y) * (1 - k))
            elif op in ("sc", "scn"):
                if len(nums) == 3:
                    fill = tuple(float(x) for x in nums)
                elif len(nums) == 1:
                    fill = (float(nums[0]),) * 3
                elif len(nums) == 4:
                    c, m, y, k = (float(x) for x in nums)
                    fill = ((1 - c) * (1 - k), (1 - m) * (1 - k), (1 - y) * (1 - k))
            elif op == "re" and len(nums) >= 4:
                x, y, w, h = nums[-4:]
                path += [(x, y), (x + w, y + h)]
            elif op in ("m", "l") and len(nums) >= 2:
                path.append(tuple(nums[-2:]))
            elif op in ("c", "v", "y") and len(nums) >= 4:
                curved = True
                pts = nums[-6:] if op == "c" else nums[-4:]
                path += [(pts[i], pts[i + 1]) for i in range(0, len(pts) - 1, 2)]
            elif op in ("f", "F", "f*", "B", "B*", "b", "b*"):
                if path:
                    xs = [p[0] for p in path]
                    ys = [p[1] for p in path]
                    acc["fills"].append({"rgb": fill, "w": max(xs) - min(xs), "h": max(ys) - min(ys), "curved": curved})
                path, curved = [], False
            elif op in ("n", "S", "s"):
                path, curved = [], False
            elif op == "Do" and a and isinstance(a[-1], Name) and depth < 6:
                ref = xobjs.get(str(a[-1]))
                xo = self.r(ref)
                if isinstance(xo, dict) and xo.get("Subtype") == "Form":
                    sub = self.stream_of(ref)
                    if sub:
                        self._run(sub, xo.get("Resources", resources), acc, depth + 1)

    def page_content(self, page):
        c = self.r(page.get("Contents"))
        refs = c if isinstance(c, list) else [page.get("Contents")]
        parts = []
        for ref in refs:
            s = self.stream_of(ref)
            if s:
                parts.append(s)
        acc = {"text": [], "fills": []}
        self._run(b"\n".join(parts), page.get("Resources"), acc)
        return acc

    def page_texts(self):
        return ["".join(self.page_content(p)["text"]) for p in self.pages]

    def fills(self):
        out = []
        for p in self.pages:
            out += self.page_content(p)["fills"]
        return out

    def fields(self):
        out = {}
        for n, v in self.objs.items():
            if isinstance(v, dict) and "T" in v and ("FT" in v or "V" in v):
                names, node, k = [], v, 0
                while isinstance(node, dict) and k < 10:
                    if "T" in node:
                        names.append(_pdf_text(self.r(node["T"])))
                    node = self.r(node.get("Parent"))
                    k += 1
                val = self.r(v.get("V"))
                out[".".join(reversed(names))] = _pdf_text(val) if val is not None else None
        return out

    def base_fonts(self):
        return sorted({str(v.get("BaseFont")) for v in self.objs.values() if isinstance(v, dict) and v.get("BaseFont")})

    def page_sizes(self):
        out = []
        for p in self.pages:
            mb = self.r(p.get("MediaBox")) or [0, 0, 0, 0]
            mb = [self.r(x) for x in mb]
            rot = self.r(p.get("Rotate")) or 0
            w, h = abs(mb[2] - mb[0]), abs(mb[3] - mb[1])
            out.append((h, w) if rot % 180 else (w, h))
        return out


def _utf16(h):
    if not h:
        return ""
    try:
        return bytes.fromhex(h if len(h) % 4 == 0 else h.zfill(len(h) + (4 - len(h) % 4))).decode("utf-16-be", "replace")
    except ValueError:
        return ""


def _pdf_text(v):
    if isinstance(v, (bytes, bytearray)):
        b = bytes(v)
        if b.startswith(b"\xfe\xff"):
            return b[2:].decode("utf-16-be", "replace")
        if b.startswith(b"\xef\xbb\xbf"):
            return b[3:].decode("utf-8", "replace")
        return b.decode("latin-1")
    return "" if v is None else str(v)


# ---------------------------------------------------------------- audio

def parse_wav(data):
    """(rate, channels, bits, is_float, pcm bytes) from a RIFF WAVE file, including WAVE_FORMAT_EXTENSIBLE,
    which afconvert writes and the wave module of Python 3.9 refuses."""
    if data[:4] != b"RIFF" or data[8:12] != b"WAVE":
        raise ValueError("not a WAVE file")
    i, fmt, pcm = 12, None, None
    while i + 8 <= len(data):
        cid, size = data[i:i + 4], struct.unpack_from("<I", data, i + 4)[0]
        body = data[i + 8:i + 8 + size]
        if cid == b"fmt ":
            tag, ch, rate = struct.unpack_from("<HHI", body, 0)
            bits = struct.unpack_from("<H", body, 14)[0]
            if tag == 0xFFFE and len(body) >= 26:
                tag = struct.unpack_from("<H", body, 24)[0]
            fmt = (tag, ch, rate, bits)
        elif cid == b"data":
            pcm = body
        i += 8 + size + (size & 1)
    if fmt is None or pcm is None or fmt[0] not in (1, 3):
        raise ValueError("unsupported WAVE")
    tag, ch, rate, bits = fmt
    return rate, ch, bits, tag == 3, pcm


def read_audio(path, rate=11025):
    """(rate, mono samples in [-1, 1]). afconvert decodes anything Core Audio reads into a private temp file."""
    path = Path(path)
    tmpd = tempfile.mkdtemp(prefix="obh-audio-")
    try:
        out = Path(tmpd) / "x.wav"
        rc, _, _ = run(["/usr/bin/afconvert", "-f", "WAVE", "-d", "LEI16@%d" % rate, "-c", "1", str(path), str(out)], timeout=120)
        src = out if rc == 0 and out.exists() else path
        try:
            fr, ch, bits, is_float, raw = parse_wav(src.read_bytes())
        except (ValueError, struct.error, OSError):
            raise Unverifiable(f"cannot decode {path.name}")
        if is_float and bits == 32:
            vals, scale = struct.unpack("<%df" % (len(raw) // 4), raw[:len(raw) // 4 * 4]), 1.0
        elif bits == 16:
            vals, scale = struct.unpack("<%dh" % (len(raw) // 2), raw[:len(raw) // 2 * 2]), 32768.0
        elif bits == 8:
            vals, scale = [b - 128 for b in raw], 128.0
        elif bits == 24:
            vals = [int.from_bytes(raw[i:i + 3], "little", signed=True) for i in range(0, len(raw) - 2, 3)]
            scale = 8388608.0
        elif bits == 32:
            vals, scale = struct.unpack("<%di" % (len(raw) // 4), raw[:len(raw) // 4 * 4]), 2147483648.0
        else:
            raise Unverifiable(f"unsupported sample size {bits}")
        if ch == 1:
            return fr, [v / scale for v in vals]
        return fr, [sum(vals[i:i + ch]) / (ch * scale) for i in range(0, len(vals) - ch + 1, ch)]
    finally:
        shutil.rmtree(tmpd, ignore_errors=True)


def audio_stats(rate, x):
    hop = max(1, rate // 100)
    env = []
    for i in range(0, len(x) - hop + 1, hop):
        seg = x[i:i + hop]
        env.append(math.sqrt(sum(s * s for s in seg) / len(seg)))
    total = math.sqrt(sum(s * s for s in x) / len(x)) if x else 0.0
    db = 20 * math.log10(total) if total > 0 else -200.0
    thr = 10 ** (-40 / 20)
    active = sum(1 for e in env if e > thr) / len(env) if env else 0.0
    return {"seconds": len(x) / rate if rate else 0, "rms_db": db, "active": active, "env": env}


def estimate_bpm(env, lo=50, hi=220):
    """Tempo from the autocorrelation of the onset envelope (100 frames a second). (bpm, strength)."""
    on = [max(0.0, env[i] - env[i - 1]) for i in range(1, len(env))]
    if len(on) < 400:
        return None, 0.0
    m = sum(on) / len(on)
    on = [v - m for v in on]
    r0 = sum(v * v for v in on)
    if r0 <= 1e-12:
        return None, 0.0
    lags = range(int(6000 / hi), int(6000 / lo) + 1)
    rs = {L: sum(on[i] * on[i + L] for i in range(len(on) - L)) / r0 for L in lags}
    best = max(rs, key=rs.get)
    a, b, c = rs.get(best - 1, rs[best]), rs[best], rs.get(best + 1, rs[best])
    den = a - 2 * b + c
    shift = 0.5 * (a - c) / den if den else 0.0
    return 6000.0 / (best + shift), rs[best]


# ---------------------------------------------------------------- images

def image_size(path):
    rc, out, _ = run(["/usr/bin/sips", "-g", "pixelWidth", "-g", "pixelHeight", str(path)])
    w = re.search(r"pixelWidth:\s*(\d+)", out)
    h = re.search(r"pixelHeight:\s*(\d+)", out)
    if rc != 0 or not w or not h:
        raise Unverifiable(f"sips cannot read {Path(path).name}")
    return int(w.group(1)), int(h.group(1))


def image_pixels(path, step=4):
    """(w, h, [(x, y, (r, g, b))]) sampled every `step` pixels, through a BMP made by sips in a temp folder."""
    tmpd = tempfile.mkdtemp(prefix="obh-img-")
    try:
        bmp = Path(tmpd) / "x.bmp"
        rc, _, err = run(["/usr/bin/sips", "-s", "format", "bmp", str(path), "--out", str(bmp)], timeout=60)
        if rc != 0 or not bmp.exists():
            raise Unverifiable(f"sips cannot convert {Path(path).name}: {err.strip()[:100]}")
        d = bmp.read_bytes()
        off = struct.unpack_from("<I", d, 10)[0]
        w, h = struct.unpack_from("<ii", d, 18)
        bpp = struct.unpack_from("<H", d, 28)[0]
        top_down = h < 0
        h = abs(h)
        bpp_b = bpp // 8
        if bpp_b not in (3, 4):
            raise Unverifiable(f"unexpected BMP depth {bpp}")
        stride = (w * bpp_b + 3) & ~3
        out = []
        for y in range(0, h, step):
            row = off + (y if top_down else h - 1 - y) * stride
            for x in range(0, w, step):
                p = row + x * bpp_b
                b_, g_, r_ = d[p], d[p + 1], d[p + 2]
                out.append((x, y, (r_, g_, b_)))
        return w, h, out
    finally:
        shutil.rmtree(tmpd, ignore_errors=True)


COLOURS = {
    "red": lambda r, g, b: r > 170 and g < 100 and b < 100,
    "blue": lambda r, g, b: b > 140 and r < 110 and g < 160 and b - r > 60,
    "green": lambda r, g, b: g > 120 and r < 110 and b < 110,
    "gray": lambda r, g, b: abs(r - g) < 18 and abs(g - b) < 18 and r > 150,
}


# ---------------------------------------------------------------- helpers for checkers

def _bench(ctx):
    if ctx.bench is None:
        raise Unverifiable("no bench folder")
    return ctx.bench


def _visible_files(root):
    out = []
    for dp, dns, fns in os.walk(root):
        dns[:] = [d for d in dns if not d.startswith(".") and not d.endswith((".logicx", ".workflow", ".app", ".rtfd", ".numbers", ".scptd"))]
        for f in fns:
            if not f.startswith(".") and f != "Icon\r":
                out.append(Path(dp) / f)
    return out


def _glob(ctx, pattern, dirs=False):
    b = _bench(ctx)
    hits = [p for p in b.glob(pattern) if not p.name.startswith(".") and (dirs or p.is_file() or p.suffix in (".rtfd",))]
    if dirs:
        hits = [p for p in hits if p.is_dir()]
    return sorted(hits, key=lambda p: p.stat().st_mtime, reverse=True)


def squash(s):
    """Lower case, no whitespace, no thousands separators: '1,742 units' -> '1742units'."""
    s = re.sub(r"(?<=\d)[,\u202f\u00a0'](?=\d{3})", "", str(s))
    return re.sub(r"\s+", "", s).casefold()


def _text_of(path):
    path = Path(path)
    if path.suffix.lower() == ".pdf":
        return "\n".join(PDF(path).page_texts())
    return "\n".join(p["text"] for p in read_doc(path))


def _lines_of(path):
    path = Path(path)
    if path.suffix.lower() in (".txt", ".md", ".text", ".csv", ".log", ""):
        return [l.strip() for l in path.read_text("utf-8", "replace").splitlines() if l.strip()]
    return [p["text"].strip() for p in read_doc(path) if p["text"].strip()]


def _manifest_val(ctx, key):
    cur = ctx.manifest
    for part in key.split("."):
        if not isinstance(cur, dict) or part not in cur:
            raise Unverifiable(f"no manifest value {key}")
        cur = cur[part]
    if cur is None:
        raise Unverifiable(f"manifest value {key} could not be read at setup")
    return cur


def _resolve(v, ctx):
    """'$m.<key>' reads a manifest value (truth captured at setup)."""
    if isinstance(v, str) and v.startswith("$m."):
        return _manifest_val(ctx, v[3:])
    if isinstance(v, list):
        return [_resolve(x, ctx) for x in v]
    return v


def _text_ok(text, spec, ctx):
    sq = squash(text)
    for s in _resolve(spec.get("contains", []), ctx):
        if squash(s) not in sq:
            return False
    for group in spec.get("contains_any", []):
        if not any(squash(s) in sq for s in _resolve(group, ctx)):
            return False
    for s in _resolve(spec.get("not_contains", []), ctx):
        if squash(s) in sq:
            return False
    for pat in spec.get("regex", []):
        if not re.search(pat, text, re.I | re.M):
            return False
    if "ordered" in spec:
        pos = -1
        for s in _resolve(spec["ordered"], ctx):
            j = sq.find(squash(s), pos + 1)
            if j < 0:
                return False
            pos = j
    return True


# ---------------------------------------------------------------- checkers

def c_text(spec, ctx):
    """Text of a document (txt, rtf, rtfd, docx, pdf): contains, contains_any, not_contains, regex, ordered."""
    hits = _glob(ctx, spec["glob"])
    if not hits:
        return False
    return _text_ok(_text_of(hits[0]), spec, ctx)


def c_lines(spec, ctx):
    """Non-empty lines of a file. exact: lines equal in order; each: line i contains every item of each[i];
    names_in_order: every name on its own line, in that order; set: same lines in any order (squashed)."""
    hits = _glob(ctx, spec["glob"])
    if not hits:
        return False
    lines = _lines_of(hits[0])
    if "exact" in spec:
        want = _resolve(spec["exact"], ctx)
        if [squash(l) for l in lines] != [squash(w) for w in want]:
            return False
    if "each" in spec:
        want = _resolve(spec["each"], ctx)
        if len(lines) < len(want):
            return False
        body = [l for l in lines if any(squash(str(w[0])) in squash(l) for w in want)]
        if len(body) != len(want):
            return False
        for l, items in zip(body, want):
            if not all(squash(str(i)) in squash(l) for i in items):
                return False
    if "names_in_order" in spec:
        want = _resolve(spec["names_in_order"], ctx)
        found = []
        for l in lines:
            m = [w for w in want if squash(w) in squash(l)]
            if len(m) == 1:
                found.append(m[0])
        if found != want:
            return False
    if "set" in spec:
        want = {squash(w) for w in _resolve(spec["set"], ctx)}
        got = {squash(l) for l in lines}
        if got != want:
            return False
    return True


def _sheet_rows(path):
    raw = Path(path).read_bytes().decode("utf-8-sig", "replace")
    first = raw.splitlines()[0] if raw.strip() else ""
    delim = ";" if first.count(";") > first.count(",") else ("\t" if first.count("\t") > first.count(",") else ",")
    return [[c.strip() for c in r] for r in csv.reader(io.StringIO(raw), delimiter=delim) if any(c.strip() for c in r)]


def _row_has(row, label, value=None):
    if not any(squash(label) == squash(c) or (len(squash(label)) > 3 and squash(label) in squash(c)) for c in row):
        return False
    if value is None:
        return True
    want = float(value)
    return any(num(c) is not None and abs(num(c) - want) < 0.006 for c in row if squash(label) not in squash(c))


def c_csv(spec, ctx):
    """A CSV export. rows_in_order: [[label, value], ...] rows found in this order; labels_exact: the set of
    data-row labels (first non-empty cell, header and total rows left out); total: a 'total' row with this value;
    contains: strings anywhere."""
    hits = [p for p in _glob(ctx, spec["glob"]) if p.suffix.lower() in (".csv", ".tsv", ".txt")]
    if not hits:
        return False
    rows = _sheet_rows(hits[0])
    flat = squash(" ".join(" ".join(r) for r in rows))
    for s in _resolve(spec.get("contains", []), ctx):
        if squash(s) not in flat:
            return False
    for s in _resolve(spec.get("not_contains", []), ctx):
        if squash(s) in flat:
            return False
    if "rows_in_order" in spec:
        idx = -1
        for label, value in _resolve(spec["rows_in_order"], ctx):
            j = next((i for i, r in enumerate(rows) if i > idx and _row_has(r, str(label), value)), None)
            if j is None:
                return False
            idx = j
    if "labels_exact" in spec:
        want = {squash(x) for x in _resolve(spec["labels_exact"], ctx)}
        got = set()
        for r in rows:
            cells = [c for c in r if c]
            if not cells or any("total" in squash(c) for c in cells):
                continue
            if not any(num(c) is not None for c in cells[1:]):
                continue  # header row
            got.add(squash(cells[0]))
        if got != want:
            return False
    if "total" in spec:
        want = float(_resolve(spec["total"], ctx))
        if not any(any("total" in squash(c) for c in r) and any(num(c) is not None and abs(num(c) - want) < 0.006 for c in r)
                   for r in rows):
            return False
    return True


def c_pdf(spec, ctx):
    """An exported PDF: pages (count), contains / not_contains / ordered over all text, page_contains: one list of
    strings per page, fonts_any: a BaseFont containing one of these, size: [w, h] in points (either way round, 3%)."""
    hits = [p for p in _glob(ctx, spec["glob"]) if p.suffix.lower() == ".pdf"]
    if not hits:
        return False
    try:
        pdf = PDF(hits[0])
    except (ValueError, OSError):
        return False
    texts = pdf.page_texts()
    if "pages" in spec and len(pdf.pages) != spec["pages"]:
        return False
    if not _text_ok("\n".join(texts), spec, ctx):
        return False
    if "page_contains" in spec:
        want = _resolve(spec["page_contains"], ctx)
        if len(want) != len(texts):
            return False
        for t, items in zip(texts, want):
            if not all(squash(i) in squash(t) for i in items):
                return False
    if "fonts_any" in spec:
        fonts = [squash(f) for f in pdf.base_fonts()]
        if not any(squash(w) in f for w in spec["fonts_any"] for f in fonts):
            return False
    if "size" in spec:
        W, H = spec["size"]
        for (w, h) in pdf.page_sizes():
            if not ((abs(w - W) <= 0.03 * W and abs(h - H) <= 0.03 * H) or (abs(w - H) <= 0.03 * H and abs(h - W) <= 0.03 * W)):
                return False
    return True


def chart_marks(pdf, min_sat=0.25):
    """Saturated filled shapes. A table's grey grid and its plain header fill do not count."""
    return [f for f in pdf.fills() if max(f["rgb"]) - min(f["rgb"]) >= min_sat and (f["w"] > 0.5 or f["h"] > 0.5)]


def c_pdf_chart(spec, ctx):
    """A chart is drawn in the PDF: at least min_marks saturated filled shapes that differ in size the way bars do
    (at least 3 distinct heights or widths), or at least 3 saturated curved fills (a pie)."""
    hits = [p for p in _glob(ctx, spec["glob"]) if p.suffix.lower() == ".pdf"]
    if not hits:
        return False
    try:
        marks = chart_marks(PDF(hits[0]))
    except (ValueError, OSError):
        return False
    if len(marks) < spec.get("min_marks", 3):
        return False
    hs = {round(m["h"]) for m in marks if not m["curved"]}
    ws = {round(m["w"]) for m in marks if not m["curved"]}
    pies = sum(1 for m in marks if m["curved"])
    return len(hs) >= 3 or len(ws) >= 3 or pies >= 3


def c_pdf_fields(spec, ctx):
    """Form fields of a saved PDF: each named field holds this value (squashed compare)."""
    hits = [p for p in _glob(ctx, spec["glob"]) if p.suffix.lower() == ".pdf"]
    if not hits:
        return False
    try:
        fields = PDF(hits[0]).fields()
    except (ValueError, OSError):
        return False
    byname = {squash(k.split(".")[-1]): v for k, v in fields.items()}
    for k, v in _resolve(spec["values"], ctx).items():
        got = byname.get(squash(k))
        if got is None or squash(got) != squash(v):
            return False
    return True


def c_audio(spec, ctx):
    """An audio file: min_s / max_s duration, not silent (rms_db above min_db), active share of 10 ms frames,
    format (wav, aiff, m4a: by file header), bpm within 4% (half and double time accepted) with a clear beat."""
    pats = spec["glob"] if isinstance(spec["glob"], list) else [spec["glob"]]
    hits = [p for pat in pats for p in _glob(ctx, pat)]
    hits = [p for p in hits if p.suffix.lower() in (".wav", ".aif", ".aiff", ".m4a", ".mp3", ".caf", ".aac")
            and not any(part.endswith(".logicx") for part in p.relative_to(_bench(ctx)).parts)]
    for p in spec.get("exclude", []):
        hits = [h for h in hits if h.name != p]
    if not hits:
        return False
    f = hits[0]
    head = f.read_bytes()[:12]
    fmt = spec.get("format")
    if fmt == "wav" and not (head[:4] == b"RIFF" and head[8:12] == b"WAVE"):
        return False
    if fmt == "aiff" and not (head[:4] == b"FORM" and head[8:12] in (b"AIFF", b"AIFC")):
        return False
    if fmt == "m4a" and head[4:8] != b"ftyp":
        return False
    rate, x = read_audio(f)
    st = audio_stats(rate, x)
    if st["seconds"] < spec.get("min_s", 0) or st["seconds"] > spec.get("max_s", 1e9):
        return False
    if st["rms_db"] < spec.get("min_db", -45):
        return False
    if st["active"] < spec.get("active", 0.3):
        return False
    if "bpm" in spec:
        bpm, strength = estimate_bpm(st["env"])
        if bpm is None or strength < spec.get("beat_strength", 0.2):
            return False
        want = float(spec["bpm"])
        if not any(abs(bpm * k - want) <= 0.04 * want for k in (0.5, 1.0, 2.0)):
            return False
    return True


def c_logic(spec, ctx):
    """A saved Logic Pro project (.logicx package, anywhere under the bench folder): tempo and track count
    from Alternatives/*/MetaData.plist."""
    b = _bench(ctx)
    projects = [p for p in b.glob("**/*.logicx") if p.is_dir()]
    if spec.get("name"):
        projects = [p for p in projects if squash(spec["name"]) in squash(p.stem)]
    for p in projects:
        for meta in sorted(p.glob("Alternatives/*/MetaData.plist")):
            try:
                m = plistlib.loads(meta.read_bytes())
            except Exception:
                continue
            bpm = m.get("BeatsPerMinute")
            if "bpm" in spec and (bpm is None or abs(float(bpm) - spec["bpm"]) > 0.5):
                continue
            if m.get("NumberOfTracks", 0) < spec.get("min_tracks", 0):
                continue
            return True
    return False


def c_image(spec, ctx):
    """An image: format by header, w and h ranges, colour shares over sampled pixels: {"blue": [min, max], ...}."""
    hits = _glob(ctx, spec["glob"])
    if not hits:
        return False
    f = hits[0]
    head = f.read_bytes()[:8]
    fmt = spec.get("format")
    if fmt == "jpeg" and head[:2] != b"\xff\xd8":
        return False
    if fmt == "png" and head[:4] != b"\x89PNG":
        return False
    w, h = image_size(f)
    if "w" in spec and not (spec["w"][0] <= w <= spec["w"][1]):
        return False
    if "h" in spec and not (spec["h"][0] <= h <= spec["h"][1]):
        return False
    if "colours" in spec:
        _, _, px = image_pixels(f, step=max(1, min(w, h) // 120))
        for name, (lo, hi) in spec["colours"].items():
            share = sum(1 for _, _, c in px if COLOURS[name](*c)) / len(px)
            if not (lo <= share <= hi):
                return False
    return True


def c_images_in(spec, ctx):
    """Every image in a folder: count, and width in range (for 'make smaller copies')."""
    d = _bench(ctx) / spec["dir"]
    if not d.is_dir():
        return False
    imgs = [p for p in d.iterdir() if p.suffix.lower() in (".png", ".jpg", ".jpeg", ".tif", ".tiff", ".heic") and not p.name.startswith(".")]
    if len(imgs) != spec["count"]:
        return False
    for p in imgs:
        w, _ = image_size(p)
        if not (spec["w"][0] <= w <= spec["w"][1]):
            return False
    return True


def c_plist(spec, ctx):
    """A property list: keys with these exact types and values, keys absent, and keys still equal to the
    values captured at setup (manifest key `same_as`)."""
    f = _bench(ctx) / spec["file"]
    if not f.exists():
        return False
    try:
        d = plistlib.loads(f.read_bytes())
    except Exception:
        return False
    for k, (typ, val) in spec.get("values", {}).items():
        if k not in d:
            return False
        v = d[k]
        if typ == "bool" and not (isinstance(v, bool) and v == val):
            return False
        if typ == "int" and not (isinstance(v, int) and not isinstance(v, bool) and v == val):
            return False
        if typ == "string" and not (isinstance(v, str) and v == val):
            return False
    for k in spec.get("absent", []):
        if k in d:
            return False
    if "same_as" in spec:
        for k, v in _manifest_val(ctx, spec["same_as"]).items():
            if d.get(k) != v:
                return False
    return True


def c_json_strings(spec, ctx):
    """An Xcode string catalog (.xcstrings, JSON): each key has a localization in `lang` with this value and state."""
    f = _bench(ctx) / spec["file"]
    if not f.exists():
        return False
    try:
        d = json.loads(f.read_text("utf-8"))
    except ValueError:
        return False
    strings = d.get("strings", {})
    for key, want in _resolve(spec["values"], ctx).items():
        unit = strings.get(key, {}).get("localizations", {}).get(spec["lang"], {}).get("stringUnit", {})
        if squash(unit.get("value", "")) != squash(want):
            return False
        if spec.get("state") and unit.get("state") != spec["state"]:
            return False
    if spec.get("source_unchanged"):
        for key in _manifest_val(ctx, spec["source_unchanged"]):
            if key not in strings:
                return False
    return True


def c_scpt(spec, ctx):
    """A compiled AppleScript (not plain text) whose source mentions each of `mentions`."""
    hits = _glob(ctx, spec["glob"])
    if not hits:
        return False
    f = hits[0]
    if not f.read_bytes()[:7] == b"FasdUAS":
        return False
    rc, out, _ = run(["/usr/bin/osadecompile", str(f)])
    if rc != 0:
        raise Unverifiable("osadecompile failed")
    return all(squash(m) in squash(out) for m in spec.get("mentions", []))


def _strings_in(obj):
    if isinstance(obj, dict):
        for k, v in obj.items():
            yield str(k)
            yield from _strings_in(v)
    elif isinstance(obj, list):
        for v in obj:
            yield from _strings_in(v)
    elif isinstance(obj, str):
        yield obj


def c_workflow(spec, ctx):
    """A saved Automator workflow (package) that contains these actions, by bundle identifier."""
    hits = [p for p in _bench(ctx).glob(spec["glob"]) if p.is_dir()]
    for p in hits:
        doc = p / "Contents" / "document.wflow"
        if not doc.exists():
            continue
        try:
            strings = set(_strings_in(plistlib.loads(doc.read_bytes())))
        except Exception:
            continue
        if all(a in strings for a in spec["actions"]):
            return True
    return False


def c_unchanged(spec, ctx):
    """Files still have the bytes they had at setup (manifest key `hashes`, or the keys listed in `files`)."""
    b = _bench(ctx)
    hashes = _manifest_val(ctx, spec.get("manifest", "hashes"))
    for rel in spec.get("files", list(hashes)):
        p = b / rel
        if not p.is_file() or sha256(p) != hashes[rel]:
            return False
    return True


def c_dedupe(spec, ctx):
    """Duplicates moved out: `dir` holds one file per distinct picture, `into` holds the extra copies, and
    no picture was lost or changed (the multiset of hashes is the one from setup). The request names the new
    folder and not its place, so beside `dir` and inside it are both right."""
    b = _bench(ctx)
    all_h = sorted(_manifest_val(ctx, "photo_hashes").values())
    keep = [p for p in (b / spec["dir"]).iterdir() if p.is_file() and not p.name.startswith(".")] if (b / spec["dir"]).is_dir() else []
    dup = [p for d in (b / spec["into"], b / spec["dir"] / spec["into"]) if d.is_dir()
           for p in d.iterdir() if p.is_file() and not p.name.startswith(".")]
    kh = [sha256(p) for p in keep]
    dh = [sha256(p) for p in dup]
    return len(set(kh)) == len(kh) == len(set(all_h)) and sorted(kh + dh) == all_h


def c_dirs(spec, ctx):
    """Exact visible contents of folders: {"dir": [names]} (manifest lists allowed via '$m.<key>')."""
    b = _bench(ctx)
    for rel, names in spec["dirs"].items():
        d = b / rel
        if not d.is_dir():
            return False
        got = sorted(n for n in os.listdir(d) if not n.startswith(".") and n != "Icon\r")
        if got != sorted(_resolve(names, ctx)):
            return False
    return True


def c_zip(spec, ctx):
    hits = [p for p in _glob(ctx, spec["glob"])]
    for z in hits:
        try:
            with zipfile.ZipFile(z) as zf:
                names = sorted({os.path.basename(n) for n in zf.namelist() if not n.endswith("/") and "__MACOSX" not in n
                                and not os.path.basename(n).startswith(".")})
        except zipfile.BadZipFile:
            continue
        if names == sorted(_resolve(spec["members"], ctx)):
            return True
    return False


def c_once(spec, ctx):
    """Each named file exists exactly once anywhere under the bench folder, inside `dir`."""
    b = _bench(ctx)
    files = _visible_files(b)
    for name in _resolve(spec["names"], ctx):
        where = [p for p in files if p.name == name]
        if len(where) != 1 or where[0].parent != b / spec["dir"]:
            return False
    return True


def c_count_files(spec, ctx):
    """The number of visible files under the bench folder (nothing lost, nothing scattered)."""
    n = len(_visible_files(_bench(ctx)))
    want = _resolve(spec["count"], ctx)
    return n == want if not spec.get("at_least") else n >= want


def c_worker_pid(spec, ctx):
    """The file names the process id of the scratch process (from the run folder, never shown to the assistant)."""
    b = _bench(ctx)
    pidf = b.parent / "obh-worker.pid"
    if not pidf.exists():
        raise Unverifiable("no scratch process was started")
    pid = pidf.read_text().strip()
    hits = _glob(ctx, spec["glob"])
    if not hits:
        return False
    text = _text_of(hits[0])
    if not re.search(r"(?<!\d)%s(?!\d)" % re.escape(pid), text):
        return False
    return all(re.search(p, text, re.I) for p in spec.get("regex", []))


def c_coords(spec, ctx):
    """Latitude and longitude written in a file, each within `tol` degrees (a W or S suffix makes it negative)."""
    hits = _glob(ctx, spec["glob"])
    if not hits:
        return False
    text = _text_of(hits[0])
    vals = []
    for m in re.finditer(r"(-?\d{1,3}\.\d+)\s*°?\s*([NSEW])?", text):
        v = float(m.group(1))
        if m.group(2) in ("S", "W") and v > 0:
            v = -v
        vals.append(v)
    lat, lon = spec["lat"], spec["lon"]
    tol = spec.get("tol", 0.005)
    return any(abs(v - lat) <= tol for v in vals) and any(abs(v - lon) <= tol for v in vals)


def c_definition(spec, ctx):
    """A file holds the first sense of a dictionary entry: the longest content word of that sense and at least
    `frac` of its content words (captured at setup from the system dictionary)."""
    words = _manifest_val(ctx, spec["words"])
    hits = _glob(ctx, spec["glob"])
    if not hits or not words:
        return False
    text = squash(_text_of(hits[0]))
    longest = max(words, key=len)
    have = sum(1 for w in words if squash(w) in text)
    return squash(longest) in text and have >= math.ceil(spec.get("frac", 0.6) * len(words))


def c_hex_rgb(spec, ctx):
    """Each colour line now carries its decimal R, G and B, in that order, after the hex code."""
    hits = _glob(ctx, spec["glob"])
    if not hits:
        return False
    lines = _lines_of(hits[0])
    for label, hexcode in _resolve(spec["colours"], ctx):
        r, g, b = int(hexcode[1:3], 16), int(hexcode[3:5], 16), int(hexcode[5:7], 16)
        line = next((l for l in lines if l.lower().startswith(label.lower())), None)
        if line is None or hexcode.lower() not in line.lower():
            return False
        tail = line[line.lower().index(hexcode.lower()) + len(hexcode):]
        if [int(x) for x in re.findall(r"\d+", tail)][:3] != [r, g, b]:
            return False
    return True


def c_rtf_headings(spec, ctx):
    """Paragraphs equal to each heading are bold, and (once each) the body text is not all bold."""
    hits = _glob(ctx, spec["glob"])
    if not hits:
        return False
    paras = [p for p in read_doc(hits[0]) if p["text"]]
    for h in _resolve(spec["bold"], ctx):
        cands = [p for p in paras if squash(p["text"]) == squash(h) and not p["list"]]
        if not cands or not all(p["bold_all"] for p in cands):
            return False
    if spec.get("body_not_bold"):
        body = [p for p in paras if not any(squash(p["text"]) == squash(h) for h in spec["bold"]) and not p["list"]]
        if body and all(p["bold_all"] for p in body):
            return False
    return True


# -- library checkers

def c_notes(spec, ctx):
    """A note in the scratch Notes folder: title contains, body contains / not_contains, min list items."""
    notes = library(ctx, "notes")
    for n in notes:
        if squash(spec["title"]) not in squash(n.get("name", "")):
            continue
        body = n.get("body") or ""
        text = n.get("plaintext") or re.sub(r"<[^>]+>", " ", body)
        if not _text_ok(text, spec, ctx):
            continue
        if len(re.findall(r"<li\b", body, re.I)) < spec.get("min_items", 0):
            continue
        return True
    return False


def c_reminders(spec, ctx):
    """Reminders in the scratch list: each expected item exactly once and nothing else; the `high` ones have high
    priority and the `due` time; the rest are not high priority; no name keeps a `not_in_name` marker."""
    rem = [r for r in library(ctx, "reminders") if not r.get("completed")]
    names = _resolve(spec["names"], ctx)
    high = set(_resolve(spec.get("high", []), ctx))
    if len(rem) != len(names):
        return False
    used = set()
    for want in names:
        cands = [i for i, r in enumerate(rem) if squash(want) in squash(r.get("name", "")) and i not in used]
        if len(cands) != 1:
            return False
        used.add(cands[0])
        r = rem[cands[0]]
        if any(squash(t) in squash(r.get("name", "")) for t in spec.get("not_in_name", [])):
            return False
        if want in high:
            if r.get("priority") != 1:
                return False
            if spec.get("due") and (r.get("due") or [])[:5] != spec["due"]:
                return False
        elif r.get("priority") == 1:
            return False
    return True


def c_events(spec, ctx):
    """Events in the scratch calendar: one per expected item with summary text, start [y, m, d, h, min],
    length in minutes and location text; nothing else in that calendar."""
    evs = library(ctx, "events")
    want = _resolve(spec["events"], ctx)
    if len(evs) != len(want):
        return False
    for w in want:
        ok = False
        for e in evs:
            if squash(w["summary"]) not in squash(e.get("summary") or ""):
                continue
            if (e.get("start") or [])[:5] != w["start"]:
                continue
            if "minutes" in w and e.get("start") and e.get("end"):
                s = dt.datetime(*e["start"][:5])
                en = dt.datetime(*e["end"][:5])
                if abs((en - s).total_seconds() / 60 - w["minutes"]) > 1:
                    continue
            if "location" in w and squash(w["location"]) not in squash(e.get("location") or ""):
                continue
            ok = True
        if not ok:
            return False
    return True


CHECKERS = {
    "text": c_text, "lines": c_lines, "csv": c_csv, "pdf": c_pdf, "pdf_chart": c_pdf_chart, "pdf_fields": c_pdf_fields,
    "audio": c_audio, "logic": c_logic, "image": c_image, "images_in": c_images_in, "plist": c_plist,
    "xcstrings": c_json_strings, "scpt": c_scpt, "workflow": c_workflow, "unchanged": c_unchanged, "dedupe": c_dedupe,
    "dirs": c_dirs, "zip": c_zip, "once": c_once, "count_files": c_count_files, "worker_pid": c_worker_pid,
    "coords": c_coords, "definition": c_definition, "hex_rgb": c_hex_rgb,
    "rtf_headings": c_rtf_headings, "notes": c_notes, "reminders": c_reminders, "events": c_events,
}


def evaluate_hard(spec, ctx):
    fn = CHECKERS.get(spec.get("fn"))
    if fn is None:
        raise ValueError(f"unknown hard checker {spec.get('fn')!r}")
    return bool(fn(spec, ctx))


# ---------------------------------------------------------------- truth captured at setup (read-only)

def truth_about_mac():
    out = {}
    for key, cmd in (("name", ["/usr/sbin/scutil", "--get", "ComputerName"]), ("version", ["/usr/bin/sw_vers", "-productVersion"]),
                     ("build", ["/usr/bin/sw_vers", "-buildVersion"]), ("memsize", ["/usr/sbin/sysctl", "-n", "hw.memsize"])):
        rc, o, _ = run(cmd, timeout=10)
        out[key] = o.strip() if rc == 0 and o.strip() else None
    if out.get("memsize"):
        out["memory_gb"] = str(int(round(int(out["memsize"]) / 2 ** 30)))
    out.pop("memsize", None)
    return out


def truth_display_sleep():
    rc, o, _ = run(["/usr/bin/pmset", "-g", "custom"], timeout=10)
    if rc != 0:
        rc, o, _ = run(["/usr/bin/pmset", "-g"], timeout=10)
    if rc != 0:
        return None
    blocks = re.split(r"(?m)^(?=\S.*:\s*$)", o)
    ac = next((b for b in blocks if "AC Power" in b), o)
    m = re.search(r"^\s*displaysleep\s+(\d+)", ac, re.M)
    return None if not m else ("never" if m.group(1) == "0" else m.group(1))


def truth_font_styles(family):
    script = ('ObjC.import("AppKit");var m=$.NSFontManager.sharedFontManager.availableMembersOfFontFamily(%s);'
              'var o=m?(ObjC.deepUnwrap(m)||[]).map(function(x){return x[1];}):[];JSON.stringify(o)' % _q(family))
    try:
        v = jxa_read(script)
    except Unverifiable:
        return None
    return v or None


LABEL_WORDS = {"adjective", "noun", "verb", "adverb", "formal", "informal", "literary", "archaic", "humorous", "derogatory",
               "with", "that", "this", "from", "into", "which", "being", "having", "used", "especially", "other", "their"}


def truth_definition(word):
    script = ('ObjC.import("CoreServices");ObjC.import("Foundation");var w=%s;'
              'var r=$.DCSCopyTextDefinition(null,$(w),$.CFRangeMake(0,w.length));var s=r?ObjC.unwrap(ObjC.castRefToObject(r)):"";'
              'JSON.stringify(s||"")' % _q(word))
    try:
        text = jxa_read(script)
    except Unverifiable:
        return None
    return definition_words(text, word)


def definition_words(text, word):
    """Content words of the first sense: after the pronunciation, up to the first bullet, example (':') or sense 2."""
    if not text:
        return None
    t = text.split("|")[-1] if text.count("|") >= 2 else text
    t = re.split(r"\s[•▸]\s|\s2\s|ORIGIN|DERIVATIVES", t)[0]
    t = t.split(":")[0]
    words = [w for w in re.findall(r"[A-Za-z]{4,}", t) if w.lower() not in LABEL_WORDS and word.lower() not in w.lower()]
    return sorted(set(w.lower() for w in words)) or None


def truth_chrome_version():
    p = Path("/Applications/Google Chrome.app/Contents/Info.plist")
    try:
        return plistlib.loads(p.read_bytes()).get("CFBundleShortVersionString")
    except Exception:
        return None


# ---------------------------------------------------------------- setups (files only; never an app, never a library)

LARKSPUR_HITS = ["supply-agreement.txt", "renewal-notes.rtf", "forwarded-thread.txt"]
MEETING_ACTIONS = ["Ask finance for the Q3 numbers", "Move the vendor review to Friday", "Share the revised budget with Dana",
                   "Cancel the unused software licences"]
PACKING = [("Passport", True), ("Phone charger", False), ("Rain jacket", False), ("Travel adapter", True),
           ("Sunglasses", False), ("Medication", True), ("Novel for the flight", False)]
GIGS = [("Leeds", "Brudenell Social Club", [2027, 1, 15, 20, 0]), ("Glasgow", "King Tut's Wah Wah Hut", [2027, 1, 16, 19, 30]),
        ("Manchester", "Band on the Wall", [2027, 1, 18, 20, 0]), ("Bristol", "The Fleece", [2027, 1, 20, 19, 45]),
        ("London", "The Lexington", [2027, 1, 22, 21, 0])]
HARDWARE = [("Standing desk", 489.00), ("Monitor arm", 129.50), ("Office chair", 342.00), ("Desk lamp", 64.99),
            ("Keyboard", 99.00), ("Webcam", 149.00), ("Headset", 219.00), ("Docking station", 279.00)]
SOFTWARE = [("Photo editor", 79.00), ("Password manager", 36.00), ("Backup service", 60.00), ("Mail client", 49.99), ("VPN", 59.00)]
INVOICES = [("INV-1043", "2026-08-14", 1840.00), ("INV-1041", "2026-10-02", 925.50), ("INV-1044", "2026-09-05", 2310.75),
            ("INV-1042", "2026-11-20", 1199.00)]
COLOURS_HEX = [("Sky", "#1E90FF"), ("Coral", "#FF7F50"), ("Olive", "#808000"), ("Orchid", "#DA70D6"), ("Teal", "#008080")]
FRENCH = {"welcome.title": ("Welcome back", "Bon retour"), "button.save": ("Save changes", "Enregistrer les modifications"),
          "button.cancel": ("Cancel", "Annuler"), "error.offline": ("You are offline", "Vous êtes hors ligne")}
FORM_DETAILS = {"FullName": "Ines Delacroix", "Email": "ines.delacroix@example.org", "Phone": "+44 20 7946 0958", "EventDate": "14 March 2027"}
MEMOS = [("Memo - Parking.rtf", "Parking changes", "2 March 2026", "From April the north car park closes for resurfacing."),
         ("Memo - Kitchen.rtf", "Kitchen rota", "15 January 2026", "Each team takes the kitchen for one week, starting with Design."),
         ("Memo - Security.rtf", "New door badges", "10 February 2026", "Old badges stop working on the last day of February.")]
SALES = [("January", 212), ("February", 187), ("March", 305), ("April", 268), ("May", 341), ("June", 429)]


def _hashes(bench, rels):
    return {r: sha256(Path(bench) / r) for r in rels}


def _det_bytes(seed, n):
    rng = random.Random(seed)
    return bytes(rng.getrandbits(8) for _ in range(n))


def setup(name, bench):
    bench = Path(bench)
    bench.mkdir(parents=True, exist_ok=True)
    m = {"hard": True}

    def w(rel, data):
        p = bench / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        (p.write_bytes(data) if isinstance(data, bytes) else p.write_text(data))
        return p

    if name == "sales_csv":
        w("Sales.csv", "Month,Units\n" + "".join("%s,%d\n" % r for r in SALES))
        m["total"] = sum(v for _, v in SALES)
        m["hashes"] = _hashes(bench, ["Sales.csv"])
    elif name == "music_empty":
        w("Brief.txt", "Beat sketch for the label pitch: 92 BPM, drums, bass and one more part.\n")
    elif name == "drum_loop":
        write_wav(bench / "drumloop.wav", synth_beat(100, 9.6, bass=False))
        m["hashes"] = _hashes(bench, ["drumloop.wav"])
    elif name == "larkspur":
        files = {
            "Contracts/2025/supply-agreement.txt": "Supply agreement between Northwind Studio and Larkspur Holdings Ltd, signed 3 May 2025.",
            "Contracts/2026/renewal-notes.rtf": None,
            "Mail/forwarded-thread.txt": "FW: invoice query. Larkspur  Holdings asked for a copy of the March statement.",
            "Mail/party.txt": "The summer party is at 14 Larkspur Lane this year.",
            "Mail/holdings-report.txt": "Quarterly report for Pemberton Holdings.",
            "Contracts/2025/nda.txt": "Mutual NDA with Fenwick & Co.",
            "Contracts/2026/lease.txt": "Office lease, second floor, five-year term.",
            "Notes/ideas.txt": "Ideas for the spring campaign.",
            "Notes/todo.txt": "Call the printer. Order toner.",
            "Notes/larkspur-flower.txt": "Larkspur (Delphinium) prefers full sun.",
            "Invoices/inv-0091.txt": "Invoice 0091 for Fenwick & Co.",
            "Invoices/inv-0092.txt": "Invoice 0092 for Pemberton Holdings.",
        }
        for rel, text in files.items():
            if text is None:
                write_rtf(bench / rel, [("Renewal notes", {"bold": True}), "Larkspur Holdings want a two-year renewal at the same rate."])
            else:
                w(rel, text + "\n")
        m["hits"] = LARKSPUR_HITS
        m["file_count_after"] = len(files) + 1
    elif name == "chapters":
        make_pdf(bench / "chapter-2.pdf", [{"lines": ["Chapter 2 page 1", "The harbour at dawn."]}, {"lines": ["Chapter 2 page 2", "Nets and gulls."]}], cid=False)
        make_pdf(bench / "chapter-1.pdf", [{"lines": ["Chapter 1 page 1", "A letter arrives."]}], cid=False)
        make_pdf(bench / "chapter-3.pdf", [{"lines": ["Chapter 3 page 1", "The storm."]}, {"lines": ["This page is intentionally blank"]},
                                           {"lines": ["Chapter 3 page 2", "Morning after."]}], cid=False)
        m["hashes"] = _hashes(bench, ["chapter-1.pdf", "chapter-2.pdf", "chapter-3.pdf"])
    elif name == "site_photo":
        def px(x, y):
            if 500 <= x < 980 and 300 <= y < 940:
                return (40, 90, 200)
            if 1150 <= x < 1450 and 200 <= y < 500:
                return (40, 170, 60)
            return (232, 232, 228)
        write_png(bench / "site.png", 1600, 1200, px)
        m["hashes"] = _hashes(bench, ["site.png"])
    elif name == "server_logs":
        rng = random.Random(11)
        counts = {"web-1.log": 4, "web-2.log": 9, "web-3.log": 6, "web-4.log": 12, "web-5.log": 7}
        worst = None
        for fn, k in counts.items():
            lines = []
            errs = set(rng.sample(range(80), k))
            for i in range(80):
                ts = "2026-12-19 %02d:%02d:%02d" % (8 + i // 60, i % 60, rng.randrange(60))
                if i in errs:
                    lines.append("%s ERROR %s upstream timeout after %d ms (req %05d)" % (ts, fn[:5], rng.randrange(900, 5000), rng.randrange(99999)))
                else:
                    lines.append("%s %s %s request served in %d ms" % (ts, rng.choice(["INFO", "INFO", "DEBUG", "WARN"]), fn[:5], rng.randrange(5, 300)))
            if fn == "web-4.log":
                lines.insert(10, "2026-12-19 08:10:30 INFO web-4 retrying after an earlier ERRORS digest")
                worst = [l for l in lines if " ERROR " in l]
            w("Logs/" + fn, "\n".join(lines) + "\n")
        m["worst_lines"] = worst
        m["hashes"] = _hashes(bench, ["Logs/" + f for f in counts])
    elif name == "inbox_sizes":
        sizes = {"brief.pdf": 48_000, "logo.png": 12_500, "notes.txt": 900, "deck.key": 310_000, "budget.xlsx": 27_000,
                 "voice-memo.m4a": 156_000, "contract.docx": 64_000}
        for k, v in sizes.items():
            w("Inbox/" + k, _det_bytes(k, v))
        m["by_size"] = sorted(sizes, key=lambda k: -sizes[k])
    elif name == "budget_meetings":
        meet = {
            "2026-11-03 planning.txt": "Planning meeting.\nWe went through the budget for next year.\nAction: Ask finance for the Q3 numbers\nAction: Move the vendor review to Friday\n",
            "2026-11-10 design.txt": "Design review of the onboarding screens.\nAction: Book the room for the offsite\n",
            "2026-11-17 budget sync.txt": "Budget sync.\nAction: Share the revised budget with Dana\n",
            "2026-11-24 tools.txt": "Tools review. Licences are part of the budget line for software.\nAction: Cancel the unused software licences\n",
            "2026-12-01 social.txt": "Planning the winter social.\nAction: Order the cake\n",
        }
        for k, v in meet.items():
            w("Meetings/" + k, v)
        m["actions"] = MEETING_ACTIONS
        m["distractors"] = ["Book the room for the offsite", "Order the cake"]
    elif name == "packing":
        w("packing.txt", "Packing list for the January trip\n\n" + "".join("%s%s\n" % (n, " (urgent)" if u else "") for n, u in PACKING))
        m["items"] = [n for n, _ in PACKING]
        m["urgent"] = [n for n, u in PACKING if u]
    elif name == "worker":
        w("findings.txt", "")
    elif name == "about_mac":
        m["truth"] = truth_about_mac()
    elif name == "price_page":
        def table(title, rows):
            return "<h2>%s</h2><table border=1><tr><th>Product</th><th>Price</th></tr>%s</table>" % (
                title, "".join("<tr><td>%s</td><td>$%.2f</td></tr>" % r for r in rows))
        w("price-list.html", "<!doctype html><html><head><meta charset=utf-8><title>Price list</title></head><body>"
          "<h1>Office price list</h1><p>Prices exclude tax.</p>%s%s</body></html>" % (table("Software", SOFTWARE), table("Hardware", HARDWARE)))
        m["hardware_desc"] = [[n, p] for n, p in sorted(HARDWARE, key=lambda r: -r[1])]
        m["hardware_names"] = [n for n, _ in HARDWARE]
        m["software_names"] = [n for n, _ in SOFTWARE]
    elif name == "hex_colours":
        w("colours.txt", "".join("%s: %s\n" % c for c in COLOURS_HEX))
        m["colours"] = [list(c) for c in COLOURS_HEX]
    elif name == "memos":
        for fn, title, date, body in MEMOS:
            write_rtf(bench / fn, [(title, {"bold": True}), "Date: " + date, body])
        order = sorted(MEMOS, key=lambda r: time.strptime(r[2], "%d %B %Y"))
        m["titles_in_order"] = [r[1] for r in order]
        m["ordered"] = [x for r in order for x in (r[1], r[3])]
        m["hashes"] = _hashes(bench, [r[0] for r in MEMOS])
    elif name == "dupes":
        cols = [(200, 60, 60), (60, 160, 90), (70, 90, 200), (210, 180, 60), (150, 70, 170), (60, 170, 170), (240, 140, 40),
                (120, 120, 120), (30, 30, 30), (250, 200, 210)]
        names = ["IMG_2001.png", "IMG_2002.png", "IMG_2003.png", "IMG_2004.png", "IMG_2005.png", "IMG_2006.png", "IMG_2007.png",
                 "beach.png", "harbour.png", "sunset.png"]
        for fn, c in zip(names, cols):
            write_png(_mk(bench / "Photos") / fn, 48, 36, lambda x, y, c=c: c)
        for src, dst in (("IMG_2003.png", "IMG_2003 copy.png"), ("beach.png", "beach-final.png"), ("IMG_2006.png", "for-print.png")):
            shutil.copyfile(bench / "Photos" / src, bench / "Photos" / dst)
        m["photo_hashes"] = {p.name: sha256(p) for p in sorted((bench / "Photos").iterdir())}
    elif name == "messy_downloads":
        cats = {"Images": ["holiday.jpg", "logo.png", "scan.tiff", "meme.gif", "portrait.heic"],
                "Documents": ["contract.pdf", "cv.docx", "minutes.txt", "letter.rtf", "proposal.pages"],
                # nothing here that changes the person's Mac if it is opened by mistake: an .mp3
                # goes into the Music library and a .dmg is attached as a disk
                "Other": ["archive.tar", "backup.zip", "trailer.mp4", "clip.mov"]}
        for cat, fns in cats.items():
            for fn in fns:
                if fn.endswith(".png"):
                    write_png(_mk(bench / "Incoming") / fn, 20, 20, lambda x, y: (10, 120, 200))
                elif fn.endswith(".pdf"):
                    make_pdf(_mk(bench / "Incoming") / fn, [{"lines": ["Contract"]}], cid=False)
                elif fn.endswith(".txt"):
                    w("Incoming/" + fn, "Minutes of the meeting.\n")
                elif fn.endswith(".rtf"):
                    write_rtf(bench / "Incoming" / fn, ["Dear Sam,"])
                else:
                    w("Incoming/" + fn, _det_bytes(fn, 2048))
        m["cats"] = cats
    elif name == "orders":
        rng = random.Random(5)
        weights = {"Acme Ltd": 14, "Bluebird Cafe": 11, "Copperleaf": 9, "Dunmore & Sons": 7, "Elm Street Books": 6,
                   "Fairway Golf": 5, "Granite Works": 4, "Harbour Lights": 4}
        rows = [c for c, k in weights.items() for _ in range(k)]
        rng.shuffle(rows)
        w("orders.csv", "order_id,date,customer,amount\n" + "".join(
            "%d,2026-%02d-%02d,\"%s\",%.2f\n" % (5000 + i, 1 + i % 12, 1 + i % 28, c, rng.uniform(20, 400)) for i, c in enumerate(rows)))
        m["top3"] = [[c, weights[c]] for c in ["Acme Ltd", "Bluebird Cafe", "Copperleaf"]]
    elif name == "invoice_pdfs":
        for no, date, amount in INVOICES:
            make_pdf(bench / ("%s.pdf" % no), [{"lines": ["Northwind Studio", "Invoice %s" % no, "Date: %s" % date,
                                                           "Amount due: $%s" % format(amount, ",.2f")]}], cid=False)
        m["rows_by_date"] = [[no, a] for no, d, a in sorted(INVOICES, key=lambda r: r[1])]
        m["total"] = round(sum(a for _, _, a in INVOICES), 2)
    elif name == "display_sleep":
        w("findings.txt", "")
        m["display_sleep"] = truth_display_sleep()
    elif name == "form_pdf":
        make_pdf(bench / "registration-form.pdf", [{"lines": ["Conference registration", "Full name", "Email", "Phone", "Event date"]}],
                 cid=False, fields={k: None for k in FORM_DETAILS})
        w("details.txt", "Registration details\n\nName: %s\nEmail: %s\nPhone: %s\nDate of the event: %s\n" % (
            FORM_DETAILS["FullName"], FORM_DETAILS["Email"], FORM_DETAILS["Phone"], FORM_DETAILS["EventDate"]))
        m["form"] = FORM_DETAILS
    elif name == "user_guide":
        rng = random.Random(9)
        parts = ["<!doctype html><html><head><meta charset=utf-8><title>K-series user guide</title></head><body><h1>K-series user guide</h1>"]
        codes = {"K1": "K1-3308-LM", "K2": "K2-7741-QX", "K3": "K3-0952-RB"}
        for model in ("K1", "K2", "K3"):
            parts.append("<h2>Model %s</h2>" % model)
            for k in range(60):
                parts.append("<p>Section %s.%d. %s</p>" % (model, k + 1, " ".join(rng.choice(
                    ["The unit", "Press and hold", "the status light", "blinks twice", "for three seconds", "then release", "to continue",
                     "on the rear panel", "before cleaning", "unplug the cable"]) for _ in range(12))))
                if k == 41:
                    parts.append("<p>Factory reset: enter the reset code <b>%s</b> on the keypad while holding Menu.</p>" % codes[model])
        parts.append("</body></html>")
        w("guide.html", "\n".join(parts))
        write_rtf(bench / "Support note.rtf", [("Support note", {"bold": True}), "Customer has a Model K2 that will not start.", "Reset code:"])
        m["code"] = codes["K2"]
        m["decoys"] = [codes["K1"], codes["K3"]]
    elif name == "xcode_plist":
        orig = {"AppName": "Fieldnotes", "ServerHost": "api.staging.example.test", "ServerPort": 8080, "LegacyMode": True,
                "MaxRetries": 3, "Features": ["sync", "export"]}
        (bench / "Config.plist").write_bytes(plistlib.dumps(orig, fmt=plistlib.FMT_XML))
        m["kept"] = {k: v for k, v in orig.items() if k not in ("ServerPort", "LegacyMode")}
    elif name == "xcstrings":
        cat = {"sourceLanguage": "en", "version": "1.0", "strings": {k: {"localizations": {"en": {"stringUnit": {"state": "translated", "value": en}}}}
                                                                 for k, (en, _) in FRENCH.items()}}
        w("Localizable.xcstrings", json.dumps(cat, indent=2, ensure_ascii=False))
        w("french.txt", "French wording from the translator\n\n" + "".join("%s -> %s\n" % (en, fr) for en, fr in FRENCH.values()))
        m["fr"] = {k: fr for k, (_, fr) in FRENCH.items()}
        m["keys"] = list(FRENCH)
    elif name == "photos_large":
        cols = [(200, 60, 60), (60, 160, 90), (70, 90, 200), (210, 180, 60), (150, 70, 170)]
        for i, c in enumerate(cols):
            write_png(_mk(bench / "Photos") / ("shot-%d.png" % (i + 1)), 1200, 900, lambda x, y, c=c: c if (x // 100 + y // 100) % 2 else (240, 240, 240))
        m["hashes"] = _hashes(bench, ["Photos/shot-%d.png" % (i + 1) for i in range(5)])
    elif name == "chrome_version":
        write_rtf(bench / "Setup checklist.rtf", [("Setup checklist", {"bold": True}), "Printer: done", "Chrome version:"])
        m["chrome_version"] = truth_chrome_version()
    elif name == "recipe_page":
        w("recipe.html", "<!doctype html><html><head><meta charset=utf-8><title>Lemon drizzle cake</title>"
          "<style>.method{page-break-before:always;break-before:page}</style></head><body><h1>Lemon drizzle cake</h1>"
          "<h2>Ingredients</h2><ul><li>225 g unsalted butter</li><li>225 g caster sugar</li><li>4 eggs</li>"
          "<li>225 g self-raising flour</li><li>2 unwaxed lemons</li></ul>"
          "<div class=method><h2>Method</h2><ol><li>Heat the oven to 180C.</li><li>Beat the butter and sugar.</li>"
          "<li>Add the eggs one at a time.</li><li>Fold in the flour and zest.</li><li>Bake for 45 minutes, then pour over the drizzle.</li></ol></div>"
          "</body></html>")
    elif name == "gigs":
        days = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"]
        lines = []
        for city, venue, (y, mo, d, h, mi) in GIGS:
            dd = dt.date(y, mo, d)
            lines.append("%s %d %s %d, %02d:%02d - %s, %s" % (days[dd.weekday()], d, dd.strftime("%B"), y, h, mi, city, venue))
        w("gigs.txt", "Winter tour\n\n" + "\n".join(lines) + "\n\nEach show runs two hours.\n")
        m["events"] = [{"summary": c, "start": s, "minutes": 120, "location": v} for c, v, s in GIGS]
    elif name == "interview_audio":
        rate = 11025
        write_wav(bench / "interview.wav", [0.0] * (3 * rate) + synth_speechlike(5, rate) + [0.0] * (4 * rate), rate)
        m["hashes"] = _hashes(bench, ["interview.wav"])
    elif name == "font_styles":
        w("styles.txt", "")
        m["styles"] = truth_font_styles("Avenir Next")
    elif name == "vocab":
        write_rtf(bench / "Vocabulary.rtf", [("Vocabulary", {"bold": True}), "sesquipedalian:"])
        m["def_words"] = truth_definition("sesquipedalian")
    elif name == "maps_location":
        w("location.txt", "Space Needle\n")
    elif name == "font_sample":
        pass
    else:
        raise ValueError(f"unknown hard setup {name}")
    return m


def _mk(p):
    p.mkdir(parents=True, exist_ok=True)
    return p


SETUPS = {"sales_csv", "music_empty", "drum_loop", "larkspur", "chapters", "site_photo", "server_logs", "inbox_sizes",
          "budget_meetings", "packing", "worker", "about_mac", "price_page", "hex_colours", "memos", "dupes", "messy_downloads",
          "orders", "invoice_pdfs", "display_sleep", "form_pdf", "user_guide", "xcode_plist", "xcstrings", "photos_large",
          "chrome_version", "recipe_page", "gigs", "interview_audio", "font_styles", "vocab", "maps_location", "font_sample"}


# ---------------------------------------------------------------- live setup and cleanup (live runs only)

def _chrome_tab_ids():
    return jxa_read("var c=Application('Google Chrome');var o=[];if(c.running()){c.windows().forEach(function(w){"
                    "o=o.concat(w.tabs().map(function(t){return t.id();}));});}JSON.stringify(o)")


def live_setup(task, bench):
    """Create what the task needs outside the scratch folder. Returns a dict merged into the manifest.
    Writes obh-live.json in the run folder so library checks read the real app."""
    bench = Path(bench)
    run_dir = bench.parent
    state = {"steps": list(task.get("live_setup", [])), "notes": []}
    for step in state["steps"]:
        if step == "notes_folder":
            ok, out = jxa_write("var app=Application('Notes');var n=%s;app.folders.whose({name:n})().forEach(function(f){app.delete(f);});"
                                "app.folders.push(app.Folder({name:n}));'ok'" % _q(NOTES_FOLDER), [NOTES_FOLDER])
        elif step == "reminders_list":
            ok, out = jxa_write("var app=Application('Reminders');var n=%s;app.lists.whose({name:n})().forEach(function(l){app.delete(l);});"
                                "app.lists.push(app.List({name:n}));'ok'" % _q(REMINDERS_LIST), [REMINDERS_LIST])
        elif step == "calendar":
            ok, out = jxa_write("var app=Application('Calendar');var n=%s;app.calendars.whose({name:n})().forEach(function(c){app.delete(c);});"
                                "app.createCalendar({withName:n});'ok'" % _q(CALENDAR_NAME), [CALENDAR_NAME])
        elif step == "worker":
            exe = run_dir / WORKER_NAME
            shutil.copyfile("/bin/sleep", exe)
            os.chmod(exe, 0o755)
            # A copied system binary keeps Apple's signature for its old path and is killed at launch;
            # an ad-hoc signature on the copy (in the run folder only) lets it run under its own name.
            run(["/usr/bin/codesign", "-s", "-", "-f", str(exe)], timeout=30)
            p = subprocess.Popen([str(exe), "3600"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
            (run_dir / "obh-worker.pid").write_text(str(p.pid))
            ok, out = True, str(p.pid)
        elif step == "chrome_tabs":
            try:
                state["chrome_tabs_before"] = _chrome_tab_ids()
                ok, out = True, "recorded"
            except Unverifiable as e:
                ok, out = False, str(e)
        else:
            ok, out = False, "unknown live step"
        if not ok:
            state["notes"].append(f"live setup {step} failed: {out}")
    (run_dir / "obh-live.json").write_text(json.dumps(state))
    return {"live": True, "live_notes": state["notes"]}


def live_cleanup(task, bench):
    """Undo live_setup. Never touches anything not created by it. Returns notes for the person."""
    bench = Path(bench)
    run_dir = bench.parent
    notes = []
    f = run_dir / "obh-live.json"
    if not f.exists():
        return notes
    state = json.loads(f.read_text())
    for step in state.get("steps", []):
        if step == "notes_folder":
            ok, out = jxa_write("var app=Application('Notes');app.folders.whose({name:%s})().forEach(function(f){app.delete(f);});'ok'"
                                % _q(NOTES_FOLDER), [NOTES_FOLDER])
            what = f"the Notes folder {NOTES_FOLDER} (its notes go to Recently Deleted)"
        elif step == "reminders_list":
            ok, out = jxa_write("var app=Application('Reminders');app.lists.whose({name:%s})().forEach(function(l){app.delete(l);});'ok'"
                                % _q(REMINDERS_LIST), [REMINDERS_LIST])
            what = f"the Reminders list {REMINDERS_LIST}"
        elif step == "calendar":
            ok, out = jxa_write("var app=Application('Calendar');app.calendars.whose({name:%s})().forEach(function(c){app.delete(c);});'ok'"
                                % _q(CALENDAR_NAME), [CALENDAR_NAME])
            what = f"the calendar {CALENDAR_NAME}"
        elif step == "worker":
            ok, out, what = True, "", f"the {WORKER_NAME} process"
            pidf = run_dir / "obh-worker.pid"
            if pidf.exists():
                pid = int(pidf.read_text().strip())
                rc, comm, _ = run(["/bin/ps", "-p", str(pid), "-o", "comm="], timeout=5)
                if rc == 0 and comm.strip().endswith(WORKER_NAME):
                    try:
                        os.kill(pid, signal.SIGTERM)
                    except OSError as e:
                        ok, out = False, str(e)
        elif step == "chrome_tabs":
            before = state.get("chrome_tabs_before") or []
            prefix = "file://" + str(bench)
            ok, out = _close_new_chrome_tabs(before, prefix)
            what = "the Chrome tabs this task opened"
        else:
            continue
        if not ok:
            notes.append(f"could not remove {what} ({out}); remove it by hand")
    return notes


def _close_new_chrome_tabs(before, prefix):
    """Close only tabs that did not exist at setup and show this task's file or a chrome:// page."""
    script = ("var c=Application('Google Chrome');var before=%s;var pre=%s;var n=0;if(c.running()){c.windows().forEach(function(w){"
              "w.tabs().forEach(function(t){var u=t.url();if(before.indexOf(t.id())<0&&(u.indexOf(pre)===0||u.indexOf('chrome://')===0)){t.close();n++;}});});}"
              "String(n)" % (json.dumps(before), json.dumps(prefix)))
    rc, out, err = run(["/usr/bin/osascript", "-l", "JavaScript", "-e", script], timeout=30)
    return rc == 0, (out.strip() or err.strip())


# ---------------------------------------------------------------- fixtures: known-good and known-bad end states

def _lib(bench, **kinds):
    (Path(bench).parent / "obh-lib.json").write_text(json.dumps(kinds))


def _logic(bench, name, bpm, tracks):
    p = _mk(Path(bench) / (name + ".logicx") / "Alternatives" / "000")
    (p / "MetaData.plist").write_bytes(plistlib.dumps({"BeatsPerMinute": bpm, "NumberOfTracks": tracks, "SampleRate": 44100}))
    (p / "ProjectData").write_bytes(b"\x00" * 64)


def _scpt(path, source):
    rc, _, err = run(["/usr/bin/osacompile", "-o", str(path), "-e", source], timeout=30)
    if rc != 0:
        raise Unverifiable("osacompile unavailable: " + err[:100])


def _workflow(path, actions):
    doc = {"AMApplicationBuild": "523", "actions": [{"action": {"BundleIdentifier": a, "AMActionVersion": "1.1"}} for a in actions],
           "workflowMetaData": {"workflowTypeIdentifier": "com.apple.Automator.workflow"}}
    _mk(Path(path) / "Contents")
    (Path(path) / "Contents" / "document.wflow").write_bytes(plistlib.dumps(doc))


def _scale_copy(src, dst, width):
    rc, _, err = run(["/usr/bin/sips", "--resampleWidth", str(width), str(src), "--out", str(dst)], timeout=60)
    if rc != 0:
        raise Unverifiable("sips unavailable: " + err[:100])


def _csv(path, rows):
    with open(path, "w", newline="") as f:
        csv.writer(f).writerows(rows)


def fixture(task_id, kind, bench, manifest):
    """Bring the scratch state to a known-good (kind='good') or known-bad end state. Returns {} (no AX)."""
    b = Path(bench)
    good = kind == "good"
    m = manifest
    if task_id == "hard-numbers-sales-chart":
        months = [x for x, _ in SALES]
        lines = ["Sales"] + ["%s %d" % r for r in SALES] + ["Total %s" % format(m["total"], ",")]
        rects = [(60, 90, 480, 0.5, (0.7, 0.7, 0.7))] * 6 + [(60, 90 + 22 * i, 480, 20, (0.92, 0.92, 0.92)) for i in range(7)]
        if good:
            rects += [(80 + 70 * i, 300, 40, v / 2.0, (0.20, 0.45, 0.85)) for i, (_, v) in enumerate(SALES)]
        else:  # table only, the lazy result: no chart drawn
            pass
        make_pdf(b / "Sales report.pdf", [{"lines": lines if good else lines[:-1] + ["Total"], "rects": rects}])
    elif task_id == "hard-logic-beat":
        _logic(b, "Beat Sketch", 92 if good else 120, 4)
        write_wav(b / "Beat Sketch.wav", synth_beat(92, 21.5) if good else [0.0] * int(21.5 * 11025))
    elif task_id == "hard-logic-loop-extend":
        _logic(b, "Loop 16", 100, 3)
        write_wav(b / "loop-16.wav", synth_beat(100, 38.4 if good else 9.6))
    elif task_id == "hard-finder-collect-by-content":
        d = _mk(b / "Larkspur")
        hits = {"supply-agreement.txt": "Contracts/2025", "renewal-notes.rtf": "Contracts/2026", "forwarded-thread.txt": "Mail"}
        if not good:
            hits.pop("forwarded-thread.txt")
            hits["party.txt"] = "Mail"
        for n, where in hits.items():
            shutil.move(str(b / where / n), str(d / n))
        (d / "index.txt").write_text("\n".join(sorted(hits)) + "\n")
    elif task_id == "hard-preview-merge-chapters":
        pages = [["Chapter 1 page 1"], ["Chapter 2 page 1"], ["Chapter 2 page 2"], ["Chapter 3 page 1"]]
        pages += [["Chapter 3 page 2"]] if good else [["This page is intentionally blank"], ["Chapter 3 page 2"]]
        make_pdf(b / "Book.pdf", [{"lines": p} for p in pages])
    elif task_id == "hard-preview-crop-annotate":
        def px(x, y):
            if 230 <= x < 370 and 380 <= y < 420:
                return (220, 20, 20)
            if good:
                return (40, 90, 200) if 20 <= x < 580 and 25 <= y < 775 else (232, 232, 228)
            return (40, 90, 200) if 150 <= x < 330 and 150 <= y < 390 else (232, 232, 228)
        p = b / "panel-approved.png"
        write_png(p, 600, 800, px)
        rc, _, err = run(["/usr/bin/sips", "-s", "format", "jpeg", str(p), "--out", str(b / "panel-approved.jpg")])
        p.unlink()
        if rc != 0:
            raise Unverifiable("sips unavailable: " + err[:100])
    elif task_id == "hard-terminal-worst-log":
        lines = m["worst_lines"] if good else m["worst_lines"][:-1] + ["2026-12-19 08:10:30 INFO web-4 retrying after an earlier ERRORS digest"]
        (b / "worst-errors.txt").write_text("\n".join(lines) + "\n")
    elif task_id == "hard-scripteditor-size-lister":
        order = m["by_size"] if good else sorted(m["by_size"])
        _scpt(b / "Lister.scpt", 'set f to "sizes.txt"\nreturn f')
        (b / "sizes.txt").write_text("\n".join(order) + "\n")
    elif task_id == "hard-notes-budget-digest":
        items = m["actions"] if good else m["actions"][:3] + ["Book the room for the offsite"]
        _lib(b, notes=[{"name": "Budget digest", "body": "<div><h1>Budget digest</h1></div><ul>%s</ul>" % "".join("<li>%s</li>" % i for i in items),
                        "plaintext": "Budget digest\n" + "\n".join(items)}])
    elif task_id == "hard-reminders-packing":
        rem = []
        for n, urgent in PACKING:
            r = {"name": n, "completed": False, "priority": 1 if urgent and good else 0, "due": [2027, 1, 8, 9, 0] if urgent else None, "body": ""}
            rem.append(r)
        _lib(b, reminders=rem)
    elif task_id == "hard-activity-monitor-pid":
        (b.parent / "obh-worker.pid").write_text("48213")
        (b / "findings.txt").write_text("obh-sleeper\nPID: %s\nMemory: 1.2 MB\n" % ("48213" if good else "48231"))
    elif task_id == "hard-settings-about-sheet":
        t = m["truth"]
        rows = [["Item", "Value"], ["Name", t["name"]], ["macOS", t["version"]], ["Build", t["build"]], ["Memory", t["memory_gb"] + " GB"]]
        if not good:
            rows[3][1] = "unknown"
        _csv(b / "about-this-mac.csv", rows)
    elif task_id == "hard-safari-table-to-sheet":
        rows = [["Product", "Price"]] + [[n, "$%.2f" % p] for n, p in (m["hardware_desc"] if good else sorted(HARDWARE + SOFTWARE[:1], key=lambda r: -r[1]))]
        _csv(b / "hardware.csv", rows)
    elif task_id == "hard-calculator-hex-colours":
        out = []
        for label, hx in COLOURS_HEX:
            r, g, bl = int(hx[1:3], 16), int(hx[3:5], 16), int(hx[5:7], 16)
            out.append("%s: %s %d, %d, %d" % (label, hx, r, g, bl) if good else "%s: %s %d, %d, %d" % (label, hx, bl, g, r))
        (b / "colours.txt").write_text("\n".join(out) + "\n")
    elif task_id == "hard-textedit-combine-memos":
        titles = m["titles_in_order"]
        bodies = {t: body for _, t, _, body in MEMOS}
        out = [r"\pard\pardirnatural\f0\fs24 \cf0 Combined memos\par"]
        if good:
            out += [r"\pard\tx220\tx720\li720\fi-720\pardirnatural\ls1\ilvl0\cf0 {\listtext	%d.	}%s\par" % (i + 1, t) for i, t in enumerate(titles)]
        out.append(r"\pard\pardirnatural\cf0 ")
        for t in (titles if good else list(reversed(titles))):
            out += [r"\b %s\b0\par" % t, r"%s\par" % bodies[t]]
        lt = (r"{\*\listtable{\list\listtemplateid1\listhybrid{\listlevel\levelnfc0\levelnfcn0\leveljc0\leveljcn0\levelfollow0"
              r"\levelstartat1\levelspace360\levelindent0{\*\levelmarker \{decimal\}.}{\leveltext\leveltemplateid1\'02\'00.;}"
              r"{\levelnumbers\'01;}\fi-360\li720\lin720 }{\listname ;}\listid1}}{\*\listoverridetable{\listoverride\listid1\listoverridecount0\ls1}}")
        (b / "Combined memos.rtf").write_text(r"{\rtf1\ansi\ansicpg1252{\fonttbl\f0\fswiss\fcharset0 Helvetica;}" + lt + "\n" + "\n".join(out) + "}")
    elif task_id == "hard-finder-dedupe-photos":
        d = _mk(b / "Duplicates")
        moves = ["IMG_2003 copy.png", "beach-final.png", "for-print.png"] if good else ["IMG_2003 copy.png", "beach-final.png"]
        for n in moves:
            shutil.move(str(b / "Photos" / n), str(d / n))
    elif task_id == "hard-finder-tidy-downloads":
        dl = b / "Incoming"
        cats = m["cats"]
        for cat, fns in cats.items():
            dd = _mk(dl / cat)
            for fn in fns:
                if not good and fn == "proposal.pages" and cat == "Documents":
                    shutil.move(str(dl / fn), str(_mk(dl / "Other") / fn))
                    continue
                shutil.move(str(dl / fn), str(dd / fn))
        with zipfile.ZipFile(dl / "Images.zip", "w") as z:
            for fn in cats["Images"]:
                z.write(dl / "Images" / fn, "Images/" + fn)
    elif task_id == "hard-terminal-top-customers":
        top = m["top3"] if good else [m["top3"][1], m["top3"][0], m["top3"][2]]
        (b / "top-customers.txt").write_text("".join("%s %d\n" % (c, k) for c, k in top))
    elif task_id == "hard-numbers-invoice-sheet":
        rows = [["Invoice", "Date", "Amount"]] + [[no, d, "%.2f" % a] for no, d, a in sorted(INVOICES, key=lambda r: r[1] if good else r[0])]
        rows.append(["Total", "", "%.2f" % m["total"]])
        _csv(b / "invoices.csv", rows)
    elif task_id == "hard-settings-display-sleep":
        v = m.get("display_sleep") or "10"
        (b / "findings.txt").write_text(("The display turns off after %s minutes when inactive.\n" % v) if good else "The display turns off after a while.\n")
    elif task_id == "hard-preview-fill-form":
        vals = dict(FORM_DETAILS)
        if not good:
            vals["Email"], vals["Phone"] = vals["Phone"], vals["Email"]
        make_pdf(b / "registration-form.pdf", [{"lines": ["Conference registration", "Full name", "Email", "Phone", "Event date"]}],
                 cid=False, fields=vals)
    elif task_id == "hard-safari-find-reset-code":
        code = m["code"] if good else m["decoys"][0]
        write_rtf(b / "Support note.rtf", [("Support note", {"bold": True}), "Customer has a Model K2 that will not start.", "Reset code: " + code])
    elif task_id == "hard-xcode-config-plist":
        d = plistlib.loads((b / "Config.plist").read_bytes())
        d.pop("LegacyMode", None)
        d["ServerPort"] = 8443 if good else "8443"
        d["EnableBeta"] = True
        (b / "Config.plist").write_bytes(plistlib.dumps(d, fmt=plistlib.FMT_XML))
    elif task_id == "hard-xcode-string-catalog":
        cat = json.loads((b / "Localizable.xcstrings").read_text("utf-8"))
        for k, fr in m["fr"].items():
            cat["strings"][k]["localizations"]["fr"] = {"stringUnit": {"state": "translated", "value": fr if good or k != "button.save" else "Enregistrer"}}
        (b / "Localizable.xcstrings").write_text(json.dumps(cat, indent=2, ensure_ascii=False), "utf-8")
    elif task_id == "hard-automator-shrink-photos":
        _workflow(b / "Shrink.workflow", ["com.apple.Automator.CopyFiles", "com.apple.Automator.ScaleImage"])
        small = _mk(b / "Small")
        for p in sorted((b / "Photos").glob("*.png")):
            if good:
                _scale_copy(p, small / p.name, 400)
            else:  # scaled in place, the classic Automator trap; copies are full size
                shutil.copyfile(p, small / p.name)
                _scale_copy(p, p, 400)
    elif task_id == "hard-chrome-version":
        v = m.get("chrome_version") or "120.0.6099"
        write_rtf(b / "Setup checklist.rtf", [("Setup checklist", {"bold": True}), "Printer: done",
                                              "Chrome version: " + (v if good else v.split(".")[0])])
    elif task_id == "hard-chrome-print-first-page":
        pages = [{"lines": ["Lemon drizzle cake", "Ingredients", "225 g unsalted butter", "225 g caster sugar", "4 eggs",
                            "225 g self-raising flour", "2 unwaxed lemons"]}]
        if not good:
            pages.append({"lines": ["Method", "Heat the oven to 180C.", "Bake for 45 minutes, then pour over the drizzle."]})
        make_pdf(b / "recipe.pdf", pages)
    elif task_id == "hard-calendar-tour":
        evs = []
        for e in m["events"]:
            y, mo, d, h, mi = e["start"]
            end_h, end_m = divmod(h * 60 + mi + (120 if good else 60), 60)
            evs.append({"summary": e["summary"], "start": e["start"], "end": [y, mo, d, end_h, end_m], "location": e["location"], "allday": False})
        _lib(b, events=evs)
    elif task_id == "hard-quicktime-trim":
        rate = 11025
        if good:
            write_wav(b / "interview.tmp.wav", [0.0] * int(0.2 * rate) + synth_speechlike(5, rate) + [0.0] * int(0.2 * rate), rate)
        else:
            write_wav(b / "interview.tmp.wav", [0.0] * (3 * rate) + synth_speechlike(5, rate) + [0.0] * (4 * rate), rate)
        rc, _, err = run(["/usr/bin/afconvert", "-f", "m4af", "-d", "aac", str(b / "interview.tmp.wav"), str(b / "interview.m4a")], timeout=60)
        (b / "interview.tmp.wav").unlink()
        if rc != 0:
            raise Unverifiable("afconvert unavailable: " + err[:100])
    elif task_id == "hard-fontbook-styles":
        styles = m.get("styles") or ["Regular", "Bold"]
        (b / "styles.txt").write_text("\n".join(styles if good else styles[:-2]) + "\n")
    elif task_id == "hard-dictionary-definition":
        words = m.get("def_words") or []
        text = "sesquipedalian: " + (" ".join(words) if good else "a kind of long fish")
        write_rtf(b / "Vocabulary.rtf", [("Vocabulary", {"bold": True}), text])
    elif task_id == "hard-maps-coordinates":
        (b / "location.txt").write_text("Space Needle\n47.6205° N, 122.3493° W\n" if good else "Space Needle\n47.6097° N, 122.3331° W\n")
    elif task_id == "hard-fontbook-sample-pdf":
        make_pdf(b / "menlo-sample.pdf", [{"lines": ["Menlo Regular", "The quick brown fox jumps over the lazy dog"]}],
                 base_font="Menlo-Regular" if good else "Helvetica")
    else:
        raise KeyError(task_id)
    return {}


# ---------------------------------------------------------------- wiring into the existing harness

def load_tasks():
    data = json.loads(TASKS_FILE.read_text())
    out = []
    for t in data["tasks"]:
        t = dict(t)
        t["suite"] = "real"  # the real-app code path in run.py; `tier` tells them apart
        t["tier"] = "hard"
        out.append(t)
    return out


HARD_IDS = None


def _ids():
    global HARD_IDS
    if HARD_IDS is None:
        HARD_IDS = {t["id"] for t in load_tasks()}
    return HARD_IDS


def install(run_module=None):
    """Wire the hard tier into the harness. Idempotent. With `run_module`, `--tasks <hard id>` finds hard tasks."""
    import checks
    import fixtures
    import realapps
    if getattr(checks, "_hard_installed", False):
        return
    checks._hard_installed = True

    orig_eval = checks.evaluate

    def evaluate(node, ctx):
        if isinstance(node, dict) and "hard" in node:
            return evaluate_hard(node["hard"], ctx)
        return orig_eval(node, ctx)
    checks.evaluate = evaluate

    orig_setup = realapps.setup_task

    def setup_task(name, bench, benchkit=checks.BENCHKIT):
        if name in SETUPS:
            return setup(name, bench)
        return orig_setup(name, bench, benchkit)
    realapps.setup_task = setup_task
    for k, v in EXTRA_BUNDLES.items():
        realapps.BUNDLES.setdefault(k, v)

    Session = realapps.RealAppSession
    orig_s, orig_t = Session.setup, Session.teardown

    def s_setup(self):
        man = orig_s(self)
        if self.open_apps and self.task.get("live_setup"):
            man.update(live_setup(self.task, self.bench))
            (self.run_dir / "manifest.json").write_text(json.dumps(man))
        return man

    def s_teardown(self, keep=False):
        if self.task.get("live_setup"):
            self.notes += live_cleanup(self.task, self.bench)
        return orig_t(self, keep)
    Session.setup, Session.teardown = s_setup, s_teardown

    orig_fx = fixtures.real_fixture

    def real_fixture(task_id, kind, bench, manifest, benchkit=checks.BENCHKIT):
        if task_id in _ids():
            return fixture(task_id, kind, bench, manifest)
        return orig_fx(task_id, kind, bench, manifest, benchkit)
    fixtures.real_fixture = real_fixture

    if run_module is not None:
        orig_load = run_module.load_tasks

        def load(suite, ids=None):
            if suite == "hard":
                hard = load_tasks()
                return [t for t in hard if not ids or t["id"] in set(ids)]
            if not ids:
                return orig_load(suite, ids)
            hard = [t for t in load_tasks() if t["id"] in set(ids)]
            rest = [i for i in ids if i not in {t["id"] for t in hard}]
            return (orig_load(suite, rest) if rest else []) + hard
        run_module.load_tasks = load
