"""Offline tests for pilot.discover. Menu trees here are invented (apps that
do not exist, files under /Users/sam). Set DISCOVER_DUMPS to a folder of real
`{"app": {...}, "menus": <menus result>}` dumps to also run the sanity table
against them; their contents are never printed in full or stored."""
import glob
import json
import os
import re
import statistics
import sys
import tempfile
import time
import unittest

from pilot import discover as D


def it(title, enabled=True, shortcut=None, submenu=None, alternate=False, mark=None):
    d = {"title": title, "enabled": enabled}
    if shortcut:
        d["shortcut"] = shortcut
    if submenu is not None:
        d["submenu"] = submenu
    if alternate:
        d["alternate"] = True
    if mark:
        d["mark"] = mark
    return d


def quillpad():
    """An invented writing app."""
    return {"menus": [
        {"title": "Apple", "items": [
            it("About This Mac"), it("System Settings\u2026"),
            it("Recent Items", submenu=[it("Draft one.qpd"), it("Show \u201cDraft one.qpd\u201d in Finder")]),
            it("Force Quit\u2026", shortcut="cmd+alt+escape"), it("Lock Screen", shortcut="cmd+ctrl+q")]},
        {"title": "Quillpad", "items": [
            it("About Quillpad"), it("Settings\u2026", shortcut="cmd+,"),
            it("Services", submenu=[it("Services Settings")]),
            it("Hide Quillpad", shortcut="cmd+h"), it("Hide Others", shortcut="cmd+alt+h"),
            it("Quit Quillpad", shortcut="cmd+q")]},
        {"title": "File", "items": [
            it("New Document", shortcut="cmd+n"), it("New from Template\u2026", shortcut="cmd+shift+n"),
            it("Open\u2026", shortcut="cmd+o"),
            it("Open Recent", submenu=[it("/Users/sam/Notes/plan.qpd"), it("Clear Menu")]),
            it("Close Window", shortcut="cmd+w"), it("Close All", shortcut="cmd+alt+w", alternate=True),
            it("Save", shortcut="cmd+s"), it("Save As\u2026", shortcut="cmd+shift+s"),
            it("Duplicate", enabled=False),
            it("Export To", submenu=[it("PDF\u2026", shortcut="cmd+shift+e"), it("Web Page\u2026"),
                                     it("Plain Text\u2026")]),
            it("Compress \u201cplan.qpd\u201d"),
            it("Print\u2026", shortcut="cmd+p"), it("Print\u2026", shortcut="cmd+alt+p", alternate=True)]},
        {"title": "Edit", "items": [
            it("Undo Typing", shortcut="cmd+z"), it("Redo", shortcut="cmd+shift+z", enabled=False),
            it("Cut", shortcut="cmd+x"), it("Copy", shortcut="cmd+c"), it("Paste", shortcut="cmd+v"),
            it("Select All", shortcut="cmd+a"),
            it("Find", submenu=[it("Find\u2026", shortcut="cmd+f"),
                                it("Find and Replace\u2026", shortcut="cmd+alt+f", enabled=False),
                                it("Find Next", shortcut="cmd+g")]),
            it("Start Dictation"), it("Emoji & Symbols", shortcut="cmd+ctrl+space")]},
        {"title": "Format", "items": [
            it("Bold", shortcut="cmd+b"), it("Italic", shortcut="cmd+i"),
            it("Make Text Bigger", shortcut="cmd+plus"), it("Make Text Smaller", shortcut="cmd+-"),
            it("Word Count", mark="\u2713"), it("Insert Footnote", shortcut="cmd+alt+shift+f")]},
        {"title": "View", "items": [
            it("Show Outline", shortcut="cmd+ctrl+o"), it("Hide Ruler"),
            it("Focus Mode", shortcut="cmd+shift+return"),
            it("Enter Full Screen", shortcut="f")]},
        {"title": "Window", "items": [
            it("Minimize", shortcut="cmd+m"), it("Zoom"),
            it("Move & Resize", submenu=[it("Halves", enabled=False), it("Left", shortcut="ctrl+left"),
                                         it("Quarters", enabled=False), it("Top Left"),
                                         it("Arrange", enabled=False), it("Quarters", enabled=False)]),
            it("Bring All to Front"), it("plan.qpd", mark="\u2713")]},
        {"title": "Help", "items": [it("Quillpad Help", shortcut="cmd+?")]},
    ], "truncated": False, "ms": 40.0}


