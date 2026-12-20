"""Tests for pilot.helpbook: no network and no real help cache.

The fixture indexes under fixtures/help/Generated are built by `build_blob`
below, which writes the attribute coding helpbook decodes (the same layout as
the files macOS keeps), archived with plistlib and compressed with
/usr/bin/compression_tool. `write_fixtures(dir)` rebuilds them. The support
page fixture is synthetic text in Apple's page markup."""

import io
import json
import os
import plistlib
import shutil
import struct
import subprocess
import tempfile
import threading
import time
import unittest
import urllib.error
import urllib.request

from pilot import helpbook as hb
from pilot.helpbook import HelpBooks, Topic

HERE = os.path.dirname(os.path.abspath(__file__))
FIX = os.path.join(HERE, "fixtures", "help")
GEN = os.path.join(FIX, "Generated")
PAGE = os.path.join(FIX, "page_sk100.html")
HAVE_TOOL = os.path.exists(hb.COMPRESSION_TOOL)


# ---------------------------------------------------------------- fixture writers

def build_blob(attrs):
    """An attribute-set blob: header, values, 9-byte records, key table."""
    head = bytearray(b"\xde\xba\x00\x01\x00\x00" + b"\x00" * 8 + b"\x1d\x00\x00\x00")
    head += b"\x00" * (0x27 - len(head))
    cls = b"__class:CSSearchableItemAttributeSet\x00"
    body = bytearray(head + struct.pack("<I", len(cls)) + cls + b"\x90\x0a\x00\x00")
    offsets = []
    for key, val in attrs:
        offsets.append(len(body))
        if isinstance(val, list):
            strs = b"".join(struct.pack("<I", len(s.encode()) + 1) + s.encode() + b"\x00" for s in val)
            body += struct.pack("<IHI", 6 + len(strs), len(val), len(strs)) + strs
        elif isinstance(val, float):
            body += struct.pack("<d", val)
        elif key == "kMDItemTextContent":
            raw = b"\xff\xfe" + val.encode("utf-16-le") + b"\x00\x00"
            body += struct.pack("<I", len(raw)) + raw
        else:
            raw = val.encode("utf-8") + b"\x00"
            body += struct.pack("<I", len(raw)) + raw
    body += b"\x00\x00\x01\x00\x02\x00"            # stands in for the hash table
    table = bytearray()
    key_off = {}
    for key, _ in attrs:
        key_off[key] = len(table)
        table += struct.pack("<H", len(key)) + key.encode() + b"\x00"
    order = list(range(len(attrs)))
    order = order[1::2] + order[0::2]              # records need not follow key order
    for j in order:
        body += bytes([0xF4]) + struct.pack("<II", key_off[attrs[j][0]], offsets[j])
    body += b"\x00" * 7
    k = len(body)
    body += b"\xf1" + table
    struct.pack_into("<I", body, 6, len(body))
    struct.pack_into("<I", body, 10, k + 1)
    return bytes(body)


def topic_attrs(tid, title, summary, keywords=(), text=""):
    return [
        ("kMDItemKeywords", list(keywords)),
        ("_kMDItemHelpTitle", title),
        ("_kMDItemHelpPath", "/redirect.html?topic=%s#%s" % (tid, tid)),
        ("kMDItemDescription", summary),
        ("kMDItemContentType", "com.apple.help.topic"),
        ("_kMDItemHelpIdentifier", tid),
        ("kMDItemDisplayName", title),
        ("_kMDItemHelpTags", [tid]),
        ("_kMDItemHelpSummary", summary),
        ("_kMDItemExpirationDate", 1.0e9),
        ("kMDItemTextContent", text),
    ]


def keyed_archive(root_obj, extra_objects):
    """A minimal NSKeyedArchiver plist: `extra_objects` are appended and can
    be referenced by UID from `root_obj`."""
    objs = ["$null", root_obj] + extra_objects
    return plistlib.dumps({"$version": 100000, "$archiver": "NSKeyedArchiver",
                           "$top": {"root": plistlib.UID(1)}, "$objects": objs},
                          fmt=plistlib.FMT_BINARY)


