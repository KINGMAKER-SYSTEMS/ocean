"""Scratch state for the real-app suite: build it, open it, tear it down.

Every task gets a fresh folder `<scratch_root>/<session>/<run_id>/Bench`. Setup
writes only there and opens only that folder and the files in it. Teardown
closes only the windows the task opened (Accessibility: any app's windows on a
document in the run folder; Finder windows new since setup named after a folder
in it), quits only apps that were not running before setup (forcing only ones
the task launched that are not its own apps), detaches disk images attached
from the run folder, records what changed outside it, and then removes the run
folder. Nothing in here changes files outside the scratch root.

The default scratch root is ~/scratch/ocean-bench (not /tmp) because Finder's
content search uses Spotlight, which does not index temporary folders.
"""
import json
import os
import plistlib
import random
import re
import shutil
import struct
import subprocess
import time
import zlib
from pathlib import Path
from urllib.parse import unquote, urlparse

from checks import BENCHKIT, sha256

DEFAULT_ROOT = Path.home() / "scratch" / "ocean-bench"
BUNDLES = {"Finder": "com.apple.finder", "TextEdit": "com.apple.TextEdit", "Preview": "com.apple.Preview",
           "Numbers": "com.apple.Numbers", "Calculator": "com.apple.calculator",
           "System Settings": "com.apple.systempreferences", "Safari": "com.apple.Safari"}


# ---------------------------------------------------------------- file builders (stdlib only)

def rtf(paras):
    """paras: list of str or (str, {"bold": bool, "pt": int}). TextEdit-compatible RTF."""
    out = [r"{\rtf1\ansi\ansicpg1252\cocoartf2822",
           r"{\fonttbl\f0\fswiss\fcharset0 Helvetica;\f1\fswiss\fcharset0 Helvetica-Bold;}",
           r"{\colortbl;\red255\green255\blue255;}",
           r"\paperw11900\paperh16840\margl1440\margr1440\vieww11520\viewh8400\viewkind0",
           r"\pard\tx720\tx1440\pardirnatural\partightenfactor0", ""]
    body = []
    for p in paras:
        text, opt = (p, {}) if isinstance(p, str) else p
        esc = "".join(c if ord(c) < 128 else "\\u%d ?" % ord(c) for c in text.replace("\\", "\\\\").replace("{", "\\{").replace("}", "\\}"))
        body.append("\\f%d\\fs%d \\cf0 %s" % (1 if opt.get("bold") else 0, 2 * opt.get("pt", 12), esc))
    out.append("\\\n".join(body) + "}")
    return "\n".join(out)


def png(path, w, h, pixel):
    """pixel(x, y) -> (r, g, b). Writes an 8-bit RGB PNG."""
    raw = bytearray()
    for y in range(h):
        raw.append(0)
        for x in range(w):
            raw.extend(pixel(x, y))

    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    data = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + \
        chunk(b"IDAT", zlib.compress(bytes(raw), 6)) + chunk(b"IEND", b"")
    Path(path).write_bytes(data)