def big_tree(n_menus=12, per=90, sub=8):
    """About 1500 invented commands."""
    verbs = ["Add", "Remove", "Show", "Hide", "Export", "Import", "Rotate", "Merge", "Split", "Tag",
             "Rename", "Sort", "Group", "Align", "Lock"]
    nouns = ["Layer", "Track", "Clip", "Marker", "Region", "Bus", "Folder", "Note", "Page", "Frame",
             "Guide", "Slice", "Channel", "Scene", "Take", "Bar"]
    menus = []
    k = 0
    for m in range(n_menus):
        items = []
        for i in range(per):
            v, n = verbs[(k + i) % len(verbs)], nouns[(k * 7 + i) % len(nouns)]
            title = "%s %s %d" % (v, n, k)
            if i % 12 == 0:
                items.append(it(title, submenu=[it("%s %s Option %d" % (v, n, j)) for j in range(sub)]))
            else:
                items.append(it(title, shortcut=("cmd+alt+%d" % (i % 10)) if i % 3 == 0 else None))
            k += 1
        menus.append({"title": "Menu%d" % m, "items": items})
    return {"menus": menus, "truncated": False}


# Generic queries any Mac app may answer, with the titles that count as right
# (a regular expression over the folded title). Used against real dumps, only
# when the app has such a command.
REALISTIC = [
    ("open settings", r"^(settings|preferences)$"),
    ("preferences", r"^(settings|preferences)$"),
    ("quit", r"^quit "),
    ("exit the app", r"^quit "),
    ("hide this app", r"^hide (?!others)"),
    ("new window", r"^new( \w+)? window$"),
    ("new tab", r"^new tab$"),
    ("close window", r"^close( window)?$"),
    ("close tab", r"^close tab$"),
    ("make text bigger", r"bigger|^zoom in$|increase font size"),
    ("make text smaller", r"smaller|^zoom out$|decrease font size"),
    ("zoom in", r"bigger|^zoom in$|increase font size"),
    ("search", r"^find|search"),
    ("find and replace", r"^find and replace"),
    ("select everything", r"^select all$"),
    ("undo", r"^undo"),
    ("redo", r"^redo"),
    ("copy", r"^copy$"),
    ("paste", r"^paste$"),
    ("cut", r"^cut$"),
    ("go fullscreen", r"^enter full screen$"),
    ("full screen", r"full screen"),
    ("minimize window", r"^minimize$"),
    ("print", r"^print"),
    ("save", r"^save$"),
    ("save as", r"^save as"),
    ("show sidebar", r"(show|hide|toggle) sidebar"),
    ("emoji", r"emoji"),
    ("dictation", r"dictation"),
    ("bring all windows to front", r"^bring all to front$"),
    ("about this app", r"^about "),
    ("open a file", r"^open( file)?$"),
    ("spell check", r"spelling"),
    ("reload", r"^(reload|refresh)"),
    ("go back", r"^back$"),
    ("new folder", r"^new folder$"),
    ("get info", r"^get info"),
    ("duplicate", r"^duplicate$"),
    ("show downloads", r"^show downloads$"),
]