def index_bytes(topics):
    """An archived, uncompressed index of `topics` (list of attrs lists)."""
    objs = []
    base = 2

    def add(o):
        objs.append(o)
        return plistlib.UID(base + len(objs) - 1)

    k1, k2, v1 = add("CS_INDEXABLE_ITEMS_VERSION"), add("CS_INDEXABLE_ITEMS"), add("1.0")
    item_cls = add({"$classname": "CSSearchableItem", "$classes": ["CSSearchableItem", "NSObject"]})
    set_cls = add({"$classname": "CSSearchableItemAttributeSet",
                   "$classes": ["CSSearchableItemAttributeSet", "NSObject"]})
    items = []
    for attrs in topics:
        blob = add(build_blob(attrs))
        aset = add({"container": blob, "$class": set_cls})
        items.append(add({"attributes": aset, "$class": item_cls}))
    arr_cls = add({"$classname": "NSArray", "$classes": ["NSArray", "NSObject"]})
    dict_cls = add({"$classname": "NSDictionary", "$classes": ["NSDictionary", "NSObject"]})
    arr = add({"NS.objects": items, "$class": arr_cls})
    root = {"NS.keys": [k1, k2], "NS.objects": [v1, arr], "$class": dict_cls}
    return keyed_archive(root, objs)


def lzfse(data):
    done = subprocess.run([hb.COMPRESSION_TOOL, "-encode", "-a", "lzfse"], input=data,
                          stdout=subprocess.PIPE, check=True)
    return done.stdout


def help_cache_bytes(books):
    """HelpCache.plist-like archive: {"UserBooks": {id: {HPD...}}}."""
    objs = []
    base = 2

    def add(o):
        objs.append(o)
        return plistlib.UID(base + len(objs) - 1)

    dict_cls = add({"$classname": "NSDictionary", "$classes": ["NSDictionary", "NSObject"]})

    def mkdict(d):
        keys, vals = [], []
        for k, v in d.items():
            keys.append(add(k))
            vals.append(mkdict(v) if isinstance(v, dict) else add(v))
        return add({"NS.keys": keys, "NS.objects": vals, "$class": dict_cls})

    user = mkdict(books)
    root = {"NS.keys": [add("UserBooks"), add("CacheVersion")], "NS.objects": [user, add("1")],
            "$class": dict_cls}
    return keyed_archive(root, objs)


SKETCH = [
    topic_attrs("sk100", "Combine drawings in Sketch on Mac",
                "You can merge pages from several drawings into one drawing.",
                ["merge", "combine", "pages"],
                "You can merge pages from several drawings into one drawing.  Combine drawings in Sketch "
                "on Mac Open the drawings you want to combine. Choose View > Thumbnails. Drag the "
                "thumbnails from one sidebar to the other. See also Export a drawing as PDF"),
    topic_attrs("sk101", "Export a drawing as PDF in Sketch on Mac",
                "Save a copy of a drawing as a PDF file.", ["export", "PDF"],
                "Save a copy of a drawing as a PDF file.  Export a drawing as PDF in Sketch on Mac "
                "Choose File > Export as PDF. Enter a name, then click Save."),
    topic_attrs("sk102", "Add, delete, or move pages in Sketch on Mac",
                "Rearrange the pages of a drawing.", ["blank page", "remove page"],
                "Rearrange the pages of a drawing.  Add, delete, or move pages in Sketch on Mac "
                "Choose Edit > Insert > Blank Page. Select a page, then press Delete."),
    topic_attrs("sk103", "Keyboard shortcuts in Sketch on Mac",
                "Shortcuts for common Sketch commands.", ["keys"], ""),
]
SKETCH_OLD = [topic_attrs("sk001", "Old guide welcome", "An older edition.", [], "")]
MACHELP = [
    topic_attrs("mh001", "Zip and unzip files and folders on Mac",
                "Compressed files take less space.", ["compress", "archive", "zip"],
                "Compressed files take less space.  Zip and unzip files and folders on Mac "
                "Control-click a folder, then choose Compress."),
    topic_attrs("mh002", "Organize files in folders on Mac",
                "Keep documents and pictures in folders.", ["move", "folder"],
                "Keep documents and pictures in folders.  Organize files in folders on Mac "
                "Choose File > New Folder. Drag an item to a folder to move it."),
    topic_attrs("mh003", "Change the desktop wallpaper on Mac",
                "Pick a picture for the desktop.", ["background"], ""),
    topic_attrs("mh004", "If you can't compress a file on Mac",
                "What to try when Compress is missing.", [], ""),
    topic_attrs("mh005", "Take a screenshot on Mac",
                "Capture the screen or a window.", ["screen shot", "capture"], ""),
]
META = {
    "com.example.Sketch.help*2.0": {"HPDBookIdentifier": "com.example.Sketch.help*2.0",
                                    "HPDAppBundleID": "com.example.Sketch", "HPDBookTitle": "Sketch",
                                    "HPDProductName": "sketch", "HPDAppVersion": "2.0"},
    "com.apple.machelp*1.0": {"HPDBookIdentifier": "com.apple.machelp*1.0",
                              "HPDProductName": "mac-help", "HPDAppVersion": "1.0",
                              "HPDBookExactMatchPath": "/Users/sam/Library/Caches/x.plist"},
}


