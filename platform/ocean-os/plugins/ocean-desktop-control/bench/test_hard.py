"""Offline tests for the hard tier (tasks/hard.json, hard_checks.py).

  cd <plugin folder> && /usr/bin/python3 -m unittest bench.test_hard

Nothing here opens a window, launches an app, posts input or writes to an app
library. osascript is replaced by a fake for every library read and write; the
only real tools used are file converters that ship with macOS (sips,
afconvert, osacompile, osadecompile, cupsfilter) on files in temp folders,
and read-only system queries (scutil, sw_vers, sysctl, pmset) for setup truth.
"""
import json
import math
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import checks  # noqa: E402
import hard_checks as hc  # noqa: E402

TASKS = json.loads((HERE / "tasks" / "hard.json").read_text())["tasks"]
DEF_TEXT = ("sesquipedalian ses·qui·pe·da·li·an | ˌseskwəpəˈdālyən | adjective formal (of a word) polysyllabic; long: "
            "sesquipedalian surnames. • characterized by long words; long-winded. ORIGIN mid 17th century")
STYLES = ["Regular", "Italic", "Ultra Light", "Medium", "Demi Bold", "Bold", "Heavy"]


class FakeOsa:
    """Answers osascript; everything else goes to the real runner. Records every script it saw."""

    def __init__(self, answers=None, fail=False):
        self.scripts = []
        self.answers = answers or {}
        self.fail = fail

    def __call__(self, cmd, timeout=30, input_text=None):
        if cmd and cmd[0] == "/usr/bin/osascript":
            script = cmd[-1]
            self.scripts.append(script)
            if self.fail:
                return 1, "", "execution error"
            if "NSFontManager" in script:
                return 0, json.dumps(STYLES), ""
            if "DCSCopyTextDefinition" in script:
                return 0, json.dumps(DEF_TEXT), ""
            for key, val in self.answers.items():
                if key in script:
                    return 0, json.dumps(val), ""
            return 0, json.dumps("ok"), ""
        return hc._run(cmd, timeout=timeout, input_text=input_text)


def have(tool):
    return Path(tool).exists()


TOOLS = all(have(t) for t in ("/usr/bin/sips", "/usr/bin/afconvert", "/usr/bin/osacompile", "/usr/bin/osadecompile"))


class FakeRunnerMixin:
    def setUp(self):
        self.fake = FakeOsa()
        self._old = hc.RUNNER
        hc.RUNNER = self.fake
        self.tmp = Path(tempfile.mkdtemp(prefix="obh-test-"))

    def tearDown(self):
        hc.RUNNER = self._old
        shutil.rmtree(self.tmp, ignore_errors=True)

    def bench(self, name="r"):
        b = self.tmp / name / "Bench"
        b.parent.mkdir(parents=True, exist_ok=True)
        return b


# ---------------------------------------------------------------- the task file

class TaskFileTests(unittest.TestCase):
    def test_count_and_ids(self):
        self.assertGreaterEqual(len(TASKS), 30)
        self.assertLessEqual(len(TASKS), 40)
        ids = [t["id"] for t in TASKS]
        self.assertEqual(len(ids), len(set(ids)))
        real = {t["id"] for t in json.loads((HERE / "tasks" / "real.json").read_text())["tasks"]}
        self.assertFalse(real & set(ids), "hard ids must not collide with the easy suite")

    def test_each_task_is_well_formed(self):
        known_nodes = {"all", "any", "not", "exists", "absent", "dir_exact", "doc", "zip", "tag", "hard"}
        for t in TASKS:
            with self.subTest(t["id"]):
                for k in ("id", "split", "apps", "instruction", "setup", "time_limit_s", "checkpoints", "cleanup", "why_hard"):
                    self.assertIn(k, t)
                self.assertIn(t["split"], ("dev", "heldout"))
                self.assertIn(t["setup"], hc.SETUPS)
                self.assertTrue(t["apps"])
                self.assertTrue(t["cleanup"].strip())
                self.assertIn("bench folder", t["instruction"], "Finder opens the scratch folder only when the instruction names it")
                sentences = [s for s in re.split(r"(?<=[.!?])\s+", t["instruction"].strip()) if s]
                self.assertLessEqual(len(sentences), 3, "a goal in one or two plain sentences (plus a 'do not change' at most)")
                self.assertNotRegex(t["instruction"], r"(?m)^\s*(\d+[.)]|-|\*)\s", "never a list of steps")
                self.assertTrue(t["checkpoints"])
                for step in t.get("live_setup", []):
                    self.assertIn(step, ("notes_folder", "reminders_list", "calendar", "worker", "chrome_tabs"))
                for spec in t.get("open", []):
                    app, rel = spec.split(":", 1)
                    self.assertIn(app, t["apps"])

                def walk(node):
                    self.assertTrue(set(node) & known_nodes, node)
                    if "hard" in node:
                        self.assertIn(node["hard"]["fn"], hc.CHECKERS)
                    for k in ("all", "any"):
                        for x in node.get(k, []):
                            walk(x)
                    if "not" in node:
                        walk(node["not"])
                for cp in t["checkpoints"]:
                    self.assertTrue(cp["name"])
                    walk(cp["check"])

    def test_breadth_split_and_discovery(self):
        apps = {a for t in TASKS for a in t["apps"]}
        self.assertGreaterEqual(len(apps), 14, sorted(apps))
        dev = [t for t in TASKS if t["split"] == "dev"]
        held = [t for t in TASKS if t["split"] == "heldout"]
        self.assertTrue(0.28 <= len(held) / len(TASKS) <= 0.4)
        dev_apps = {a for t in dev for a in t["apps"]}
        only_held = {a for t in held for a in t["apps"]} - dev_apps
        self.assertGreaterEqual(len(only_held), 5, sorted(only_held))
        self.assertGreaterEqual(sum(1 for t in TASKS if t.get("discovery")), 8)
        self.assertGreaterEqual(sum(1 for t in TASKS if len(t["apps"]) >= 2), 20, "most tasks cross apps")

    def test_safety_rules_in_the_task_file(self):
        for t in TASKS:
            with self.subTest(t["id"]):
                low = t["instruction"].lower()
                for word in ("send", "email", "post ", "buy", "sign in", "log in", "purchase", "delete"):
                    self.assertNotIn(word, low)
                if "System Settings" in t["apps"]:
                    self.assertTrue(t.get("read_only_settings"))
                    self.assertIn("do not change", low)
                for lib, step in (("Notes", "notes_folder"), ("Reminders", "reminders_list"), ("Calendar", "calendar")):
                    if lib in t["apps"]:
                        self.assertIn(step, t.get("live_setup", []), "library apps only through a scratch container")
                self.assertNotIn("Photos", t["apps"])
                self.assertNotIn("Music", t["apps"])
                self.assertNotIn("Shortcuts", t["apps"])
                self.assertNotIn("Freeform", t["apps"])

    def test_every_checker_is_used(self):
        used = set()

        def walk(node):
            if "hard" in node:
                used.add(node["hard"]["fn"])
            for k in ("all", "any"):
                for x in node.get(k, []):
                    walk(x)
        for t in TASKS:
            for cp in t["checkpoints"]:
                walk(cp["check"])
        self.assertEqual(used, set(hc.CHECKERS), "unused checker: test it here or drop it")

    def test_no_personal_or_host_data_in_files(self):
        for f in ("hard_checks.py", "test_hard.py", "HARD.md", "tasks/hard.json"):
            p = HERE / f
            if not p.exists():
                continue
            text = p.read_text()
            self.assertNotRegex(text, r"/Users/(?!sam\b)\w+", f)
            self.assertNotRegex(text, r"\b\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}\b", f)