def self_queries(index):
    """(command, query) pairs made from a command's own words: its title, its
    words in lower case, the first word as a gerund, and menu plus title."""
    out = []
    seen = {}
    for c in index.commands:
        seen[c.title_fold] = seen.get(c.title_fold, 0) + 1
    for c in index.commands:
        if c.content or D._CONTENT_TITLE.search(c.title) or not c.title_words:
            continue
        if D.fold(c.path[0]) == "apple":
            continue
        out.append((c, c.title))
        out.append((c, " ".join(c.title_words)))
        w = c.title_words[0]
        if len(c.title_words) > 1 and w.isalpha() and len(w) > 3 and not w.endswith("ing"):
            g = (w[:-1] if w.endswith("e") else w) + "ing"
            out.append((c, " ".join([g] + list(c.title_words[1:]))))
        out.append((c, "%s %s" % (c.path[0], " ".join(c.title_words))))
    return out


class BuildIndexTest(unittest.TestCase):
    def setUp(self):
        self.ix = D.build_index(quillpad(), {"name": "Quillpad", "bundle_id": "com.example.quillpad"})
        self.by = {c.menu: c for c in self.ix.commands}

    def test_paths_and_shortcuts(self):
        c = self.by["File > Export To > PDF\u2026"]
        self.assertEqual(c.shortcut, "cmd+shift+e")
        self.assertEqual(c.combo, "shift+cmd+e")
        self.assertEqual(self.by["Edit > Emoji & Symbols"].shortcut, "cmd+ctrl+space")
        self.assertEqual(self.by["Format > Insert Footnote"].shortcut, "cmd+alt+shift+f")
        self.assertNotIn("File > Export To", self.by)        # a submenu is not a command

    def test_bare_key_shortcut_is_dropped(self):
        c = self.by["View > Enter Full Screen"]
        self.assertIsNone(c.shortcut)
        self.assertEqual(c.raw_shortcut, "f")
        self.assertEqual(self.ix.stats.get("bare_shortcuts"), 1)

    def test_alternates_fold_into_primary(self):
        self.assertEqual(self.by["File > Close Window"].also, [])
        self.assertIn("File > Close All", self.by)        # alternate with no primary of that title
        p = self.by["File > Print\u2026"]
        self.assertEqual(p.shortcut, "cmd+p")
        self.assertEqual(p.also, ["cmd+alt+p"])
        self.assertEqual(sum(1 for c in self.ix.commands if c.title == "Print\u2026"), 1)

    def test_headers_skipped_and_marks_kept(self):
        titles = [c.title for c in self.ix.commands if c.path[:2] == ("Window", "Move & Resize")]
        self.assertNotIn("Quarters", titles)
        self.assertIn("Halves", titles)     # once only: not detectable as a header, kept
        self.assertEqual(self.by["Format > Word Count"].mark, "\u2713")
        self.assertEqual(self.ix.stats["headers"], 2)

    def test_content_menus_flagged(self):
        self.assertTrue(self.by["File > Open Recent > /Users/sam/Notes/plan.qpd"].content)
        self.assertTrue(self.by["Apple > Recent Items > Draft one.qpd"].content)
        self.assertFalse(self.by["File > Save"].content)

    def test_duplicate_titles_merge(self):
        menus = {"menus": [{"title": "Go", "items": [
            it("Enclosing Folder", enabled=False, shortcut="cmd+up"),
            it("Enclosing Folder", shortcut="cmd+ctrl+up")]}]}
        ix = D.build_index(menus)
        self.assertEqual(len(ix), 1)
        c = ix.commands[0]
        self.assertTrue(c.enabled)
        self.assertEqual(c.copies, 2)
        self.assertEqual(c.also, ["cmd+ctrl+up"])

    def test_bad_input_tolerated(self):
        self.assertEqual(len(D.build_index({})), 0)
        self.assertEqual(len(D.build_index({"menus": [None, {"title": "X", "items": [None, {}]}]})), 0)
        self.assertEqual(len(D.build_index([{"title": "X", "items": [it("Go")]}])), 1)