def write_fixtures(root):
    """(Re)write the committed fixtures under `root` (fixtures/help)."""
    gen = os.path.join(root, "Generated")
    for name, topics in (("com.example.Sketch.help*2.0", SKETCH), ("com.example.Sketch.help*1.0", SKETCH_OLD),
                         ("com.apple.machelp*1.0", MACHELP)):
        os.makedirs(os.path.join(gen, name), exist_ok=True)
        with open(os.path.join(gen, name, "en_US.cshelpindex"), "wb") as f:
            f.write(lzfse(index_bytes(topics)))
    os.makedirs(os.path.join(gen, "quickplayer"), exist_ok=True)
    with open(os.path.join(gen, "quickplayer", "en_US.json"), "w") as f:
        json.dump({"topics": [{"id": "qp1", "title": "Trim a clip in Quick Player",
                               "summary": "Remove the start or end of a clip.",
                               "keywords": ["trim"], "text": ""}]}, f, indent=1)
    with open(os.path.join(root, "HelpCache.plist"), "wb") as f:
        f.write(help_cache_bytes(META))


class FakeFetch(object):
    def __init__(self, pages=None, default=None, delay=0.0, raise_exc=None):
        self.pages = pages or {}
        self.default = default
        self.delay = delay
        self.raise_exc = raise_exc
        self.urls = []
        self.lock = threading.Lock()

    def __call__(self, url, timeout_s):
        with self.lock:
            self.urls.append(url)
        if self.delay:
            time.sleep(self.delay)
        if self.raise_exc:
            raise self.raise_exc
        return self.pages.get(url, self.default)


def page_bytes():
    with open(PAGE, "rb") as f:
        return f.read()


SK100_URL = "https://support.apple.com/guide/sketch/sk100/mac"


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="helpbook-test-")
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def books(self, fetcher=None, fetch=True, index_dir=GEN, timeout_s=0.5):
        return HelpBooks(os.path.join(self.tmp, "cache"), fetch=fetch, index_dir=index_dir,
                         timeout_s=timeout_s, fetcher=fetcher or FakeFetch({SK100_URL: page_bytes()}))


# ---------------------------------------------------------------- decoding