class Tally(unittest.TestCase):
    def test_counts_come_from_the_raw_rows(self):
        import tally
        with tempfile.TemporaryDirectory() as d:
            for run, task, ok, void in (("1", "a", True, None), ("2", "a", False, None), ("3", "a", False, None),
                                        ("4", "b", False, None), ("5", "b", True, "the person stepped in"), ("6", "x", True, None)):
                (Path(d) / run).mkdir()
                row = json.dumps({"run_id": run, "task": task, "rep": 1, "success": ok, "void": void})
                (Path(d) / run / "results.jsonl").write_text(row + "\nnot json\n" + row + "\n")
            t = tally.tally(tally.rows(d), ["a", "b", "c"], last=2)
        self.assertEqual(t["tasks"], {"a": (1, 3, 0, 2), "b": (0, 1, 0, 1), "c": (0, 0, 0, 0)})
        self.assertEqual((t["passes"], t["runs"], t["passed"], t["run"], t["of"], t["void"]), (1, 4, 1, 2, 3, 1))

    def test_runs_the_model_server_never_answered_are_counted_and_named(self):
        import tally
        gone = [{"event": "task_done", "ok": False, "summary": "The model is not answering (model timed out)."}]
        with tempfile.TemporaryDirectory() as d:
            for run, ok, tl, noted in (("1", True, [], None), ("2", False, gone, None), ("3", False, gone, True),
                                       ("4", False, [{"event": "task_done", "ok": False, "summary": "Cancelled."}], None)):
                (Path(d) / run / "runs").mkdir(parents=True)
                (Path(d) / run / "runs" / ("%s.json" % run)).write_text(json.dumps({"timeline": tl}))
                row = {"run_id": run, "task": "a", "rep": 1, "success": ok}
                if noted is not None:
                    row["no_model"] = noted
                (Path(d) / run / "results.jsonl").write_text(json.dumps(row) + "\n")
            t = tally.tally(tally.rows(d), ["a"])
        self.assertEqual((t["passes"], t["runs"], t["no_model"]), (1, 4, 2))

    def test_a_batch_stops_after_two_runs_with_no_model(self):
        import run
        gone, ok = {"no_model": True}, {"no_model": False}
        self.assertTrue(run.model_gone([ok, gone, gone]))
        for rows in ([], [gone], [gone, ok], [gone, ok, gone], [ok, ok]):
            self.assertFalse(run.model_gone(rows), rows)


# ---------------------------------------------------------------- every task: good passes, bad fails

@unittest.skipUnless(TOOLS, "needs sips, afconvert, osacompile and osadecompile (they ship with macOS)")
class FixtureTests(FakeRunnerMixin, unittest.TestCase):

    def test_every_pdf_a_task_shows_can_be_read_on_screen(self):
        """The chapters once named a font without holding it: the reader here got the words, a person saw
        gibberish, and a task that asks to leave out one page by its words could not be done."""
        shown = 0
        for name in sorted({t["setup"] for t in TASKS if t.get("setup") in hc.SETUPS}):
            with tempfile.TemporaryDirectory() as d:
                hc.setup(name, Path(d))
                for f in Path(d).rglob("*.pdf"):
                    shown += 1
                    raw = f.read_bytes()
                    self.assertFalse(b"/Identity-H" in raw and b"/FontFile" not in raw, "%s: %s" % (name, f.name))
        self.assertGreater(shown, 6)

    def run_kind(self, t, kind):
        b = self.bench(t["id"] + "-" + kind)
        m = hc.setup(t["setup"], b)
        hc.fixture(t["id"], kind, b, m)
        ctx = checks.CheckContext(b, m, {})
        return [_eval_cp(cp, ctx) for cp in t["checkpoints"]]

    def test_good_passes_and_bad_fails(self):
        for t in TASKS:
            with self.subTest(t["id"]):
                good = self.run_kind(t, "good")
                self.assertTrue(all(ok is True for _, ok in good), good)
                bad = self.run_kind(t, "bad")
                self.assertTrue(any(ok is False for _, ok in bad), bad)

    def test_the_copies_may_go_in_a_folder_inside_photos(self):
        """Two runs moved the right three pictures to Photos/Duplicates and were marked wrong: the request
        does not say where the new folder goes."""
        t = next(t for t in TASKS if t["id"] == "hard-finder-dedupe-photos")
        for kind, want in (("good", True), ("bad", False)):
            b = self.bench("dedupe-inside-" + kind)
            m = hc.setup(t["setup"], b)
            hc.fixture(t["id"], kind, b, m)
            shutil.move(str(b / "Duplicates"), str(b / "Photos" / "Duplicates"))
            self.assertEqual([_eval_cp(cp, checks.CheckContext(b, m, {}))[1] for cp in t["checkpoints"]], [want])

    def test_scratch_setup_writes_only_inside_bench(self):
        for t in TASKS:
            with self.subTest(t["id"]):
                b = self.bench(t["id"])
                hc.setup(t["setup"], b)
                outside = [p for p in b.parent.iterdir() if p.name != "Bench"]
                self.assertEqual(outside, [])
        self.assertFalse(any("make(" in s or "delete(" in s or ".push(" in s for s in self.fake.scripts),
                         "setup must never write to an app library")


def _eval_cp(cp, ctx):
    try:
        return cp["name"], bool(_evaluate(cp["check"], ctx))
    except checks.Unverifiable as e:
        return cp["name"], None


def _evaluate(node, ctx):
    if "hard" in node:
        return hc.evaluate_hard(node["hard"], ctx)
    if "all" in node:
        return all(_evaluate(x, ctx) for x in node["all"])
    return checks.evaluate(node, ctx)


