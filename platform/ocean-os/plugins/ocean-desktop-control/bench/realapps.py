"""Scratch state for the real-app suite: build it, open it, tear it down.

Every task gets a fresh folder `<scratch_root>/<session>/<run_id>/Bench`. Setup
writes only there and opens only that folder and the files in it. Teardown
closes only the windows the task opened (Accessibility, by document path or
folder title), quits only apps that were not running before setup, and then
removes the run folder. Nothing in here touches files outside the scratch root.

The default scratch root is ~/scratch/ocean-bench (not /tmp) because Finder's
content search uses Spotlight, which does not index temporary folders.
"""
import json
import os
import random
import shutil
import struct
import subprocess
import time
import zlib
from pathlib import Path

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
            (bench / "Downloads").mkdir(exist_ok=True)
            png(bench / "Downloads" / fn, 64, 40, lambda x, y: (230, 230, 235))
            set_time(bench / "Downloads" / fn, d)
            names.append(fn)
        pdf(bench / "Downloads/invoice-dec.pdf", [["Invoice December"]])
        set_time(bench / "Downloads/invoice-dec.pdf", "2026-12-18 09:00")
        w("Downloads/packing.txt", "passport\ncharger\n")
        set_time(bench / "Downloads/packing.txt", "2026-12-18 10:00")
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
# never quit by the cleanup, whoever started them
LEAVE_RUNNING = frozenset(["com.apple.finder", "com.apple.dock", "com.apple.systemuiserver", "com.apple.Spotlight",
                           "com.apple.controlcenter", "com.apple.loginwindow", "com.apple.notificationcenterui"])
# document apps where a task can leave a new unsaved window behind
SWEEP_UNSAVED = ("TextEdit", "Preview", "Numbers", "Script Editor", "Notes")


def kit(*args, benchkit=BENCHKIT, timeout=20):
    try:
        p = subprocess.run([str(benchkit), *args], capture_output=True, text=True, timeout=timeout)
        return json.loads(p.stdout.strip().splitlines()[-1]) if p.stdout.strip() else {}
    except (OSError, ValueError, subprocess.TimeoutExpired) as e:
        return {"error": str(e)}


def running_bundles(benchkit=BENCHKIT):
    return {a["bundle"] for a in kit("apps", benchkit=benchkit).get("apps", [])}


class RealAppSession:
    """Per-task lifecycle for a real-app task."""

    def __init__(self, task, run_dir, open_apps=True, benchkit=BENCHKIT):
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
        self.notes = []

    def setup(self):
        if self.bench.exists():
            shutil.rmtree(self.bench)
        manifest = setup_task(self.task["setup"], self.bench, self.benchkit)
        (self.run_dir / "manifest.json").write_text(json.dumps(manifest))
        if not self.open_apps:
            return manifest
        self.before = running_bundles(self.benchkit)
        if "Safari" in self.task.get("apps", []):
            self.safari_before = [w.get("title") for w in kit("ax-windows", BUNDLES["Safari"], benchkit=self.benchkit).get("windows", [])]
        if "Finder" in self.task["apps"] or "bench folder" in self.task["instruction"].lower():
            subprocess.run(["/usr/bin/open", str(self.bench)], check=False)
            self.opened.append("Finder")
        for spec in self.task.get("open", []):
            app, rel = spec.split(":", 1)
            subprocess.run(["/usr/bin/open", "-a", app, str(self.bench / rel), "--args", "-ApplePersistenceIgnoreState", "YES"], check=False)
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

    def teardown(self, keep=False):
        if self.open_apps:
            prefix = str(self.bench)
            apps = set(self.task.get("apps", [])) | set(self.opened)
            for app in sorted(apps):
                b = BUNDLES.get(app)
                if not b:
                    continue
                if app == "Finder":
                    r = kit("ax-close", b, "--document-prefix", prefix, benchkit=self.benchkit)
                    # Only the uniquely named scratch folder by title; subfolders only by document path,
                    # so a user's own "Downloads" window is never touched.
                    kit("ax-close", b, "--title", "Bench", benchkit=self.benchkit)
                elif app == "Safari":
                    for w in kit("ax-windows", b, benchkit=self.benchkit).get("windows", []):
                        if w.get("title") not in self.safari_before:
                            r = kit("ax-close", b, "--title", w.get("title", ""), benchkit=self.benchkit)
                    continue
                elif b not in self.before:
                    kit("ax-close", b, "--document-prefix", prefix, "--discard", benchkit=self.benchkit)
                    r = kit("quit", b, benchkit=self.benchkit)
                    if r.get("still_running"):
                        self.notes.append(f"{app} did not quit; close it by hand")
                    continue
                else:
                    r = kit("ax-close", b, "--document-prefix", prefix, "--discard", benchkit=self.benchkit)
                if r.get("error"):
                    self.notes.append(f"could not close {app} windows ({r['error']}); close them by hand")
            # an app the task launched that is not one of its own (a viewer opened by a double
            # click, a terminal): quit, unless it has work to lose, in which case it says so
            for b in sorted(running_bundles(self.benchkit) - self.before - {BUNDLES.get(a) for a in apps}):
                if b in LEAVE_RUNNING:
                    continue
                r = kit("quit", b, benchkit=self.benchkit)
                if r.get("still_running"):
                    self.notes.append(f"{b} was opened during the task and did not quit; close it by hand")
            if TERMINAL in self.before and self.terminal_windows is not None:
                now = len(kit("ax-windows", TERMINAL, benchkit=self.benchkit).get("windows", []))
                if now > self.terminal_windows:
                    self.notes.append("a Terminal window was opened during the task; close it by hand")
            # unsaved windows the task made in an app that was already running (a new
            # "Untitled" document), whether or not the task was meant to use that app: closed
            # without saving, but only ones that were not there before the task, so the
            # person's own unsaved work is never touched
            for b, had in sorted(self.unsaved_before.items()):
                for w in kit("ax-windows", b, benchkit=self.benchkit).get("windows", []):
                    t = w.get("title") or ""
                    if t and not w.get("document") and t not in had:
                        kit("ax-close", b, "--title", t, "--discard", benchkit=self.benchkit)
        if not keep and self.run_dir.exists():
            shutil.rmtree(self.run_dir, ignore_errors=True)
        return self.notes