class Decode(Base):
    def test_blob_round_trip_pairs_fields(self):
        a = hb.decode_attributes(build_blob(SKETCH[1]))
        self.assertEqual(a["_kMDItemHelpTitle"], "Export a drawing as PDF in Sketch on Mac")
        self.assertEqual(a["_kMDItemHelpSummary"], "Save a copy of a drawing as a PDF file.")
        self.assertEqual(a["_kMDItemHelpIdentifier"], "sk101")
        self.assertEqual(a["kMDItemKeywords"], ["export", "PDF"])
        self.assertTrue(a["kMDItemTextContent"].startswith("Save a copy"))
        self.assertNotIn("_kMDItemExpirationDate", a)

    def test_topic_id_falls_back_to_path(self):
        attrs = [x for x in SKETCH[0] if x[0] != "_kMDItemHelpIdentifier"]
        t = hb.topic_from_attributes(hb.decode_attributes(build_blob(attrs)))
        self.assertEqual(t["id"], "sk100")

    @unittest.skipUnless(HAVE_TOOL, "needs /usr/bin/compression_tool")
    def test_committed_fixture_index_decodes(self):
        with open(os.path.join(GEN, "com.example.Sketch.help*2.0", "en_US.cshelpindex"), "rb") as f:
            raw = f.read()
        self.assertTrue(raw.startswith(b"bvx"))
        topics = hb.decode_index_bytes(raw)
        by = {t["id"]: t for t in topics}
        self.assertEqual(sorted(by), ["sk100", "sk101", "sk102", "sk103"])
        for attrs in SKETCH:                      # every title with its own id and summary
            d = dict(attrs)
            t = by[d["_kMDItemHelpIdentifier"]]
            self.assertEqual(t["title"], d["_kMDItemHelpTitle"])
            self.assertEqual(t["summary"], d["_kMDItemHelpSummary"])
            self.assertEqual(t["keywords"], d["kMDItemKeywords"])

    def test_plain_plist_index_and_json_index(self):
        topics = hb.decode_index_bytes(index_bytes(MACHELP))
        self.assertEqual(len(topics), len(MACHELP))
        h = self.books()
        self.assertIn("quickplayer", h.books())
        self.assertEqual([t.id for t in h.search("trim a clip", app_name="Quick Player", system=False)], ["qp1"])

    def test_garbage(self):
        for junk in (b"", b"garbage", b"\xde\xba\x00\x01" + b"\xff" * 40, b"bvx2" + b"\x00" * 20):
            with self.assertRaises(ValueError):
                if junk.startswith(b"\xde"):
                    hb.decode_attributes(junk)
                else:
                    hb.decode_index_bytes(junk)
        with self.assertRaises(ValueError):
            hb.decode_attributes(b"\x00" * 64)
        gen = os.path.join(self.tmp, "Generated")
        os.makedirs(os.path.join(gen, "com.example.Broken.help*1.0"))
        with open(os.path.join(gen, "com.example.Broken.help*1.0", "en_US.cshelpindex"), "wb") as f:
            f.write(b"bvx2 not really lzfse")
        h = self.books(index_dir=gen)
        self.assertEqual(h.books(), ["com.example.Broken.help"])
        self.assertEqual(h.search("anything at all", bundle_id="com.example.Broken"), [])
        self.assertTrue(h.lookup("anything", bundle_id="com.example.Broken").startswith("help: no Apple"))
        self.assertIsNone(h.brief("anything", bundle_id="com.example.Broken"))

    def test_missing_index_dir(self):
        h = self.books(index_dir=os.path.join(self.tmp, "nope"))
        self.assertEqual(h.books(), [])
        self.assertIsNone(h.book_for(app_name="Sketch"))
        self.assertEqual(h.search("compress"), [])

    @unittest.skipUnless(HAVE_TOOL, "needs /usr/bin/compression_tool")
    def test_decoded_index_is_cached_by_size_and_mtime(self):
        gen = os.path.join(self.tmp, "Generated")
        shutil.copytree(GEN, gen)
        h = self.books(index_dir=gen)
        self.assertTrue(h.search("export pdf", app_name="Sketch"))
        cached = os.listdir(os.path.join(self.tmp, "cache", "index"))
        self.assertEqual(len(cached), 2)             # Sketch and the macOS guide
        real = hb.decode_index_bytes
        hb.decode_index_bytes = lambda raw, timeout_s=30.0: self.fail("decoded twice")
        try:
            self.assertTrue(self.books(index_dir=gen).search("export pdf", app_name="Sketch"))
        finally:
            hb.decode_index_bytes = real


# ---------------------------------------------------------------- books