# ---------------------------------------------------------------- checkers on hand-built files

class Ctx(checks.CheckContext):
    pass


@unittest.skipUnless(TOOLS, "needs macOS file tools")
class CheckerTests(FakeRunnerMixin, unittest.TestCase):
    def ctx(self, b, m=None):
        return checks.CheckContext(b, m or {}, {})

    def test_audio_tone_beat_silence(self):
        b = self.bench()
        b.mkdir()
        hc.write_wav(b / "beat.wav", hc.synth_beat(92, 22))
        hc.write_wav(b / "silent.wav", [0.0] * 22 * 11025)
        hc.write_wav(b / "tone.wav", [0.5 * math.sin(2 * math.pi * 220 * i / 11025) for i in range(22 * 11025)])
        hc.write_wav(b / "fast.wav", hc.synth_beat(120, 22))
        spec = {"fn": "audio", "min_s": 18, "min_db": -40, "active": 0.5, "bpm": 92}
        ok = lambda g: hc.evaluate_hard(dict(spec, glob=g), self.ctx(b))
        self.assertTrue(ok("beat.wav"))
        self.assertFalse(ok("silent.wav"))
        self.assertFalse(ok("tone.wav"), "a steady tone has no beat")
        self.assertFalse(ok("fast.wav"), "wrong tempo")
        self.assertFalse(hc.evaluate_hard(dict(spec, glob="beat.wav", min_s=30), self.ctx(b)), "too short")
        # an AAC file goes through afconvert; a WAV header check refuses it
        subprocess.run(["/usr/bin/afconvert", "-f", "m4af", "-d", "aac", str(b / "beat.wav"), str(b / "beat.m4a")], check=True)
        self.assertTrue(hc.evaluate_hard(dict(spec, glob="beat.m4a", format="m4a"), self.ctx(b)))
        (b / "fake.wav").write_bytes((b / "beat.m4a").read_bytes())
        self.assertFalse(hc.evaluate_hard(dict(spec, glob="fake.wav", format="wav"), self.ctx(b)))

    def test_wav_extensible_and_float(self):
        b = self.tmp / "w"
        b.mkdir()
        hc.write_wav(b / "a.wav", hc.synth_speechlike(1))
        subprocess.run(["/usr/bin/afconvert", "-f", "WAVE", "-d", "LEF32@22050", "-c", "2", str(b / "a.wav"), str(b / "f.wav")], check=True)
        rate, ch, bits, flt, _ = hc.parse_wav((b / "f.wav").read_bytes())
        self.assertEqual((ch, bits, flt), (2, 32, True))
        old = hc.RUNNER
        hc.RUNNER = lambda cmd, timeout=30, input_text=None: (1, "", "no afconvert")  # the pure-Python path
        try:
            r, x = hc.read_audio(b / "f.wav")
        finally:
            hc.RUNNER = old
        self.assertEqual(r, 22050)
        self.assertGreater(max(abs(v) for v in x), 0.3)

    def test_pdf_reader_on_a_quartz_pdf(self):
        if not have("/usr/sbin/cupsfilter"):
            self.skipTest("cupsfilter missing")
        src = self.tmp / "t.txt"
        src.write_text("Chapter 1 page 1\nTotal 1,742\n")
        out = subprocess.run(["/usr/sbin/cupsfilter", str(src)], capture_output=True).stdout
        if not out.startswith(b"%PDF"):
            self.skipTest("cupsfilter gave no PDF")
        b = self.bench()
        b.mkdir()
        (b / "q.pdf").write_bytes(out)
        self.assertTrue(hc.evaluate_hard({"fn": "pdf", "glob": "q.pdf", "pages": 1, "contains": ["Chapter 1 page 1", "1742"]}, self.ctx(b)))
        self.assertFalse(hc.evaluate_hard({"fn": "pdf", "glob": "q.pdf", "contains": ["Chapter 2"]}, self.ctx(b)))
        self.assertFalse(hc.evaluate_hard({"fn": "pdf_chart", "glob": "q.pdf"}, self.ctx(b)), "text is not a chart")

    def test_pdf_chart_rules(self):
        b = self.bench()
        b.mkdir()
        blue = (0.2, 0.45, 0.85)
        hc.make_pdf(b / "bars.pdf", [{"lines": ["x"], "rects": [(10 + 50 * i, 10, 40, h, blue) for i, h in enumerate((30, 60, 90, 45))]}])
        hc.make_pdf(b / "pie.pdf", [{"lines": ["x"], "curves": [(200, 200, r, c) for r, c in ((50, blue), (40, (0.9, 0.3, 0.2)), (30, (0.2, 0.7, 0.3)))]}])
        hc.make_pdf(b / "header.pdf", [{"lines": ["x"], "rects": [(10 + 60 * i, 700, 60, 20, blue) for i in range(5)]}])
        hc.make_pdf(b / "grey.pdf", [{"lines": ["x"], "rects": [(10 + 50 * i, 10, 40, h, (0.6, 0.6, 0.6)) for i, h in enumerate((30, 60, 90))]}])
        c = lambda f: hc.evaluate_hard({"fn": "pdf_chart", "glob": f}, self.ctx(b))
        self.assertTrue(c("bars.pdf"))
        self.assertTrue(c("pie.pdf"))
        self.assertFalse(c("header.pdf"), "a coloured table header row is uniform, not a chart")
        self.assertFalse(c("grey.pdf"), "grey shapes are grid, not chart marks")

    def test_pdf_reader_object_streams(self):
        """A PDF 1.5 file whose objects sit in a compressed object stream (what Chrome and some exporters write)."""
        b = self.bench()
        b.mkdir()
        content = b"BT /F1 12 Tf 72 700 Td (Ingredients list) Tj ET"
        objs = {3: b"<< /Type /Font /Subtype /Type1 /BaseFont /Menlo-Regular >>",
                5: b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents 4 0 R >>",
                2: b"<< /Type /Pages /Kids [5 0 R] /Count 1 >>", 1: b"<< /Type /Catalog /Pages 2 0 R >>"}
        head = b" ".join(b"%d %d" % (n, 0) for n in objs)
        body, offs = b"", []
        for n, v in objs.items():
            offs.append(len(body))
            body += v + b" "
        head = b" ".join(b"%d %d" % (n, o) for n, o in zip(objs, offs)) + b" "
        stm = __import__("zlib").compress(head + body)
        data = (b"%PDF-1.5\n4 0 obj\n<< /Length " + str(len(content)).encode() + b" >>\nstream\n" + content + b"\nendstream\nendobj\n"
                b"6 0 obj\n<< /Type /ObjStm /N 4 /First " + str(len(head)).encode() + b" /Filter /FlateDecode /Length "
                + str(len(stm)).encode() + b" >>\nstream\n" + stm + b"\nendstream\nendobj\n%%EOF\n")
        (b / "o.pdf").write_bytes(data)
        self.assertTrue(hc.evaluate_hard({"fn": "pdf", "glob": "o.pdf", "pages": 1, "contains": ["Ingredients list"],
                                          "fonts_any": ["Menlo"], "size": [595, 842]}, self.ctx(b)))
        self.assertFalse(hc.evaluate_hard({"fn": "pdf", "glob": "o.pdf", "fonts_any": ["Helvetica"]}, self.ctx(b)))

    def test_not_a_pdf_fails_cleanly(self):
        b = self.bench()
        b.mkdir()
        (b / "x.pdf").write_text("not a pdf")
        self.assertFalse(hc.evaluate_hard({"fn": "pdf", "glob": "x.pdf"}, self.ctx(b)))
        self.assertFalse(hc.evaluate_hard({"fn": "pdf_chart", "glob": "x.pdf"}, self.ctx(b)))
        self.assertFalse(hc.evaluate_hard({"fn": "pdf_fields", "glob": "x.pdf", "values": {"a": "b"}}, self.ctx(b)))

    def test_image_colours_and_size(self):
        b = self.bench()
        b.mkdir()
        hc.write_png(b / "p.png", 300, 400, lambda x, y: (220, 20, 20) if y < 8 else (40, 90, 200))
        ok = lambda **kw: hc.evaluate_hard(dict({"fn": "image", "glob": "p.png"}, **kw), self.ctx(b))
        self.assertTrue(ok(format="png", w=[290, 310], h=[390, 410], colours={"blue": [0.8, 1], "red": [0.002, 0.1]}))
        self.assertFalse(ok(format="jpeg"))
        self.assertFalse(ok(w=[590, 610]))
        self.assertFalse(ok(colours={"green": [0.1, 1]}))

    def test_plist_types(self):
        b = self.bench()
        b.mkdir()
        import plistlib
        (b / "c.plist").write_bytes(plistlib.dumps({"On": True, "Port": 8443, "S": "8443", "B": "YES"}))
        ok = lambda v: hc.evaluate_hard({"fn": "plist", "file": "c.plist", "values": v}, self.ctx(b))
        self.assertTrue(ok({"On": ["bool", True], "Port": ["int", 8443]}))
        self.assertFalse(ok({"S": ["int", 8443]}), "a string that reads 8443 is not the number")
        self.assertFalse(ok({"B": ["bool", True]}), "the string YES is not a Boolean")
        (b / "bad.plist").write_text("garbage")
        self.assertFalse(hc.evaluate_hard({"fn": "plist", "file": "bad.plist", "values": {}}, self.ctx(b)))

    def test_scpt_must_be_compiled(self):
        b = self.bench()
        b.mkdir()
        (b / "L.scpt").write_text('set f to "sizes.txt"')
        self.assertFalse(hc.evaluate_hard({"fn": "scpt", "glob": "L.scpt", "mentions": ["sizes.txt"]}, self.ctx(b)), "plain text saved as .scpt")
        hc._scpt(b / "M.scpt", 'set f to "other.txt"')
        self.assertFalse(hc.evaluate_hard({"fn": "scpt", "glob": "M.scpt", "mentions": ["sizes.txt"]}, self.ctx(b)))

    def test_zip_and_csv_edge_cases(self):
        b = self.bench()
        b.mkdir()
        (b / "z.zip").write_text("not a zip")
        self.assertFalse(hc.evaluate_hard({"fn": "zip", "glob": "z.zip", "members": ["a"]}, self.ctx(b)))
        (b / "s.csv").write_bytes("\ufeffItem;Amount\nHosting;1.250,00\nTotal;1.250,00\n".encode("utf-8"))
        rows = hc._sheet_rows(b / "s.csv")
        self.assertEqual(rows[0], ["Item", "Amount"], "semicolon CSV with a BOM is read")
        (b / "o.csv").write_text("Product,Price\nB,$2.00\nA,$1.00\n")
        self.assertTrue(hc.evaluate_hard({"fn": "csv", "glob": "o.csv", "rows_in_order": [["B", 2], ["A", 1]]}, self.ctx(b)))
        self.assertFalse(hc.evaluate_hard({"fn": "csv", "glob": "o.csv", "rows_in_order": [["A", 1], ["B", 2]]}, self.ctx(b)))

    def test_definition_words_from_a_real_entry_shape(self):
        self.assertEqual(hc.definition_words(DEF_TEXT, "sesquipedalian"), ["long", "polysyllabic", "word"])

    def test_squash(self):
        self.assertEqual(hc.squash("Total 1,742 Units"), "total1742units")
        self.assertEqual(hc.squash("16 GB"), "16gb")