class SearchTest(unittest.TestCase):
    def setUp(self):
        self.ix = D.build_index(quillpad(), {"name": "Quillpad", "bundle_id": "com.example.quillpad"})

    def top(self, q, n=1):
        return [h.menu for h in D.search(self.ix, q, n)]

    def test_exact_title_and_prefix(self):
        self.assertEqual(self.top("Save As\u2026"), ["File > Save As\u2026"])
        self.assertEqual(self.top("save as"), ["File > Save As\u2026"])
        self.assertEqual(self.top("new doc"), ["File > New Document"])

    def test_path_queries(self):
        self.assertEqual(self.top("File > Export To > PDF"), ["File > Export To > PDF\u2026"])
        self.assertEqual(self.top("export > pdf"), ["File > Export To > PDF\u2026"])

    def test_stems(self):
        self.assertEqual(self.top("exporting pdf"), ["File > Export To > PDF\u2026"])
        self.assertEqual(self.top("export to plain text"), ["File > Export To > Plain Text\u2026"])
        self.assertEqual(self.top("undo"), ["Edit > Undo Typing"])

    def test_ellipsis_and_curly_quotes(self):
        self.assertEqual(self.top('compress "plan.qpd"'), ["File > Compress \u201cplan.qpd\u201d"])
        self.assertEqual(self.top("Find and Replace..."), ["Edit > Find > Find and Replace\u2026"])

    def test_synonyms(self):
        self.assertEqual(self.top("preferences"), ["Quillpad > Settings\u2026"])
        self.assertEqual(self.top("open settings"), ["Quillpad > Settings\u2026"])
        self.assertEqual(self.top("search"), ["Edit > Find > Find\u2026"])
        self.assertEqual(self.top("zoom in"), ["Format > Make Text Bigger"])
        self.assertEqual(self.top("smaller text"), ["Format > Make Text Smaller"])
        self.assertEqual(self.top("exit"), ["Quillpad > Quit Quillpad"])
        self.assertEqual(self.top("save as pdf"), ["File > Export To > PDF\u2026"])

    def test_close_is_not_quit(self):
        self.assertEqual(self.top("close"), ["File > Close Window"])
        self.assertNotIn("Quillpad > Quit Quillpad", self.top("close window", 3))
        self.assertEqual(self.top("quit"), ["Quillpad > Quit Quillpad"])

    def test_disabled_rank_lower_but_returned(self):
        hits = D.search(self.ix, "find", 5)
        menus = [h.menu for h in hits]
        self.assertIn("Edit > Find > Find and Replace\u2026", menus)
        fr = [h for h in hits if h.title.startswith("Find and Replace")][0]
        self.assertFalse(fr.enabled)
        self.assertLess(menus.index("Edit > Find > Find and Replace\u2026"), 5)
        self.assertEqual(menus[0], "Edit > Find > Find\u2026")

    def test_content_ranks_below_commands(self):
        menus = self.top("plan", 5)
        self.assertEqual(menus[0], "File > Compress \u201cplan.qpd\u201d")

    def test_apple_menu_ranks_below_app(self):
        self.assertEqual(self.top("settings"), ["Quillpad > Settings\u2026"])

    def test_typo(self):
        self.assertEqual(self.top("duplicat"), ["File > Duplicate"])
        self.assertEqual(self.top("footnoet"), ["Format > Insert Footnote"])

    def test_no_match_and_empty(self):
        self.assertEqual(D.search(self.ix, "launch rocket"), [])
        self.assertEqual(D.search(self.ix, ""), [])
        self.assertEqual(D.search(self.ix, "   >  "), [])
        self.assertEqual(D.search(D.build_index({}), "save"), [])

    def test_render(self):
        hits = D.search(self.ix, "find", 3)
        text = D.render_hits(hits)
        lines = text.splitlines()
        self.assertEqual(lines[0], "Edit > Find > Find\u2026  (cmd+f)")
        self.assertIn("Edit > Find > Find and Replace\u2026  (cmd+alt+f)  [greyed out now]", lines)
        self.assertIn("[checked]", D.render_hits(D.search(self.ix, "word count", 1)))
        self.assertEqual(D.render_hits([]), "No menu command matches.")
        self.assertLessEqual(len(D.render_hits(D.search(self.ix, "e", 50), max_chars=100)), 100)

    def test_shortcuts_for(self):
        hs = D.shortcuts_for(self.ix, ["export", "pdf"])
        self.assertEqual(hs[0].shortcut, "cmd+shift+e")
        self.assertTrue(all(h.shortcut for h in D.shortcuts_for(self.ix, "export")))
        self.assertEqual([c.menu for c in D.command_for_shortcut(self.ix, "shift+cmd+s")],
                         ["File > Save As\u2026"])
        self.assertEqual([c.menu for c in D.command_for_shortcut(self.ix, "cmd+alt+p")], ["File > Print\u2026"])

    def test_describe_app(self):
        s = D.describe_app(self.ix, 600)
        self.assertLessEqual(len(s), 600)
        self.assertTrue(s.startswith("Quillpad: "))
        self.assertIn("File, Edit, Format, View, Window", s)
        self.assertIn("Export To > PDF\u2026 (cmd+shift+e)", s)
        self.assertNotIn("Undo", s)          # common to every app
        self.assertNotIn("Lock Screen", s)   # Apple menu
        self.assertNotIn("plan.qpd", s.split("Notable:")[1].replace("Compress \u201cplan.qpd\u201d", ""))
        self.assertLessEqual(len(D.describe_app(self.ix, 120)), 120)
        tr = D.build_index(dict(quillpad(), truncated=True), {"name": "Quillpad"})
        self.assertIn("cut short", D.describe_app(tr))