class BookFor(Base):
    def test_rules(self):
        h = self.books()
        self.assertEqual(h.books(), ["com.apple.machelp", "com.example.Sketch.help", "quickplayer"])
        self.assertEqual(h.book_for(bundle_id="com.example.Sketch"), "com.example.Sketch.help")
        self.assertEqual(h.book_for(bundle_id="COM.EXAMPLE.SKETCH"), "com.example.Sketch.help")
        self.assertEqual(h.book_for(app_name="Sketch"), "com.example.Sketch.help")
        self.assertEqual(h.book_for(app_name="Sketch.app"), "com.example.Sketch.help")
        self.assertEqual(h.book_for(app_name="Quick Player"), "quickplayer")
        self.assertIsNone(h.book_for(app_name="Finder"))
        self.assertIsNone(h.book_for(bundle_id="com.apple.finder"))
        self.assertIsNone(h.book_for(app_name="Ske"))
        self.assertIsNone(h.book_for())

    def test_rules_without_metadata(self):
        gen = os.path.join(self.tmp, "Generated")
        for name, topics in (("com.example.QuickPlayerX.help*3.0", MACHELP[:1]),
                             ("com.example.Calc.remote.help*1.0", MACHELP[:1])):
            os.makedirs(os.path.join(gen, name))
            with open(os.path.join(gen, name, "en_US.cshelpindex"), "wb") as f:
                f.write(index_bytes(topics))
        h = self.books(index_dir=gen)
        self.assertEqual(h.book_for(bundle_id="com.example.QuickPlayerX"), "com.example.QuickPlayerX.help")
        self.assertEqual(h.book_for(bundle_id="com.example.Calc"), "com.example.Calc.remote.help")
        self.assertEqual(h.book_for(app_name="Quick Player"), "com.example.QuickPlayerX.help")
        self.assertEqual(h.book_for(app_name="Calc"), "com.example.Calc.remote.help")

    @unittest.skipUnless(HAVE_TOOL, "needs /usr/bin/compression_tool")
    def test_latest_version_wins(self):
        h = self.books()
        ids = [t.id for t in h.search("old guide welcome", app_name="Sketch", system=False, k=5)]
        self.assertNotIn("sk001", ids)
        self.assertEqual(h.search("combine drawings", app_name="Sketch", k=1)[0].id, "sk100")


# ---------------------------------------------------------------- ranking

@unittest.skipUnless(HAVE_TOOL, "needs /usr/bin/compression_tool")
class Ranking(Base):
    def test_multi_part_goal_surfaces_each_part(self):
        h = self.books()
        goal = "Tidy the Downloads folder: put the pictures into a folder called Images, then compress the Images folder"
        got = h.search(goal, app_name="Finder", k=3)
        ids = [t.id for t in got]
        self.assertIn("mh001", ids[:2])            # compressing
        self.assertIn("mh002", ids[:2])            # moving into folders
        self.assertTrue(all(t.book == "com.apple.machelp" and t.app == "macOS" for t in got))
        self.assertNotEqual(ids[0], "mh004")       # how-to before troubleshooting

    def test_app_book_first_and_system_flag(self):
        h = self.books()
        got = h.search("combine the chapter files into one drawing, leaving out blank pages", app_name="Sketch")
        self.assertEqual(got[0].id, "sk100")
        self.assertEqual(got[0].app, "Sketch")
        self.assertIn("sk102", [t.id for t in got])
        only = h.search("compress a folder", app_name="Sketch", system=False)
        self.assertTrue(all(t.book == "com.example.Sketch.help" for t in only))
        self.assertEqual(h.search("compress a folder", app_name="Sketch")[0].id, "mh001")

    def test_floor_and_noise(self):
        h = self.books()
        self.assertEqual(h.search("bake a sourdough loaf", app_name="Sketch"), [])
        self.assertEqual(h.search("", app_name="Sketch"), [])
        self.assertEqual(h.search("the and of", app_name="Sketch"), [])
        self.assertEqual(h.search("export", app_name="Sketch", k=0), [])

    def test_stems_and_synonyms(self):
        h = self.books()
        self.assertEqual(h.search("exporting drawings to PDFs", app_name="Sketch", k=1)[0].id, "sk101")
        self.assertEqual(h.search("merge drawings", app_name="Sketch", k=1)[0].id, "sk100")
        self.assertEqual(h.search("zip a folder", app_name="Finder", k=1)[0].id, "mh001")

    def test_search_is_fast_once_loaded(self):
        h = self.books()
        h.search("compress", app_name="Sketch")
        t = time.monotonic()
        for _ in range(20):
            h.search("put pictures into a folder then compress it", app_name="Sketch")
        self.assertLess((time.monotonic() - t) / 20, 0.05)


# ---------------------------------------------------------------- page text