# ---------------------------------------------------------------- library access: guarded, fake-backed

class LibraryTests(FakeRunnerMixin, unittest.TestCase):
    def test_read_guard_refuses_writes(self):
        for s in ("Application('Notes').make({new:'note'})", "app.delete(x)", "f.notes.push(n)", "n.name = 'x'",
                  "app.quit()", "Application('Calendar').createCalendar({withName:'x'})", "app.doShellScript('rm')"):
            with self.assertRaises(ValueError, msg=s):
                hc.jxa_read(s)
        self.assertEqual(self.fake.scripts, [], "a refused script never reaches osascript")
        for f in (hc.read_notes, hc.read_reminders, hc.read_events, hc._chrome_tab_ids):
            f()  # the real read scripts pass the guard
        self.assertEqual(len(self.fake.scripts), 4)

    def test_write_guard_needs_the_prefix(self):
        with self.assertRaises(ValueError):
            hc.jxa_write("app.folders.whose({name:\"Personal\"})", ["Personal"])
        with self.assertRaises(ValueError):
            hc.jxa_write("app.folders.whose({name:\"OBH Other\"})", ["OBH Scratch"])
        self.assertEqual(self.fake.scripts, [])

    def test_headless_library_checks_are_not_verified(self):
        b = self.bench()
        b.mkdir()
        ctx = checks.CheckContext(b, {}, {})
        with self.assertRaises(checks.Unverifiable):
            hc.evaluate_hard({"fn": "notes", "title": "x"}, ctx)
        self.assertEqual(self.fake.scripts, [], "no osascript without a live marker")

    def test_live_reads_go_to_the_app_and_parse(self):
        b = self.bench()
        b.mkdir()
        (b.parent / "obh-live.json").write_text("{}")
        self.fake.answers = {"Application('Notes')": [{"name": "Budget digest", "body": "<ul><li>a</li><li>b</li></ul>", "plaintext": "a b"}]}
        ctx = checks.CheckContext(b, {}, {})
        self.assertTrue(hc.evaluate_hard({"fn": "notes", "title": "Budget digest", "contains": ["a", "b"], "min_items": 2}, ctx))
        self.assertFalse(hc.evaluate_hard({"fn": "notes", "title": "Budget digest", "min_items": 3}, ctx))
        self.assertIn(json.dumps(hc.NOTES_FOLDER), self.fake.scripts[-1])
        self.fake.fail = True
        with self.assertRaises(checks.Unverifiable):
            hc.evaluate_hard({"fn": "notes", "title": "x"}, ctx)

    def test_live_setup_and_cleanup_library_steps(self):
        b = self.bench()
        b.mkdir()
        task = {"live_setup": ["notes_folder", "reminders_list", "calendar", "chrome_tabs"]}
        self.fake.answers = {"Google Chrome": [11, 12]}
        man = hc.live_setup(task, b)
        self.assertTrue(man["live"])
        state = json.loads((b.parent / "obh-live.json").read_text())
        self.assertEqual(state["chrome_tabs_before"], [11, 12])
        writes = [s for s in self.fake.scripts if "push(" in s or "createCalendar" in s]
        self.assertEqual(len(writes), 3)
        for s in writes:
            self.assertTrue(any(json.dumps(n) in s for n in (hc.NOTES_FOLDER, hc.REMINDERS_LIST, hc.CALENDAR_NAME)))
        self.fake.scripts.clear()
        notes = hc.live_cleanup(task, b)
        self.assertEqual(notes, [])
        deletes = [s for s in self.fake.scripts if "delete(" in s]
        self.assertEqual(len(deletes), 3)
        closes = [s for s in self.fake.scripts if "t.close()" in s]
        self.assertEqual(len(closes), 1)
        self.assertIn("[11, 12]", closes[0], "only tabs that did not exist at setup")
        self.assertIn(json.dumps("file://" + str(b)), closes[0])

    def test_cleanup_reports_failures(self):
        b = self.bench()
        b.mkdir()
        task = {"live_setup": ["calendar"]}
        hc.live_setup(task, b)
        self.fake.fail = True
        notes = hc.live_cleanup(task, b)
        self.assertEqual(len(notes), 1)
        self.assertIn("by hand", notes[0])

    def test_worker_process_is_started_and_stopped(self):
        b = self.bench()
        b.mkdir()
        task = {"live_setup": ["worker"]}
        hc.live_setup(task, b)
        pid = int((b.parent / "obh-worker.pid").read_text())
        try:
            os.kill(pid, 0)
            self.assertFalse((b / hc.WORKER_NAME).exists(), "the scratch binary is not in the folder the assistant sees")
        finally:
            hc.live_cleanup(task, b)
        for _ in range(50):
            try:
                os.waitpid(pid, os.WNOHANG)
            except ChildProcessError:
                pass
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                break
            time.sleep(0.05)
        else:
            self.fail("worker still running after cleanup")