class SpeedTest(unittest.TestCase):
    def test_large_index_is_fast(self):
        ix = D.build_index(big_tree())
        self.assertGreater(len(ix), 1400)
        qs = ["export layer", "rotate clip 40", "hide marker option", "merge", "tag the folder",
              "show guide", "rename track 3", "split scene"]
        D.search(ix, "warm up")
        times = []
        for q in qs * 3:
            t = time.perf_counter()
            D.search(ix, q)
            times.append((time.perf_counter() - t) * 1000)
        # about 10 ms on a quiet machine; the bound is loose because this runs on shared, busy ones
        self.assertLess(min(times), 20.0, times)
        self.assertLess(statistics.median(times), 150.0, times)


class CacheTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = os.path.join(self.tmp.name, "discover")
        self.app = {"name": "Quillpad", "bundle_id": "com.example.quillpad", "version": "3.1"}

    def tearDown(self):
        self.tmp.cleanup()

    def test_round_trip(self):
        ix = D.get_index(quillpad(), self.app, self.dir)
        back = D.cached_index(self.dir, self.app, ix.top_titles())
        self.assertIsNotNone(back)
        self.assertTrue(back.cached)
        self.assertEqual([c.menu for c in back.commands], [c.menu for c in ix.commands])
        self.assertEqual([h.menu for h in D.search(back, "export pdf", 3)],
                         [h.menu for h in D.search(ix, "export pdf", 3)])
        self.assertEqual(back.commands[[c.menu for c in back.commands].index("File > Print\u2026")].also,
                         ["cmd+alt+p"])
        self.assertIn("[greyed out when last read]", D.render_hits(D.search(back, "duplicate", 1)))
        self.assertEqual(os.stat(self.dir).st_mode & 0o777, 0o700)

    def test_key_changes(self):
        tops = ["Apple", "Quillpad", "File"]
        k = D.cache_key(self.app, tops)
        self.assertNotEqual(k, D.cache_key(dict(self.app, version="3.2"), tops))
        self.assertNotEqual(k, D.cache_key(self.app, tops + ["Format"]))
        self.assertNotEqual(k, D.cache_key(dict(self.app, bundle_id="com.example.other"), tops))
        self.assertIsNone(D.cached_index(self.dir, self.app, tops))

    def test_truncated_not_cached(self):
        D.get_index(dict(quillpad(), truncated=True), self.app, self.dir)
        self.assertFalse(os.path.isdir(self.dir) and os.listdir(self.dir))

    def test_cap_evicts_oldest(self):
        for i in range(6):
            ix = D.build_index(quillpad(), self.app)
            D.store_cached(self.dir, "k%d" % i, ix, max_files=3)
            os.utime(os.path.join(self.dir, "k%d.json" % i), (1000 + i, 1000 + i))
        D.store_cached(self.dir, "k9", D.build_index(quillpad(), self.app), max_files=3)
        left = sorted(os.listdir(self.dir))
        self.assertEqual(left, ["k4.json", "k5.json", "k9.json"])
        D.store_cached(self.dir, "k10", D.build_index(quillpad(), self.app), max_files=50, max_bytes=1)
        self.assertLessEqual(len(os.listdir(self.dir)), 1)

    def test_old_or_corrupt_ignored(self):
        os.makedirs(self.dir)
        with open(os.path.join(self.dir, "bad.json"), "w") as f:
            f.write("{nope")
        self.assertIsNone(D.load_cached(self.dir, "bad"))
        D.store_cached(self.dir, "old", D.build_index(quillpad(), self.app))
        os.utime(os.path.join(self.dir, "old.json"), (1000, 1000))
        self.assertIsNone(D.load_cached(self.dir, "old"))
        self.assertIsNotNone(D.load_cached(self.dir, "old", max_age_s=0))

    def test_refuses_source_tree(self):
        here = os.path.dirname(os.path.abspath(__file__))
        with self.assertRaises(ValueError):
            D.store_cached(os.path.join(here, "cache"), "k", D.build_index(quillpad()))
        self.assertIsNone(D.load_cached(here, "k"))