class Extract(unittest.TestCase):
    def test_topic_body_only(self):
        text = hb.extract_steps(page_bytes(), "Combine drawings in Sketch on Mac", "sk100")
        lines = text.splitlines()
        self.assertEqual(lines[0], "Combine drawings in Sketch on Mac")
        self.assertEqual(lines[1], "You can merge pages from several drawings into one drawing.")
        self.assertIn("- Open the drawings you want to combine.", lines)
        self.assertIn("- In each drawing, choose View > Thumbnails.", lines)
        self.assertIn("  - Move pages: Drag the thumbnails to the other sidebar.", lines)
        for gone in ("Select version", "Table of contents", "Welcome to Sketch", "See also", "Helpful?",
                     "Export a drawing as PDF", "Open Sketch for me", "Copyright", "All rights",
                     "alert(", "Character limit", "<", "{"):
            self.assertNotIn(gone, text)
        tip = [x for x in lines if x.startswith("Tip:")][0]
        self.assertLessEqual(len(tip), 200)
        for ln in lines:
            self.assertEqual(ln, hb.one_line(ln, 0) if not ln.startswith("  ") else "  " + hb.one_line(ln, 0))

    def test_title_fallback_without_topic_body(self):
        page = ("<html><body><ul class='toc'><li>Combine drawings</li></ul><div>"
                "<h1>Combine drawings</h1><p>Drag the thumbnails to the other window, then save.</p>"
                "</div><div id='helpful'>Helpful?</div></body></html>")
        self.assertEqual(hb.extract_steps(page, "Combine drawings"),
                         "Combine drawings\nDrag the thumbnails to the other window, then save.")

    def test_garbage_pages(self):
        for junk in (None, b"", b"\x00\xff\xfe" * 100, "no markup at all", 42, b"<html></html>",
                     b"<body class='AppleTopic'><h1>x</h1></body>"):
            self.assertIsNone(hb.extract_steps(junk))

    def test_index_text_fallback_format(self):
        d = dict(SKETCH[0])
        s = hb.steps_from_index_text(d["_kMDItemHelpTitle"], d["_kMDItemHelpSummary"], d["kMDItemTextContent"])
        self.assertEqual(s.splitlines(), [
            "Combine drawings in Sketch on Mac",           # the sentences that say what to do, and only those
            "- Open the drawings you want to combine.",
            "- Choose View > Thumbnails.",
            "- Drag the thumbnails from one sidebar to the other."])
        self.assertIsNone(hb.steps_from_index_text("t", "s", ""))

    def test_cap_lines(self):
        self.assertEqual(hb.cap_lines(["aaaa", "bbbb", "cccc"], 9), "aaaa\nbbbb")
        self.assertEqual(hb.cap_lines(["a" * 50], 10), "a" * 9 + "\u2026")
        self.assertEqual(hb.one_line("a\x00b\u202ec\n\td"), "a b c d")


# ---------------------------------------------------------------- steps, cache, network