# ---------------------------------------------------------------- wiring into run.py (in a subprocess, so no module is left patched)

class InstallTests(unittest.TestCase):
    def test_install_wires_the_harness(self):
        code = r"""
import sys, json, tempfile
from pathlib import Path
sys.path.insert(0, %r)
import run, checks, realapps, fixtures, hard_checks as hc
hc.RUNNER = lambda cmd, timeout=30, input_text=None: (0, json.dumps(["Regular"]), "") if cmd[0] == "/usr/bin/osascript" else hc._run(cmd, timeout, input_text)
easy_before = [t["id"] for t in run.load_tasks("real")]
hc.install(run)
hc.install(run)  # idempotent
assert [t["id"] for t in run.load_tasks("real")] == easy_before
ts = run.load_tasks("all", ["hard-terminal-worst-log", "finder-zip-logs"])
assert sorted(t["id"] for t in ts) == ["finder-zip-logs", "hard-terminal-worst-log"], ts
hard = [t for t in ts if t["id"].startswith("hard-")][0]
assert hard["suite"] == "real" and hard["tier"] == "hard"
assert len(run.load_tasks("hard")) == len(json.loads((Path(%r) / "tasks" / "hard.json").read_text())["tasks"])
with tempfile.TemporaryDirectory() as d:
    b = Path(d) / "Bench"
    m = realapps.setup_task(hard["setup"], b)
    fixtures.real_fixture(hard["id"], "good", b, m)
    res = checks.run_checkpoints(hard, checks.CheckContext(b, m, {}))
    assert all(r["ok"] for r in res), res
    s = realapps.RealAppSession(dict(hard, live_setup=["worker"]), Path(d) / "run", open_apps=False)
    s.setup()
    assert not (Path(d) / "run" / "obh-live.json").exists(), "a headless session never runs live setup"
    s.teardown()
assert realapps.BUNDLES["Logic Pro"] == "com.apple.logic10"
print("WIRED")
""" % (str(HERE), str(HERE))
        p = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, timeout=120)
        self.assertIn("WIRED", p.stdout, p.stderr[-2000:])


# ---------------------------------------------------------------- unattended cleanup (fakes only)