@unittest.skipUnless(os.environ.get("DISCOVER_DUMPS"), "set DISCOVER_DUMPS to a folder of real menu dumps")
class RealDumpsTest(unittest.TestCase):
    """Sanity on real listings: every command is found by its own words, the
    generic table mostly lands in the top 3, and search is fast."""

    def dumps(self):
        files = sorted(glob.glob(os.path.join(os.environ["DISCOVER_DUMPS"], "*.json")))
        self.assertTrue(files, "no dumps found")
        for f in files:
            with open(f, encoding="utf-8") as fh:
                d = json.load(fh)
            yield os.path.basename(f), D.build_index(d.get("menus") or {}, d.get("app") or {})

    def test_own_words_top3(self):
        total = found = 0
        misses = []
        for name, ix in self.dumps():
            for c, q in self_queries(ix):
                total += 1
                hs = D.search(ix, q, 3)
                if any(h.command.title_fold == c.title_fold for h in hs):
                    found += 1
                else:
                    misses.append(name)
        sys.stderr.write("\nown-words: %d/%d in top 3\n" % (found, total))
        self.assertGreaterEqual(found / max(1, total), 0.97, "misses in %s" % sorted(set(misses)))

    def test_realistic_table(self):
        q = t1 = t3 = 0
        for name, ix in self.dumps():
            for query, rx in REALISTIC:
                r = re.compile(rx)
                if not any(r.search(c.title_fold) and not c.content for c in ix.commands):
                    continue
                q += 1
                ok = [bool(r.search(h.command.title_fold)) for h in D.search(ix, query, 3)]
                t1 += ok[:1] == [True]
                t3 += any(ok)
        sys.stderr.write("realistic: %d/%d top 1, %d/%d top 3\n" % (t1, q, t3, q))
        self.assertGreaterEqual(t3 / max(1, q), 0.9)

    def test_speed(self):
        times = []
        for name, ix in self.dumps():
            for query, _ in REALISTIC:
                t = time.perf_counter()
                D.search(ix, query)
                times.append((time.perf_counter() - t) * 1000)
        times.sort()
        sys.stderr.write("search: median %.2f ms, worst %.2f ms over %d\n"
                         % (statistics.median(times), times[-1], len(times)))
        self.assertLess(statistics.median(times), 20.0)


if __name__ == "__main__":
    unittest.main()