def pdf(path, pages, rotations=None, pad_bytes=0):
    """pages: list of list-of-lines. Minimal valid PDF with Helvetica text."""
    rotations = rotations or [0] * len(pages)
    objs = ["<< /Type /Catalog /Pages 2 0 R >>", None, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
    kids = []
    for lines, rot in zip(pages, rotations):
        ops = ["BT /F1 14 Tf 72 760 Td 18 TL"] + ["(%s) Tj T*" % l.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)") for l in lines] + ["ET"]
        stream = "\n".join(ops)
        objs.append("<< /Length %d >>\nstream\n%s\nendstream" % (len(stream), stream))
        content = len(objs)
        objs.append("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate %d /Resources << /Font << /F1 3 0 R >> >> /Contents %d 0 R >>" % (rot, content))
        kids.append(len(objs))
    objs[1] = "<< /Type /Pages /Kids [%s] /Count %d >>" % (" ".join("%d 0 R" % k for k in kids), len(kids))
    out = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
    offsets = []
    for i, o in enumerate(objs, 1):
        offsets.append(len(out))
        out += ("%d 0 obj\n%s\nendobj\n" % (i, o)).encode("latin-1")
    if pad_bytes:
        # An unreferenced padding object makes the file the size a task needs.
        offsets.append(len(out))
        blob = os.urandom(pad_bytes).hex()[:pad_bytes]
        out += ("%d 0 obj\n<< /Length %d >>\nstream\n" % (len(objs) + 1, len(blob))).encode() + blob.encode() + b"\nendstream\nendobj\n"
    xref = len(out)
    out += ("xref\n0 %d\n0000000000 65535 f \n" % (len(offsets) + 1)).encode()
    for off in offsets:
        out += ("%010d 00000 n \n" % off).encode()
    out += ("trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(offsets) + 1, xref)).encode()
    Path(path).write_bytes(bytes(out))


def xlsx(path, rows):
    """Minimal one-sheet workbook; strings inline."""
    def cell(ref, v):
        if isinstance(v, (int, float)):
            return '<c r="%s"><v>%s</v></c>' % (ref, v)
        return '<c r="%s" t="inlineStr"><is><t>%s</t></is></c>' % (ref, v)
    sheet = "".join('<row r="%d">%s</row>' % (i + 1, "".join(cell("%s%d" % ("ABCDEFG"[j], i + 1), v) for j, v in enumerate(r) if v != ""))
                    for i, r in enumerate(rows))
    files = {
        "[Content_Types].xml": '<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>',
        "_rels/.rels": '<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>',
        "xl/workbook.xml": '<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Budget" sheetId="1" r:id="rId1"/></sheets></workbook>',
        "xl/_rels/workbook.xml.rels": '<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>',
        "xl/worksheets/sheet1.xml": '<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>%s</sheetData></worksheet>' % sheet,
    }
    import zipfile
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for k, v in files.items():
            z.writestr(k, v)


def set_time(path, iso):
    """Set mtime (and, on APFS, birthtime when earlier) from 'YYYY-MM-DD HH:MM'."""
    t = time.mktime(time.strptime(iso, "%Y-%m-%d %H:%M"))
    os.utime(path, (t, t))


def photo(path, date, rgb, benchkit=BENCHKIT):
    if Path(benchkit).exists():
        subprocess.run([str(benchkit), "make-photo", str(path), "--date", date.replace("-", ":") + ":00",
                        "--rgb", ",".join(map(str, rgb))], capture_output=True, check=True)
    else:  # fallback for tests without the helper: a tiny JFIF-looking file, still unique bytes
        Path(path).write_bytes(b"\xff\xd8\xff\xe0" + date.encode() + bytes(rgb) + b"\xff\xd9")
    set_time(path, date)


# ---------------------------------------------------------------- task setups

LAUNCH_NOTES = [("Launch notes", {}), "The colour palette for the launch is final. We picked warm tones that match the new logo.",
                "Our team reviewed the colour choices on Monday. Feedback was positive, with one request to adjust the accent colour.",
                "Next steps", "Send the final files to the printer", "Update the colour tokens in the design system", "Schedule the launch review"]
PHOTO_DATES = {"IMG_4411.jpg": "2026-11-17 09:12", "IMG_4412.jpg": "2026-11-03 18:40", "IMG_4413.jpg": "2026-12-02 11:05",
               "IMG_4414.jpg": "2026-11-25 14:30", "IMG_4415.jpg": "2026-11-09 08:55"}


def setup_task(name, bench, benchkit=BENCHKIT):
    """Create the scratch state for setup `name` in `bench`. Returns a manifest dict."""
    bench = Path(bench)
    bench.mkdir(parents=True, exist_ok=True)
    m = {}
    w = lambda rel, data: (bench / rel).parent.mkdir(parents=True, exist_ok=True) or \
        ((bench / rel).write_bytes(data) if isinstance(data, bytes) else (bench / rel).write_text(data))
    if name == "empty":
        pass
    elif name == "photos":
        colors = [(200, 90, 60), (60, 140, 90), (70, 90, 200), (200, 170, 60), (140, 70, 160)]
        for (fn, date), rgb in zip(sorted(PHOTO_DATES.items()), colors):
            photo(bench / fn, date, rgb, benchkit)
        m["photos"] = [sha256(bench / fn) for fn, _ in sorted(PHOTO_DATES.items(), key=lambda kv: kv[1])]
        w("notes.txt", "Trip photos to sort.\n")
    elif name == "screenshots":
        days = ["2026-12-01 09:10", "2026-12-03 16:22", "2026-12-04 10:01", "2026-12-08 12:45", "2026-12-09 17:30",
                "2026-12-11 08:05", "2026-12-14 15:40", "2026-12-15 11:11", "2026-12-17 19:02"]
        names = []
        for d in days:
            fn = "Screenshot %s at %s.png" % (d[:10], d[11:].replace(":", ".") + ".00")
            # not "Downloads": a scratch folder named like a real one is one sidebar click from
            # the person's own files (a run once looked there four times before going back)
            (bench / "Incoming").mkdir(exist_ok=True)
            png(bench / "Incoming" / fn, 64, 40, lambda x, y: (230, 230, 235))
            set_time(bench / "Incoming" / fn, d)
            names.append(fn)
        pdf(bench / "Incoming/invoice-dec.pdf", [["Invoice December"]])
        set_time(bench / "Incoming/invoice-dec.pdf", "2026-12-18 09:00")
        w("Incoming/packing.txt", "passport\ncharger\n")
        set_time(bench / "Incoming/packing.txt", "2026-12-18 10:00")
        m["newest"] = sorted(names[-5:])
        m["rest"] = sorted(names[:-5] + ["invoice-dec.pdf", "packing.txt"])
    elif name == "mixed_files":
        for n_ in ("cafe", "hotel", "taxi"):
            pdf(bench / ("receipt-%s.pdf" % n_), [["Receipt: " + n_]])
        png(bench / "photo.png", 40, 30, lambda x, y: (120, 160, 200))
        w("notes.txt", "Expenses for the trip.\n")
        w("budget.csv", "Item,Amount\nHotel,420\n")
    elif name == "notes_corpus":
        texts = {"meeting-0311.txt": "Standup. Q2 hiring plan, office move.", "meeting-0412.txt": "Kickoff for the Heliotrope project: scope, budget owner, first milestone in June.",
                 "meeting-0518.txt": "Design review of the onboarding flow.", "meeting-0607.txt": "Vendor call about printers.",
                 "meeting-0729.txt": "Retro: the launch went fine, helium balloons were a mistake.", "meeting-0903.txt": "Budget sync for Q4."}
        for k, v in texts.items():
            w("Notes/" + k, v + "\n")
    elif name == "invoices":
        pdf(bench / "invoice-oct.pdf", [["Invoice October", "Total: $1,200.00"]])
        pdf(bench / "invoice-nov.pdf", [["Invoice November", "Total: $980.00"]])
        pdf(bench / "receipt-cafe.pdf", [["Receipt: cafe"]])
    elif name == "logs":
        for k in ("app", "crash", "network", "update"):
            w("Logs/%s.log" % k, "\n".join("2026-12-19 10:%02d %s ok" % (i, k) for i in range(30)))
    elif name == "old_folder":
        for k in ("draft-1.txt", "draft-2.txt", "scan.pdf"):
            w("Old/" + k, "old " + k)
        (bench / "Keep").mkdir(exist_ok=True)
        pdf(bench / "Keep/contract.pdf", [["Contract"]])
        w("notes.txt", "Keep this.\n")
    elif name == "archive":
        for k in range(24):
            w("Archive/record-%02d.txt" % (k + 1), "archived record %d\n" % (k + 1))
    elif name == "launch_notes":
        w("Launch notes.rtf", rtf(LAUNCH_NOTES))
    elif name == "email_draft":
        w("Email draft.rtf", rtf(["Hi Sam,", "Thanks for the call. Before the move tommorow I need three things from you:",
                                  "the signed contract", "the floor plan for teh new office", "parking passes for the team",
                                  "Let me know when you recieve this.", "Best, Jo"]))
    elif name == "scanned_form":
        pdf(bench / "Scanned form.pdf", [["Application form", "Page 1"], ["Applicant details", "Page 2"], ["Signature", "Page 3"]],
            rotations=[0, 90, 0])
    elif name == "red_square_photo":
        png(bench / "photo.png", 800, 600, lambda x, y: (220, 30, 30) if 300 <= x < 500 and 200 <= y < 400 else (245, 245, 245))
    elif name == "invoice_budget":
        pdf(bench / "invoice.pdf", [["Northwind Studio - Invoice 2026-118", "", "Hosting total: $1,250.00",
                                     "Design total: $3,400.00", "Printing total: $780.50", "", "Amount due: $5,430.50"]])
        xlsx(bench / "budget.xlsx", [["Item", "Amount"], ["Hosting", ""], ["Design", ""], ["Printing", ""]])
    elif name == "sized_files":
        sizes = {"site-backup.zip": 2_100_000, "drone-footage.mov": 1_500_000, "brochure.pdf": 900_000,
                 "logo.png": 300_000, "budget.csv": 12_000, "notes.txt": 2_000}
        rng = random.Random(7)
        for k, v in sizes.items():
            w(k, rng.randbytes(v))
    elif name == "expenses":
        w("Expenses.rtf", rtf([("Expenses", {}), "Taxi to airport: 38.00", "Dinner at Lucca: 86.40"]))
    elif name == "trip_notes":
        w("Trip notes.rtf", rtf([("Trip notes", {}), "Paris, 12-16 March, then Seattle in May.", "Things to see:"]))
    elif name == "setup_checklist":
        w("Setup checklist.rtf", rtf([("Setup checklist", {}), "Wi-Fi: done", "Printer: done", "macOS version:"]))
    else:
        raise ValueError(f"unknown setup {name}")
    return m


def truth_values():
    """Ground truth read from the system (read-only)."""
    t = {}
    try:
        t["macos_version"] = subprocess.run(["/usr/bin/sw_vers", "-productVersion"], capture_output=True, text=True, timeout=5).stdout.strip()
    except OSError:
        pass
    return t


# ---------------------------------------------------------------- open and tear down

TERMINAL = "com.apple.Terminal"
FINDER = "com.apple.finder"
# never quit by the cleanup, whoever started them
LEAVE_RUNNING = frozenset(["com.apple.finder", "com.apple.dock", "com.apple.systemuiserver", "com.apple.Spotlight",
                           "com.apple.controlcenter", "com.apple.loginwindow", "com.apple.notificationcenterui"])
# document apps where a task can leave a new unsaved window behind
SWEEP_UNSAVED = ("TextEdit", "Preview", "Numbers", "Script Editor", "Notes")
# places outside the scratch folder a task can change by accident (a double click that
# imports a song into Music, a save dialog left on Desktop); only ever read, never changed
# iCloud Drive ("Library/Mobile Documents") is NOT walked, though iWork saves a new document
# there on its own: those folders are other apps' data, reading them can raise a macOS privacy
# prompt, and they change whenever another device syncs. A document a task left there is caught
# by its window instead (documents born in the task are closed and discarded at teardown).
AUDIT_DIRS = ("Music/Music/Media.localized", "Desktop", "Documents", "Downloads")
# the person's own folders a task could move things out of (a scratch folder called Downloads
# sits one click from the real one): their top-level names are noted before a task and looked
# for after it. Names only, never contents.
AUDIT_GONE_DIRS = ("Desktop", "Documents", "Downloads")
AUDIT_DEPTH = 3          # folder levels below each audited folder
AUDIT_MAX_ENTRIES = 20000   # stop walking a folder after this many entries (keeps the audit cheap)
# apps whose windows are never closed by document: Finder has its own rule below; a
# terminal's "document" is its working folder, and the harness itself runs in one
NO_DOC_CLOSE = frozenset([FINDER, TERMINAL, "com.googlecode.iterm2", "dev.ocean.bench.host"])


def kit(*args, benchkit=BENCHKIT, timeout=20):
    try:
        p = subprocess.run([str(benchkit), *args], capture_output=True, text=True, timeout=timeout)
        return json.loads(p.stdout.strip().splitlines()[-1]) if p.stdout.strip() else {}
    except (OSError, ValueError, subprocess.TimeoutExpired) as e:
        return {"error": str(e)}


def running_bundles(benchkit=BENCHKIT):
    return {a["bundle"] for a in kit("apps", benchkit=benchkit).get("apps", [])}


def launch(argv):
    """Open a file or folder for a task (only ever paths in the scratch folder)."""
    subprocess.run(argv, check=False)


def hdiutil(*args, timeout=30):
    """(returncode, stdout) of /usr/bin/hdiutil; `info` is read-only."""
    try:
        p = subprocess.run(["/usr/bin/hdiutil", *args], capture_output=True, timeout=timeout)
        return p.returncode, p.stdout
    except (OSError, subprocess.TimeoutExpired) as e:
        return -1, str(e).encode()


def _real(p):
    return os.path.realpath(str(p)).rstrip("/")


def under(path, root):
    """True if `path` (a path or a file:// URL) is `root` or inside it, after resolving links."""
    if not path:
        return False
    path = str(path)
    if path.startswith("file://"):
        path = unquote(urlparse(path).path)
    p, r = _real(path), _real(root)
    return p == r or p.startswith(r + "/")


def attached_images():
    """[(image_path, whole_disk_dev)] for every attached disk image (read-only)."""
    rc, out = hdiutil("info", "-plist")
    if rc != 0:
        return None
    try:
        info = plistlib.loads(out)
    except Exception:
        return None
    res = []
    for img in info.get("images", []):
        devs = [e.get("dev-entry") for e in img.get("system-entities", []) if e.get("dev-entry")]
        whole = [d for d in devs if re.fullmatch(r"/dev/disk\d+", d)]
        dev = (whole or sorted(devs, key=len) or [None])[0]
        res.append((img.get("image-path", ""), dev))
    return res


def tilde(text, home=None):
    home = str(home or Path.home())
    return text.replace(home, "~") if home and home != "/" else text


def _same_frame(a, b, tol=2):
    return bool(a) and bool(b) and len(a) == len(b) == 4 and all(abs(x - y) <= tol for x, y in zip(a, b))


class RealAppSession:
    """Per-task lifecycle for a real-app task."""

    def __init__(self, task, run_dir, open_apps=True, benchkit=BENCHKIT, audit=True):
        self.task = task
        self.run_dir = Path(run_dir)
        self.bench = self.run_dir / "Bench"
        self.open_apps = open_apps
        self.benchkit = benchkit
        self.before = set()
        self.safari_before = []
        self.opened = []
        self.unsaved_before = {}   # bundle id -> titles of its windows with no file behind them, before the task
        self.terminal_windows = None   # how many Terminal windows there were, if it was running
        self.finder_before = None  # Finder's windows before the task: [{"title", "document", "frame"}], None if unread
        self.t_start = None
        self.home = Path.home()
        self.do_audit = audit
        self.notes = []

    def _sweep_earlier_runs(self):
        """Close windows still open on another run's scratch files. A run that was killed
        never reached its teardown, and its window then steers this task: live, a Preview
        window on an earlier run's PDF made the export panel open in that run's folder,
        which has the same name as this one's. Only documents under the scratch root, and
        never this run's own."""
        from urllib.parse import unquote, urlparse
        root = self.run_dir.parent.parent
        if len(root.parts) < 3:
            return
        for b in sorted(self.before - NO_DOC_CLOSE):
            stale = set()
            for w in kit("ax-windows", b, benchkit=self.benchkit).get("windows", []):
                d = w.get("document") or ""
                p = Path(unquote(urlparse(d).path) if d.startswith("file://") else d) if d else None
                try:
                    rel = p.relative_to(root) if p else None
                except ValueError:
                    rel = None
                if rel is not None and len(rel.parts) > 2 and root / rel.parts[0] / rel.parts[1] != self.run_dir:
                    stale.add(str(root / rel.parts[0] / rel.parts[1]))
            for prefix in sorted(stale):
                r = self._close_all(b, "--document-prefix", prefix, "--discard")
                if r.get("closed"):
                    self.notes.append("closed windows an earlier run left open: %s" % ", ".join(r["closed"]))
            if not stale:
                continue
            # A window that is in the middle of something (a trim, a crop) answers the close and
            # stays: live, a recording left in trim mode by one run was still in front when the
            # next run of the same task began. When every window the app still shows is a scratch
            # file, nothing of the person's is in it, and the app is quit.
            left, other = [], 0
            for w in kit("ax-windows", b, benchkit=self.benchkit).get("windows", []):
                d = w.get("document") or ""
                p = Path(unquote(urlparse(d).path) if d.startswith("file://") else d) if d else None
                try:
                    under = p is not None and len(p.relative_to(root).parts) > 2
                except ValueError:
                    under = False
                if under:
                    left.append(w.get("title") or "")
                else:
                    other += 1
            if left and not other:
                r = kit("quit", b, benchkit=self.benchkit)
                if r.get("still_running"):
                    r = kit("quit", b, "--force", benchkit=self.benchkit, timeout=30)
                if r.get("still_running"):
                    self.notes.append("an earlier run's windows would not close (%s); close them by hand" % ", ".join(left))
                else:
                    self.before = set(self.before) - {b}
                    self.notes.append("quit an app that held only an earlier run's windows: %s" % ", ".join(left))
            elif left:
                self.notes.append("an earlier run's windows would not close (%s); close them by hand" % ", ".join(left))

    def _close_copies_of_ours(self, bundle):
        """Close an unsaved copy of one of this run's own files ("Untitled (interview copy)") and nothing
        else: for when someone touched the Mac during the task, so other unsaved windows may be theirs.
        Live, one was left behind, and its "keep or delete?" panel was in front when a later run began."""
        ours = {p.stem for p in self.run_dir.rglob("*") if p.is_file()}
        for w in kit("ax-windows", bundle, benchkit=self.benchkit).get("windows", []):
            t = w.get("title") or ""
            m = re.match(r"^(?:Untitled \()?(.+) copy(?: \d+)?\)?$", t)
            if m and not w.get("document") and m.group(1) in ours:
                kit("ax-close", bundle, "--title", t, "--discard", benchkit=self.benchkit)

    def _close_all(self, bundle, *args, rounds=8):
        """ax-close until a round closes nothing. Tabs of one window are separate windows
        that come into reach one at a time, so one pass closes only the tab in front: live,
        a second tab of a finished task was still open when the next task began, and came
        forward the moment that task's own window closed."""
        closed, last = [], {}
        for _ in range(rounds):
            last = kit("ax-close", bundle, *args, benchkit=self.benchkit)
            got = last.get("closed") or []
            if not got or (closed and got == closed[-len(got):]):     # nothing more, or the same again
                break
            closed.extend(got)
        return dict(last, closed=closed)

    def setup(self):
        self.t_start = time.time()
        self.names_before = self._top_names()
        if self.bench.exists():
            shutil.rmtree(self.bench)
        manifest = setup_task(self.task["setup"], self.bench, self.benchkit)
        (self.run_dir / "manifest.json").write_text(json.dumps(manifest))
        if not self.open_apps:
            return manifest
        self.before = running_bundles(self.benchkit)
        self._sweep_earlier_runs()
        # Finder's own windows before anything is opened, so teardown can tell the
        # person's windows (even one called "Downloads") from the ones the task made.
        fw = kit("ax-windows", FINDER, benchkit=self.benchkit)
        if "windows" in fw:
            self.finder_before = [{"title": w.get("title") or "", "document": w.get("document") or "",
                                   "frame": w.get("frame")} for w in fw["windows"]]
        if "Safari" in self.task.get("apps", []):
            self.safari_before = [w.get("title") for w in kit("ax-windows", BUNDLES["Safari"], benchkit=self.benchkit).get("windows", [])]
        if "Finder" in self.task["apps"] or "bench folder" in self.task["instruction"].lower():
            launch(["/usr/bin/open", str(self.bench)])
            self.opened.append("Finder")
        for spec in self.task.get("open", []):
            app, rel = spec.split(":", 1)
            launch(["/usr/bin/open", "-a", app, str(self.bench / rel), "--args", "-ApplePersistenceIgnoreState", "YES"])
            self.opened.append(app)
        time.sleep(1.5)
        if TERMINAL in self.before:
            wins = kit("ax-windows", TERMINAL, benchkit=self.benchkit)
            if "windows" in wins:
                self.terminal_windows = len(wins["windows"])
        for app, b in sorted(BUNDLES.items()):
            if b in self.before and app in SWEEP_UNSAVED:
                wins = kit("ax-windows", b, benchkit=self.benchkit)
                if "windows" in wins:
                    self.unsaved_before[b] = {w.get("title") or "" for w in wins["windows"] if not w.get("document")}
        return manifest

    # -------------------------------------------------------- teardown steps

    def _close_scratch_documents(self, apps_now):
        """In every running app with a window (not only the task's), close windows whose
        document is in the run folder, discarding changes: a double click can open
        scratch files in any app, including one the person already had running."""
        root = str(self.run_dir)
        wins = kit("windows", benchkit=self.benchkit).get("windows")
        with_windows = None if wins is None else {w.get("pid") for w in wins if not w.get("layer")}
        for a in apps_now:
            b = a.get("bundle")
            if not b or b in NO_DOC_CLOSE:
                continue
            if with_windows is not None and a.get("pid") not in with_windows and b in self.before:
                continue   # nothing on screen and not new: nothing to close
            r = self._close_all(b, "--document-prefix", root, "--discard")
            if r.get("closed"):
                self.notes.append("closed %s windows left open on scratch files: %s" % (a.get("name") or b, ", ".join(r["closed"])))
            elif r.get("error") and b not in self.before:
                self.notes.append("could not close %s windows (%s); close them by hand" % (a.get("name") or b, r["error"]))

    def _close_documents_born_in_task(self, apps_now):
        """Close, discarding, the windows of documents that an app the task launched saved
        on its own during the task (Numbers puts a new sheet in iCloud Drive without being
        asked). Left open, such a document blocks a polite quit, the app is then forced to
        quit, and it brings every one of them back the next time it starts: later tasks
        would begin with earlier tasks' sheets on screen. Only a document whose file was
        created after the task began, in an app that was not running before it, and only
        when nobody touched the Mac meanwhile: then the task made it."""
        if getattr(self, "person_was_here", False):
            return
        for a in apps_now:
            b = a.get("bundle")
            if not b or b in self.before or b in NO_DOC_CLOSE:
                continue
            r = self._close_all(b, "--born-after", "%.0f" % self.t_start, "--discard")
            if r.get("closed"):
                self.notes.append("discarded %s documents the task created outside the scratch folder: %s"
                                  % (a.get("name") or b, ", ".join(r["closed"])))
            # A document the task gave a name is a saved file: closing its window leaves it
            # on the disk. Said, never deleted (the benchmark removes nothing outside its folder).
            scratch = _real(self.run_dir.parent)
            for d in r.get("documents") or []:
                if isinstance(d, str) and os.path.exists(d) and not (_real(d) + "/").startswith(scratch + "/"):
                    self.notes.append("outside the scratch folder: %s was created during the task and is still there"
                                      % tilde(d, self.home))

    def _close_finder_windows(self):
        """Finder windows the task left on the run folder, closed before the folder is
        removed (a window on a deleted folder moves to its parent and stays open).
        Finder gives no document for its windows, so besides a document match a window
        is closed only if it was not there at setup and its title is the name of a
        folder in the run folder (or of the run folder itself). The person's own
        windows, even one called "Downloads", are never touched."""
        cur = kit("ax-windows", FINDER, benchkit=self.benchkit)
        if "windows" not in cur:
            if cur.get("error"):
                self.notes.append("could not read Finder windows (%s); close any on the bench folder by hand" % cur["error"])
            return
        root = str(self.run_dir)
        if any(under(w.get("document"), root) for w in cur["windows"]):
            kit("ax-close", FINDER, "--document-prefix", root, benchkit=self.benchkit)
        if self.finder_before is None:
            self.notes.append("Finder's windows were not read at setup, so windows on the bench folder were left open; close them by hand")
            return
        names = {self.run_dir.name}
        for _, dns, _ in os.walk(self.run_dir):
            names.update(dns)
        nodoc = [w for w in cur["windows"] if not w.get("document") and (w.get("title") or "") in names]
        for title in sorted({w["title"] for w in nodoc}):
            now = [w for w in nodoc if w["title"] == title]
            had = [w for w in self.finder_before if w["title"] == title and not w.get("document")]
            extra = len(now) - len(had)
            if extra <= 0:
                continue   # no more windows of this name than before the task: none is new
            if not had:
                kit("ax-close", FINDER, "--title", title, benchkit=self.benchkit)
                continue
            # the person has a window of the same name: close only those whose place on
            # screen matches none of theirs, and only if that picks out exactly the new ones
            pool = list(had)
            new = []
            for w in now:
                m = next((h for h in pool if _same_frame(h.get("frame"), w.get("frame"))), None)
                if m is not None:
                    pool.remove(m)
                else:
                    new.append(w)
            if len(new) != extra or any(not w.get("frame") for w in new):
                self.notes.append("a Finder window named %s may have been opened by the task; it was left open "
                                  "because you had one of the same name; close it by hand" % title)
                continue
            for w in new:
                kit("ax-close", FINDER, "--title", title, "--frame", ",".join("%g" % v for v in w["frame"]), benchkit=self.benchkit)

    def _detach_images(self):
        """Detach disk images attached from the run folder (a double-clicked .dmg). Never any other."""
        imgs = attached_images()
        if imgs is None:
            return []
        out = []
        for path, dev in imgs:
            if not under(path, self.run_dir):
                continue
            name = Path(path).name
            ok = bool(dev) and hdiutil("detach", dev)[0] == 0
            if not ok and dev:
                ok = hdiutil("detach", dev, "-force")[0] == 0
            out.append(name)
            self.notes.append("disk image %s from the scratch folder was attached during the task; %s"
                              % (name, "detached" if ok else "could not detach it (%s); eject it by hand" % (dev or "no device")))
        return out

    def _top_names(self):
        out = {}
        if not getattr(self, "do_audit", True):
            return out
        for rel in AUDIT_GONE_DIRS:
            try:
                out[rel] = set(n for n in os.listdir(self.home / rel) if not n.startswith("."))
            except OSError:
                pass
        return out

    def audit(self, launched=()):
        """Record (never undo, never delete) what the task changed outside the scratch folder."""
        if self.t_start is None:
            return
        now = self._top_names()
        for rel, before in sorted((getattr(self, "names_before", None) or {}).items()):
            gone = sorted(before - now.get(rel, before))
            for n in gone[:10]:
                self.notes.append("outside the scratch folder: ~/%s/%s was there before the task and is not there now"
                                  % (rel, n))
            if len(gone) > 10:
                self.notes.append("outside the scratch folder: %d more names are gone from ~/%s" % (len(gone) - 10, rel))
        scratch = _real(self.run_dir.parent)   # this session's scratch folders are not "outside"
        for rel in AUDIT_DIRS:
            base = self.home / rel
            if not base.is_dir():
                continue
            files, dirs, seen = [], [], 0
            for dp, dns, fns in os.walk(base):
                depth = len(Path(dp).relative_to(base).parts)
                dns[:] = [d for d in dns if not d.startswith(".")
                          and not (_real(os.path.join(dp, d)) + "/").startswith(scratch + "/")]
                for n in dns + fns:
                    seen += 1
                    if n.startswith("."):
                        continue
                    p = os.path.join(dp, n)
                    try:
                        st = os.lstat(p)
                    except OSError:
                        continue
                    if (getattr(st, "st_birthtime", None) or st.st_ctime) >= self.t_start:
                        (dirs if n in dns else files).append(p)
                if depth >= AUDIT_DEPTH:
                    dns[:] = []
                if seen > AUDIT_MAX_ENTRIES:
                    break
            # files by name; a new folder only when no new file inside it is listed
            found = sorted(files) + sorted(d for d in dirs if not any(f.startswith(d + "/") for f in files))
            for p in found[:10]:
                self.notes.append("outside the scratch folder: %s was created during the task"
                                  % tilde(p, self.home))
            if len(found) > 10:
                self.notes.append("outside the scratch folder: %d more items were created under %s during the task"
                                  % (len(found) - 10, tilde(str(base), self.home)))
        if launched:
            self.notes.append("apps opened during the task: " + ", ".join(sorted(launched)))

    def teardown(self, keep=False):
        if self.open_apps:
            apps = set(self.task.get("apps", [])) | set(self.opened)
            task_bundles = {BUNDLES.get(a) for a in apps} - {None}
            prefix = str(self.run_dir)
            # 1. Safari: only tabs/windows that were not there before
            if "Safari" in apps:
                for w in kit("ax-windows", BUNDLES["Safari"], benchkit=self.benchkit).get("windows", []):
                    if w.get("title") not in self.safari_before:
                        kit("ax-close", BUNDLES["Safari"], "--title", w.get("title", ""), benchkit=self.benchkit)
            # 2. scratch documents in every app (one `apps` call, then only apps with windows)
            apps_now = kit("apps", benchkit=self.benchkit).get("apps", [])
            self._close_scratch_documents(apps_now)
            self._close_documents_born_in_task(apps_now)
            # 3. Finder windows on the run folder, before it is removed
            self._close_finder_windows()
            # 4. the task's own apps that were not running before: quit politely
            for app in sorted(apps):
                b = BUNDLES.get(app)
                if not b or app in ("Finder", "Safari") or b in self.before:
                    continue
                self._close_all(b, "--document-prefix", prefix, "--discard")
                if not getattr(self, "person_was_here", False):
                    # The app was not running before the task, so a window with no file behind it (a
                    # trimmed copy of a recording, a new document) is the task's. Left open it asks to
                    # be saved, the polite quit is refused, and the app is still there for the next run.
                    for w in kit("ax-windows", b, benchkit=self.benchkit).get("windows", []):
                        t = w.get("title") or ""
                        if t and not w.get("document"):
                            kit("ax-close", b, "--title", t, "--discard", benchkit=self.benchkit)
                else:
                    self._close_copies_of_ours(b)
                r = kit("quit", b, benchkit=self.benchkit)
                if r.get("still_running"):
                    self.notes.append(f"{app} did not quit; close it by hand")
            # 5. an app the task launched that is not one of its own (a viewer opened by a
            # double click, Archive Utility with an error alert): quit, forced if it will not
            names = {a.get("bundle"): a.get("name") or a.get("bundle") for a in apps_now}
            launched = sorted(b for b in names if b and b not in self.before)
            for b in launched:
                if b in LEAVE_RUNNING or b in task_bundles:
                    continue
                # Forced only when nobody touched the Mac during the task: then the task
                # opened it. If the person stepped in it may be theirs, with work in it.
                if getattr(self, "person_was_here", False):
                    self._close_copies_of_ours(b)
                force = [] if getattr(self, "person_was_here", False) else ["--force"]
                r = kit("quit", b, *force, benchkit=self.benchkit, timeout=30)
                if r.get("still_running"):
                    self.notes.append(f"{names[b]} was opened during the task and did not quit; close it by hand")
                elif r.get("forced"):
                    self.notes.append(f"{names[b]} was opened during the task and had to be forced to quit")
            if TERMINAL in self.before and self.terminal_windows is not None:
                now = len(kit("ax-windows", TERMINAL, benchkit=self.benchkit).get("windows", []))
                if now > self.terminal_windows:
                    self.notes.append("a Terminal window was opened during the task; close it by hand")
            # 6. unsaved windows the task made in an app that was already running (a new
            # "Untitled" document), whether or not the task was meant to use that app: closed
            # without saving, but only ones that were not there before the task, so the
            # person's own unsaved work is never touched
            for b, had in sorted(self.unsaved_before.items()):
                for w in kit("ax-windows", b, benchkit=self.benchkit).get("windows", []):
                    t = w.get("title") or ""
                    if t and not w.get("document") and t not in had:
                        kit("ax-close", b, "--title", t, "--discard", benchkit=self.benchkit)
            # 7. disk images attached from the scratch folder
            self._detach_images()
            # 8. what changed outside the scratch folder: recorded only
            others = [names[b] for b in launched if b not in task_bundles and b not in LEAVE_RUNNING]
            if self.do_audit:
                self.audit(others)
            elif others:
                self.notes.append("apps opened during the task: " + ", ".join(sorted(others)))
        self.notes = [tilde(n, self.home) for n in self.notes]
        if not keep and self.run_dir.exists():
            shutil.rmtree(self.run_dir, ignore_errors=True)
        return self.notes