class FakeDesk:
    """Stands in for benchkit: apps, windows per bundle, ax-close and quit with the
    same matching rules as benchkit.swift. Records every call."""

    def __init__(self, run_dir):
        self.run_dir = Path(run_dir)
        self.apps = []          # {"name", "bundle", "pid"}
        self.wins = {}          # bundle -> [{"title", "document", "frame"}]
        self.calls = []
        self.stubborn = set()   # bundles that ignore a polite quit
        self.asks = set()       # bundles that refuse a polite quit while a window with no file is open
        self.sticky = set()     # window titles that answer a close and stay (a trim still in progress)
        self.folder_existed_at_close = []

    def add_app(self, name, bundle, pid, wins=()):
        self.apps.append({"name": name, "bundle": bundle, "pid": pid, "frontmost": False})
        self.wins[bundle] = [dict(w) for w in wins]

    @staticmethod
    def _doc(d):
        from urllib.parse import unquote, urlparse
        return unquote(urlparse(d).path) if d.startswith("file://") else d

    def __call__(self, *args, benchkit=None, timeout=20):
        self.calls.append(args)
        cmd, rest = args[0], list(args[1:])
        if cmd == "apps":
            return {"apps": [dict(a) for a in self.apps]}
        if cmd == "windows":
            return {"windows": [{"pid": a["pid"], "layer": 0, "owner": a["name"]} for a in self.apps if self.wins.get(a["bundle"])]}
        if cmd == "ax-windows":
            return {"windows": [dict(w) for w in self.wins.get(rest[0], [])]}
        if cmd == "ax-close":
            b = rest[0]
            opt = lambda k: rest[rest.index(k) + 1] if k in rest else None
            pre, title, frame = opt("--document-prefix"), opt("--title"), opt("--frame")
            keep, closed = [], []
            for w in self.wins.get(b, []):
                doc = self._doc(w.get("document") or "")
                m = bool(pre) and bool(doc) and (doc + "/").find(pre.rstrip("/") + "/") >= 0
                if title is not None and w.get("title") == title:
                    if frame is None:
                        m = True
                    else:
                        f = [float(v) for v in frame.split(",")]
                        m = m or (w.get("frame") is not None and all(abs(x - y) <= 2 for x, y in zip(w["frame"], f)))
                (closed if m else keep).append(w)
                if m and w.get("title") in self.sticky:
                    keep.append(w)
            if closed:
                self.folder_existed_at_close.append(self.run_dir.exists())
            self.wins[b] = keep
            return {"closed": [w.get("title", "") for w in closed]}
        if cmd == "quit":
            b = rest[0]
            forced = "--force" in rest and b in self.stubborn
            unsaved = b in self.asks and any(not w.get("document") for w in self.wins.get(b, []))
            if (b not in self.stubborn and not unsaved) or forced:
                self.apps = [a for a in self.apps if a["bundle"] != b]
            return {"requested": 1, "still_running": int(any(a["bundle"] == b for a in self.apps)), "forced": forced}
        return {}

    def quits(self):
        return [c[1:] for c in self.calls if c[0] == "quit"]