@unittest.skipUnless(HAVE_TOOL, "needs /usr/bin/compression_tool")
class Steps(Base):
    def topic(self, h, q="combine drawings"):
        return h.search(q, app_name="Sketch", k=1)[0]

    def test_fetch_then_cache(self):
        f = FakeFetch({SK100_URL: page_bytes()})
        h = self.books(f)
        t = self.topic(h)
        s1 = h.steps(t)
        self.assertIn("- In each drawing, choose View > Thumbnails.", s1)
        self.assertEqual(f.urls, [SK100_URL])
        self.assertEqual(h.steps(t), s1)
        self.assertEqual(len(f.urls), 1)                     # second call: no fetch
        f2 = FakeFetch()
        h2 = self.books(f2)
        self.assertEqual(h2.steps(self.topic(h2)), s1)        # new instance: disk cache
        self.assertEqual(f2.urls, [])
        short = h.steps(t, max_chars=80)
        self.assertLessEqual(len(short), 80)
        self.assertTrue(s1.startswith(short))

    def test_only_slug_and_topic_id_leave(self):
        f = FakeFetch({SK100_URL: page_bytes()})
        h = self.books(f)
        h.brief("Combine the three chapter drawings in the bench folder for Sam", app_name="Sketch")
        h.lookup("merge drawings for Sam's chapter", app_name="Sketch")
        self.assertTrue(f.urls)
        for url in f.urls:
            self.assertRegex(url, r"^https://support\.apple\.com/guide/(sketch|mac-help)/[a-z0-9]+/mac$")
            for word in ("bench", "chapter", "sam", "three", "merge"):
                self.assertNotIn(word, url.lower())

    def test_fetch_off(self):
        f = FakeFetch({SK100_URL: page_bytes()})
        h = self.books(f, fetch=False)
        s = h.steps(self.topic(h))                            # local index text instead
        self.assertEqual(s.splitlines()[1], "- Open the drawings you want to combine.")
        self.assertIsNone(h.steps(self.topic(h, "keyboard shortcuts")))   # no local text
        self.assertEqual(f.urls, [])

    def test_timeout_error_and_garbage_fall_back(self):
        for f in (FakeFetch(default=None), FakeFetch(raise_exc=OSError("timed out")),
                  FakeFetch(raise_exc=urllib.error.URLError("down")), FakeFetch(default=b"\x00garbage")):
            h = self.books(f)
            keys = self.topic(h, "keyboard shortcuts")
            self.assertIsNone(h.steps(keys))
            self.assertIsNone(h.steps(keys))
            self.assertEqual(len(f.urls), 1)                  # a failure is not retried
            self.assertTrue(h.steps(self.topic(h)).startswith("Combine drawings in Sketch on Mac"))

    def test_bad_topics(self):
        f = FakeFetch()
        h = self.books(f)
        for t in (Topic("com.example.Sketch.help", "Sketch", "../etc", "x"),
                  Topic("com.example.Sketch.help", "Sketch", "", "x"),
                  Topic("no.such.book", "X", "sk100", "x"), "not a topic", None):
            self.assertIsNone(h.steps(t))
        self.assertEqual(f.urls, [])
        self.assertIsNone(h.steps(self.topic(h), max_chars=0))

    def test_brief_and_lookup(self):
        h = self.books()
        b = h.brief("Combine the chapter drawings into one, leaving out blank pages", app_name="Sketch",
                    max_chars=900)
        self.assertLessEqual(len(b), 900)
        lines = b.splitlines()
        self.assertTrue(lines[0].startswith("Apple's help"))
        self.assertIn("## Combine drawings in Sketch on Mac (Sketch User Guide)", lines)
        self.assertIn("- In each drawing, choose View > Thumbnails.", lines)
        self.assertEqual(sum(1 for x in lines if x.startswith("## ")), 2)
        self.assertIsNone(h.brief("bake a sourdough loaf", app_name="Sketch"))
        self.assertIsNone(h.brief("combine drawings", app_name="Sketch", max_chars=40))
        one = h.brief("combine drawings", app_name="Sketch", k=1)
        self.assertEqual(sum(1 for x in one.splitlines() if x.startswith("## ")), 1)
        ans = h.lookup("combine drawings", app_name="Sketch", max_chars=900)
        self.assertLessEqual(len(ans), 900)
        self.assertTrue(ans.startswith("help (Sketch User Guide): Combine drawings in Sketch on Mac"))
        self.assertIn("choose View > Thumbnails", ans)
        miss = h.lookup("bake a sourdough\nloaf", app_name="Sketch")
        self.assertEqual(miss, 'help: no Apple help topic matched "bake a sourdough loaf".')
        self.assertNotIn("\n", miss)

    def test_thread_safety_smoke(self):
        f = FakeFetch({SK100_URL: page_bytes()}, delay=0.01)
        h = self.books(f)
        errors, results = [], []

        def work(i):
            try:
                for _ in range(5):
                    results.append((h.search("put pictures into a folder, then compress it", app_name="Finder"),
                                    h.brief("combine drawings", app_name="Sketch"),
                                    h.lookup("export pdf", bundle_id="com.example.Sketch")))
            except Exception as e:  # pragma: no cover - the test fails on any
                errors.append(e)

        threads = [threading.Thread(target=work, args=(i,)) for i in range(8)]
        for t in threads:
            t.start()
        for t in threads:
            t.join(30)
        self.assertEqual(errors, [])
        self.assertEqual(len(results), 40)
        first = results[0]
        for r in results:
            self.assertEqual([x.id for x in r[0]], [x.id for x in first[0]])
            self.assertEqual(r[1], first[1])
            self.assertEqual(r[2], first[2])