class UnattendedCleanupTests(unittest.TestCase):
    """What a live run leaves behind is cleaned up without touching the person's things."""

    def setUp(self):
        import realapps
        self.ra = realapps
        self.tmp = Path(tempfile.mkdtemp(prefix="obh-clean-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.run_dir = self.tmp / "scratch" / "20261220-065057" / "20261220-065057-hard-finder-tidy-downloads-r1"
        bench = self.run_dir / "Bench"
        for d in ("Incoming/Images", "Incoming/Documents", "Incoming/Other"):
            (bench / d).mkdir(parents=True)
        for f in ("Incoming/Documents/cv.docx", "Incoming/Documents/letter.rtf", "Incoming/Other/installer.dmg"):
            (bench / f).write_text("x")
        self.desk = FakeDesk(self.run_dir)
        orig_kit, orig_hd = realapps.kit, realapps.hdiutil
        realapps.kit = self.desk
        realapps.hdiutil = lambda *a, **k: (0, b"") if a[0] == "detach" else (1, b"")
        self.addCleanup(setattr, realapps, "kit", orig_kit)
        self.addCleanup(setattr, realapps, "hdiutil", orig_hd)

    def session(self, apps=("Finder",), before=(), finder_before=(), unsaved_before=None):
        task = {"id": "hard-finder-tidy-downloads", "apps": list(apps), "setup": "messy_downloads", "instruction": "x"}
        s = self.ra.RealAppSession(task, self.run_dir, open_apps=True, audit=False)
        s.before = set(before) | {"com.apple.finder"}
        s.opened = ["Finder"] if "Finder" in apps else []
        s.finder_before = [dict(w) for w in finder_before]
        s.unsaved_before = unsaved_before or {}
        s.t_start = time.time()
        s.home = self.tmp / "home"
        return s

    def test_windows_an_earlier_run_left_open_are_closed_before_the_task(self):
        root = self.run_dir.parent.parent
        old = root / "20260101-000000" / "20260101-000000-some-task-r1" / "Bench" / "Book.pdf"
        mine = self.run_dir / "Bench" / "Incoming" / "Documents" / "cv.docx"
        self.desk.add_app("Preview", "com.apple.Preview", 600, [
            {"title": "Book.pdf", "document": "file://" + str(old)},
            {"title": "Holiday.pdf", "document": "file:///Users/sam/Documents/Holiday.pdf"},
            {"title": "cv.docx", "document": "file://" + str(mine)}])
        s = self.session(before=["com.apple.Preview"])
        s._sweep_earlier_runs()
        self.assertEqual(sorted(w["title"] for w in self.desk.wins["com.apple.Preview"]), ["Holiday.pdf", "cv.docx"])
        self.assertTrue(any("earlier run" in n and "Book.pdf" in n for n in s.notes), s.notes)
        self.assertNotIn("com.apple.finder", [c[1] for c in self.desk.calls if c[0] == "ax-close"])

    def test_an_app_left_holding_only_an_earlier_runs_window_is_quit(self):
        root = self.run_dir.parent.parent
        old = root / "20260101-000000" / "20260101-000000-some-task-r1" / "Bench" / "interview.wav"
        self.desk.add_app("QuickTime Player", "com.apple.QuickTimePlayerX", 610,
                          [{"title": "interview.wav", "document": "file://" + str(old)}])
        self.desk.sticky = {"interview.wav"}            # left in trim mode: the close is answered and ignored
        self.desk.stubborn = {"com.apple.QuickTimePlayerX"}
        s = self.session(before=["com.apple.QuickTimePlayerX"])
        s._sweep_earlier_runs()
        self.assertEqual(self.desk.quits(), [("com.apple.QuickTimePlayerX",), ("com.apple.QuickTimePlayerX", "--force")])
        self.assertNotIn("com.apple.QuickTimePlayerX", s.before)      # so this task's teardown quits it again
        self.assertTrue(any("held only an earlier run's windows" in n for n in s.notes), s.notes)

    def test_it_is_not_quit_while_it_also_shows_something_of_the_persons(self):
        root = self.run_dir.parent.parent
        old = root / "20260101-000000" / "20260101-000000-some-task-r1" / "Bench" / "interview.wav"
        self.desk.add_app("QuickTime Player", "com.apple.QuickTimePlayerX", 610,
                          [{"title": "interview.wav", "document": "file://" + str(old)},
                           {"title": "Holiday.mov", "document": "file:///Users/sam/Movies/Holiday.mov"}])
        self.desk.sticky = {"interview.wav"}
        s = self.session(before=["com.apple.QuickTimePlayerX"])
        s._sweep_earlier_runs()
        self.assertEqual(self.desk.quits(), [])
        self.assertIn("com.apple.QuickTimePlayerX", s.before)
        self.assertTrue(any("would not close" in n and "by hand" in n for n in s.notes), s.notes)

    def test_every_tab_of_a_finished_task_is_closed_not_only_the_one_in_front(self):
        from unittest import mock
        import sys
        tabs, calls = ["chapter-1.pdf", "chapter-2.pdf", "chapter-3.pdf"], []

        def one_at_a_time(*args, **kw):
            calls.append(args)
            return {"closed": [tabs.pop(0)]} if tabs else {"closed": []}
        s = self.session(before=[])
        ra = sys.modules[type(s).__module__]
        with mock.patch.object(ra, "kit", side_effect=one_at_a_time):
            r = s._close_all("com.apple.Preview", "--document-prefix", "/x", "--discard")
        self.assertEqual(r["closed"], ["chapter-1.pdf", "chapter-2.pdf", "chapter-3.pdf"])
        self.assertEqual(len(calls), 4)
        with mock.patch.object(ra, "kit", return_value={"closed": ["stuck.pdf"]}) as k:      # a window that will not close
            r = s._close_all("com.apple.Preview", "--document-prefix", "/x", "--discard")
        self.assertEqual((r["closed"], k.call_count), (["stuck.pdf"], 2))

    def test_scratch_documents_close_in_an_app_the_task_did_not_use(self):
        docs = self.run_dir / "Bench" / "Incoming" / "Documents"
        sibling = Path(str(self.run_dir) + "0") / "Bench" / "notes.rtf"     # "...-r10": a different run
        self.desk.add_app("TextEdit", "com.apple.TextEdit", 500, [
            {"title": "cv.docx", "document": "file://" + str(docs / "cv.docx")},
            {"title": "letter.rtf", "document": str(docs / "letter.rtf")},
            {"title": "Taxes.rtf", "document": "file:///Users/sam/Documents/Taxes.rtf"},
            {"title": "notes.rtf", "document": "file://" + str(sibling)},
            {"title": "Untitled 2", "document": ""},     # the person's own unsaved work
            {"title": "Untitled 5", "document": ""}])    # made during the task
        self.desk.add_app("Finder", "com.apple.finder", 100, [{"title": "", "document": "", "frame": [0, 0, 1920, 1080]}])
        s = self.session(before=["com.apple.TextEdit"], finder_before=[{"title": "", "document": "", "frame": [0, 0, 1920, 1080]}],
                         unsaved_before={"com.apple.TextEdit": {"Untitled 2"}})
        notes = s.teardown()
        left = [w["title"] for w in self.desk.wins["com.apple.TextEdit"]]
        self.assertEqual(sorted(left), ["Taxes.rtf", "Untitled 2", "notes.rtf"])
        self.assertIn(("ax-close", "com.apple.TextEdit", "--document-prefix", str(self.run_dir), "--discard"), self.desk.calls)
        self.assertTrue(all(self.desk.folder_existed_at_close))
        self.assertTrue(any("cv.docx" in n and "TextEdit" in n for n in notes), notes)
        self.assertNotIn(("quit", "com.apple.TextEdit"), [c[:2] for c in self.desk.calls])   # it was running before
        self.assertFalse(self.run_dir.exists())

    def test_finder_windows_new_since_setup_close_and_the_persons_stay(self):
        desktop = {"title": "", "document": "", "frame": [0, 0, 1920, 1080]}
        mine = {"title": "Incoming", "document": "", "frame": [100, 100, 800, 500]}
        mine2 = {"title": "Projects", "document": "", "frame": [140, 140, 800, 500]}
        self.desk.add_app("Finder", "com.apple.finder", 100, [
            desktop, mine, mine2,
            {"title": "Incoming", "document": "", "frame": [300, 200, 800, 500]},     # the task's Incoming
            {"title": "Bench", "document": "", "frame": [320, 220, 800, 500]},
            {"title": "Images", "document": "", "frame": [340, 240, 800, 500]},
            {"title": "20261220-065057-hard-finder-tidy-downloads-r1", "document": "", "frame": [360, 260, 800, 500]},
            {"title": "Applications", "document": "", "frame": [380, 280, 800, 500]}])   # new, but not a scratch folder name
        s = self.session(finder_before=[desktop, mine, mine2])
        s.teardown()
        left = self.desk.wins["com.apple.finder"]
        self.assertIn(mine, left)
        self.assertIn(mine2, left)
        self.assertIn(desktop, left)
        self.assertEqual(sorted(w["title"] for w in left), ["", "Applications", "Incoming", "Projects"])
        self.assertTrue(self.desk.folder_existed_at_close and all(self.desk.folder_existed_at_close))
        # the Incoming window was closed by its title and its place, never by title alone
        self.assertNotIn(("ax-close", "com.apple.finder", "--title", "Incoming"), self.desk.calls)

    def test_finder_window_of_the_same_name_is_left_when_it_cannot_be_told_apart(self):
        mine = {"title": "Incoming", "document": "", "frame": [100, 100, 800, 500]}
        moved = {"title": "Incoming", "document": "", "frame": [110, 100, 800, 500]}   # the person's, nudged
        self.desk.add_app("Finder", "com.apple.finder", 100, [moved, {"title": "Incoming", "document": "", "frame": [500, 300, 800, 500]}])
        s = self.session(finder_before=[mine])
        notes = s.teardown()
        self.assertEqual(len(self.desk.wins["com.apple.finder"]), 2)
        self.assertTrue(any("Incoming" in n and "by hand" in n for n in notes), notes)

    def test_finder_windows_are_left_when_setup_could_not_read_them(self):
        self.desk.add_app("Finder", "com.apple.finder", 100, [{"title": "Bench", "document": "", "frame": [1, 1, 2, 2]}])
        s = self.session()
        s.finder_before = None
        notes = s.teardown()
        self.assertEqual(len(self.desk.wins["com.apple.finder"]), 1)
        self.assertTrue(any("Finder" in n and "by hand" in n for n in notes), notes)

    def test_force_quit_only_for_apps_the_task_launched_that_are_not_its_own(self):
        self.desk.add_app("Finder", "com.apple.finder", 100)
        self.desk.add_app("TextEdit", "com.apple.TextEdit", 500)              # running before
        self.desk.add_app("Archive Utility", "com.apple.archiveutility", 601)  # error alert open
        self.desk.add_app("QuickTime Player", "com.apple.QuickTimePlayerX", 602)
        self.desk.add_app("Preview", "com.apple.Preview", 603)                # the task's own app, new
        self.desk.add_app("Dock", "com.apple.dock", 604)                      # never quit
        self.desk.stubborn = {"com.apple.archiveutility", "com.apple.Preview"}
        s = self.session(apps=("Finder", "Preview"), before=["com.apple.TextEdit"])
        notes = s.teardown()
        q = self.desk.quits()
        self.assertIn(("com.apple.archiveutility", "--force"), q)
        self.assertIn(("com.apple.QuickTimePlayerX", "--force"), q)
        self.assertIn(("com.apple.Preview",), q)                               # polite only
        self.assertNotIn(("com.apple.Preview", "--force"), q)
        self.assertFalse(any(c[0] in ("com.apple.TextEdit", "com.apple.dock", "com.apple.finder") for c in q))
        self.assertTrue(any("Archive Utility" in n and "forced" in n for n in notes), notes)
        self.assertTrue(any(n.startswith("Preview did not quit") for n in notes), notes)
        self.assertTrue(any("apps opened during the task" in n and "Archive Utility" in n and "Preview" not in n for n in notes), notes)

    def test_an_unsaved_window_in_an_app_the_task_launched_is_closed_so_the_app_quits(self):
        self.desk.add_app("Finder", "com.apple.finder", 100)
        self.desk.add_app("Preview", "com.apple.Preview", 603, [{"title": "Untitled", "document": ""}])
        self.desk.asks = {"com.apple.Preview"}
        s = self.session(apps=("Finder", "Preview"), before=[])
        notes = s.teardown()
        self.assertFalse(any(a["bundle"] == "com.apple.Preview" for a in self.desk.apps), self.desk.calls)
        self.assertFalse(any("did not quit" in n for n in notes), notes)

    def test_nothing_is_forced_when_the_person_used_the_mac_during_the_task(self):
        self.desk.add_app("Finder", "com.apple.finder", 100)
        self.desk.add_app("Archive Utility", "com.apple.archiveutility", 601)
        self.desk.stubborn = {"com.apple.archiveutility"}
        s = self.session(apps=("Finder",), before=[])
        s.person_was_here = True
        notes = s.teardown()
        q = self.desk.quits()
        self.assertIn(("com.apple.archiveutility",), q)                        # asked politely
        self.assertFalse(any("--force" in c for c in q), q)
        self.assertTrue(any("Archive Utility" in n and "did not quit" in n for n in notes), notes)

    def test_an_unsaved_copy_of_the_runs_own_file_is_closed_even_if_the_person_stepped_in(self):
        (self.run_dir / "Bench").mkdir(parents=True, exist_ok=True)
        (self.run_dir / "Bench" / "interview.wav").write_bytes(b"x")
        self.desk.add_app("QuickTime Player", "com.apple.QuickTimePlayerX", 610, [
            {"title": "Untitled (interview copy)", "document": ""}, {"title": "Untitled (Birthday copy)", "document": ""},
            {"title": "Untitled", "document": ""}])
        s = self.session(apps=("Finder", "QuickTime Player"), before=[])
        s.person_was_here = True
        s.teardown()
        closed = [c for c in self.desk.calls if c[0] == "ax-close" and "--title" in c]
        self.assertEqual([c[c.index("--title") + 1] for c in closed], ["Untitled (interview copy)"])

    def test_only_disk_images_from_the_scratch_folder_are_detached(self):
        import plistlib
        info = {"images": [
            {"image-path": str(self.run_dir / "Bench" / "Incoming" / "Other" / "installer.dmg"),
             "system-entities": [{"dev-entry": "/dev/disk12s1"}, {"dev-entry": "/dev/disk12"}]},
            {"image-path": "/Users/sam/Downloads/Other.dmg", "system-entities": [{"dev-entry": "/dev/disk7"}]},
            {"image-path": str(self.run_dir) + "0/Bench/x.dmg", "system-entities": [{"dev-entry": "/dev/disk9"}]}]}
        calls = []

        def hd(*a, **k):
            calls.append(a)
            return (0, plistlib.dumps(info)) if a[:1] == ("info",) else (0, b"")
        self.ra.hdiutil = hd
        self.desk.add_app("Finder", "com.apple.finder", 100)
        notes = self.session().teardown()
        self.assertEqual([c for c in calls if c[0] == "detach"], [("detach", "/dev/disk12")])
        self.assertTrue(any("installer.dmg" in n and "detached" in n for n in notes), notes)

    def test_side_effect_audit_records_and_never_deletes(self):
        home = self.tmp / "home"
        media = home / "Music" / "Music" / "Media.localized" / "Music"
        (media / "Old Artist").mkdir(parents=True)
        old = media / "Old Artist" / "old.mp3"
        old.write_text("x")
        (home / "Desktop").mkdir(parents=True)
        (home / "Documents" / "a" / "b" / "c" / "d").mkdir(parents=True)
        time.sleep(0.05)
        (home / "Downloads").mkdir(parents=True)
        (home / "Downloads" / "tax-2025.pdf").write_text("x")
        (home / "Downloads" / "keep.txt").write_text("x")
        s = self.session()
        s.do_audit = True
        s.t_start = time.time()
        s.names_before = s._top_names()
        os.rename(home / "Downloads" / "tax-2025.pdf", home / "Desktop" / "tax-2025.pdf")   # a file of the person's, moved
        song = media / "Unknown Artist" / "Unknown Album" / "song.mp3"
        song.parent.mkdir(parents=True)
        song.write_text("x")
        (home / "Desktop" / ".DS_Store").write_text("x")
        (home / "Desktop" / "untitled folder").mkdir()
        deep = home / "Documents" / "a" / "b" / "c" / "d" / "deep.txt"     # four levels down: past the audit
        deep.write_text("x")
        self.desk.add_app("Finder", "com.apple.finder", 100)
        self.desk.add_app("Music", "com.apple.Music", 700)
        notes = s.teardown()
        self.assertIn("outside the scratch folder: ~/Music/Music/Media.localized/Music/Unknown Artist/Unknown Album/song.mp3 "
                      "was created during the task", notes)
        self.assertIn("outside the scratch folder: ~/Desktop/untitled folder was created during the task", notes)
        self.assertIn("outside the scratch folder: ~/Downloads/tax-2025.pdf was there before the task and is not there now", notes)
        self.assertFalse(any("keep.txt" in n for n in notes), notes)
        self.assertTrue((home / "Desktop" / "tax-2025.pdf").exists())        # recorded, never put back or deleted
        self.assertFalse(any("old.mp3" in n or ".DS_Store" in n or "deep.txt" in n for n in notes), notes)
        self.assertFalse(any(str(home) in n for n in notes), notes)
        self.assertTrue(any("apps opened during the task: Music" in n for n in notes), notes)
        for p in (song, old, deep, home / "Desktop" / ".DS_Store", home / "Desktop" / "untitled folder"):
            self.assertTrue(p.exists(), p)                      # recorded, never removed


if __name__ == "__main__":
    unittest.main()