class Network(unittest.TestCase):
    def test_host_allow_list(self):
        ok = ["https://support.apple.com/guide/preview/prvw1/mac", "https://help.apple.com/assets/x/y",
              "https://cds.apple.com/content/services/book?product=x", "https://SUPPORT.apple.com:443/guide/x"]
        bad = ["http://support.apple.com/guide/x", "https://support.apple.com.evil.example/x",
               "https://evil.example/support.apple.com", "https://support.apple.com@evil.example/",
               "https://user:pw@support.apple.com/x", "https://support.apple.com:8443/x",
               "ftp://support.apple.com/x", "https://apple.com/x", "https://www.apple.com/x",
               "file:///Users/sam/x", "javascript:alert(1)", "", "https://[::1]/x"]
        for u in ok:
            self.assertTrue(hb.allowed_url(u), u)
        for u in bad:
            self.assertFalse(hb.allowed_url(u), u)

    def test_http_get_refuses_before_any_connection(self):
        real = urllib.request.OpenerDirector.open
        urllib.request.OpenerDirector.open = lambda *a, **k: self.fail("network used")
        try:
            self.assertIsNone(hb.http_get("https://evil.example/x", 1.0))
            self.assertIsNone(hb.http_get("http://support.apple.com/x", 1.0))
        finally:
            urllib.request.OpenerDirector.open = real

    def test_redirects_stay_on_allowed_hosts(self):
        handler = hb._SameHostsRedirect()
        req = urllib.request.Request("https://support.apple.com/guide/preview/prvw1/mac")
        with self.assertRaises(urllib.error.HTTPError):
            handler.redirect_request(req, io.BytesIO(b""), 302, "Found", {}, "https://evil.example/x")
        with self.assertRaises(urllib.error.HTTPError):
            handler.redirect_request(req, io.BytesIO(b""), 302, "Found", {}, "http://support.apple.com/x")
        new = handler.redirect_request(req, io.BytesIO(b""), 301, "Moved", {}, "/guide/preview/slug-prvw1/mac")
        self.assertEqual(new.full_url, "https://support.apple.com/guide/preview/slug-prvw1/mac")
        self.assertEqual(handler.max_redirections, hb.MAX_REDIRECTS)

    def test_size_cap_and_deadline(self):
        self.assertEqual(hb.read_capped(io.BytesIO(b"x" * 100), cap=100), b"x" * 100)
        self.assertIsNone(hb.read_capped(io.BytesIO(b"x" * 101), cap=100))
        self.assertIsNone(hb.read_capped(io.BytesIO(b"x" * (hb.MAX_BYTES + 1))))
        self.assertIsNone(hb.read_capped(io.BytesIO(b"x"), deadline=time.monotonic() - 1))
        self.assertIsNone(hb.extract_steps(b"<body class='AppleTopic'>" + b"<p>long text</p>" * 10))

    def test_topic_url(self):
        self.assertEqual(hb.topic_url("preview", "prvw43696"), "https://support.apple.com/guide/preview/prvw43696/mac")
        self.assertIsNone(hb.topic_url("../x", "prvw1"))
        self.assertIsNone(hb.topic_url("preview", "a/b"))
        self.assertIsNone(hb.topic_url("", "prvw1"))

    def test_user_agent_is_generic(self):
        self.assertTrue(hb.USER_AGENT.startswith("Mozilla/5.0"))
        self.assertNotIn("@", hb.USER_AGENT)


class Metadata(unittest.TestCase):
    def test_help_cache(self):
        meta = hb.read_book_meta(os.path.join(FIX, "HelpCache.plist"))
        self.assertEqual(meta["com.example.Sketch.help*2.0"],
                         {"bundle": "com.example.Sketch", "title": "Sketch", "product": "sketch", "version": "2.0"})
        self.assertEqual(meta["com.apple.machelp*1.0"]["product"], "mac-help")
        self.assertEqual(hb.read_book_meta("/nonexistent/HelpCache.plist"), {})

    def test_goal_parts(self):
        self.assertEqual(hb.goal_parts("Tidy the Downloads folder: put the pictures into a folder called Images, "
                                       "then compress the Images folder"),
                         ["Tidy the Downloads folder", "put the pictures into a folder called Images",
                          "compress the Images folder"])
        # a one-word clause ("drums") joins the clause before it
        self.assertEqual(hb.goal_parts("Make a short beat at 92 BPM with drums and a bass part"),
                         ["Make a short beat at 92 BPM drums", "a bass part"])
        self.assertEqual(len(hb.goal_parts("compress")), 1)
        self.assertEqual(hb.goal_parts(""), [])


if __name__ == "__main__":
    unittest.main()
