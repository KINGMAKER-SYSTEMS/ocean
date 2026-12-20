"""Read the Mac's own manual.

macOS keeps a search index for the help book of every Apple app (and the macOS
User Guide) in the per-user help cache. This module decodes those indexes,
ranks their topics for free text, and turns a topic into short plain-text
steps: from the step text Apple publishes for the topic on its public support
site when allowed, else from the topic text that is in the local index itself.

Nothing here knows any particular app or task: books are found by scanning the
cache, matched to an app by its bundle id or name, and ranked lexically.

Network: only `steps` (and so `brief`/`lookup`) fetch, only `https://` GETs to
Apple's help hosts, and the request carries only the book's product slug and
the topic id. HELPBOOK.md has the details. Python 3.9 standard library only.
"""

import hashlib
import html
import json
import math
import os
import plistlib
import re
import struct
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from html.parser import HTMLParser
from typing import Any, Callable, Dict, Iterable, List, Optional, Sequence, Set, Tuple

SCHEMA = 1
DEFAULT_INDEX_DIR = "~/Library/Caches/com.apple.helpd/Generated"
SYSTEM_BOOK = "com.apple.machelp"
ALLOWED_HOSTS = ("support.apple.com", "help.apple.com", "cds.apple.com")
MAX_BYTES = 2 * 1024 * 1024
MAX_REDIRECTS = 5
USER_AGENT = ("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 "
              "(KHTML, like Gecko) Version/17.0 Safari/605.1.15")
COMPRESSION_TOOL = "/usr/bin/compression_tool"
INDEX_NAMES = ("en_US.cshelpindex", "en.cshelpindex", "English.cshelpindex")
TEXT_KEEP = 6000          # topic text kept per topic in the decoded index
PAGE_KEEP = 8000          # extracted page text kept in the cache
BRIEF_PROSE = 140         # longest non-step line in a brief
_ID_OK = re.compile(r"^[A-Za-z0-9]{1,64}$")
_SLUG_OK = re.compile(r"^[a-z0-9][a-z0-9-]{0,63}$")

Fetcher = Callable[[str, float], Optional[bytes]]


# ---------------------------------------------------------------- text helpers

_CONTROLS = re.compile(r"[\x00-\x08\x0b-\x1f\x7f-\x9f\u200b-\u200f\u2028-\u202e\u2060-\u2069\ufeff]")
_SPACES = re.compile(r"\s+")


def one_line(s: Any, n: int = 300) -> str:
    """`s` as one bounded line: control and direction characters become spaces,
    runs of white space collapse, and the result is cut to `n` characters."""
    if s is None:
        return ""
    if not isinstance(s, str):
        s = str(s)
    s = _CONTROLS.sub(" ", s.replace("\u00a0", " "))
    s = _SPACES.sub(" ", s).strip()
    if n and len(s) > n:
        s = s[: n - 1].rstrip() + "\u2026"
    return s


def cap_lines(lines: Sequence[str], max_chars: int) -> str:
    """Join `lines` with newlines, stopping at a line boundary within
    `max_chars`. A first line longer than the cap is cut instead."""
    out: List[str] = []
    used = 0
    for ln in lines:
        add = len(ln) + (1 if out else 0)
        if used + add > max_chars:
            if not out and max_chars > 1:
                out.append(one_line(ln, max_chars))
            break
        out.append(ln)
        used += add
    return "\n".join(out)


_FOLD = str.maketrans({"\u2019": "'", "\u2018": "'", "\u201c": '"', "\u201d": '"',
                       "\u2013": "-", "\u2014": "-", "\u00a0": " ", "\u2026": " "})
_WORD = re.compile(r"[^\W_]+")


def words(text: str) -> List[str]:
    s = (text or "").translate(_FOLD).casefold().replace("'s", "").replace("'", "")
    return _WORD.findall(s)


def stem(w: str) -> str:
    """A light suffix stripper; only ever compared with another stem."""
    if len(w) <= 3 or w.isdigit():
        return w
    if w.endswith(("ies", "ied")) and len(w) > 4:
        return w[:-3] + "y"
    for suf in ("ing", "ed"):
        if w.endswith(suf) and len(w) - len(suf) >= 3:
            b = w[: -len(suf)]
            if len(b) >= 4 and b[-1] == b[-2] and b[-1] not in "lsz":
                b = b[:-1]
            return b[:-1] if b.endswith("e") and len(b) > 3 else b
    if (w.endswith("es") and len(w) > 4 and w[-3] in "sxz") or w.endswith(("ches", "shes")):
        return w[:-2]
    if w.endswith("s") and not w.endswith(("ss", "us", "is")) and len(w) > 3:
        w = w[:-1]
    if w.endswith("e") and len(w) > 3:
        w = w[:-1]
    return w


STOP = frozenset("""
a about above after again all also am an and any are as at be been being below between both but by
can could did do does doing done down during each few for from further get got had has have having
he her here hers him his how i if in into is it its itself just let like me more most my myself no
nor not now of off on once one only or other our ours out over own please same she should so some
such than that the their theirs them then there these they this those three through to too two under
until up very via want was we were what when where which while who whom why will with would you your
yours yourself mac macos app apps application using use used called named new way want wants need
needs make sure thing things into onto file's out
""".split())

# A few everyday words for the same computer action or object. General, not
# per app or per task: a query word also finds the others at a lower weight.
SYNONYMS: Tuple[Tuple[str, ...], ...] = (
    ("combine", "merge", "join"),
    ("put", "move"),
    ("tidy", "organize", "organise", "sort"),
    ("picture", "image", "photo"),
    ("compress", "zip", "archive"),
    ("trim", "shorten"),
    ("delete", "remove", "erase"),
    ("leave", "remove", "delete"),
    ("copy", "duplicate"),
    ("bpm", "tempo"),
    ("record", "recording"),
    ("song", "track"),
    ("spreadsheet", "table"),
    ("total", "sum"),
    ("convert", "import", "export"),
    ("turn", "convert"),
    ("graph", "chart"),
    ("find", "search"),
    ("print", "printer"),
    ("password", "passcode"),
    ("screenshot", "screen shot"),
    ("blank", "empty"),
)


def _syn_map() -> Dict[str, Tuple[str, ...]]:
    out: Dict[str, Set[str]] = {}
    for group in SYNONYMS:
        stems = {stem(w) for g in group for w in words(g)}
        for s in stems:
            out.setdefault(s, set()).update(stems - {s})
    return {k: tuple(sorted(v)) for k, v in out.items()}


_SYN = _syn_map()


def terms(text: str, drop: Iterable[str] = ()) -> List[str]:
    """Content stems of `text`, in order, without stop words, digits-only
    tokens and the stems in `drop`."""
    gone = set(drop)
    out: List[str] = []
    for w in words(text):
        if w in STOP or w.isdigit() or len(w) < 2:
            continue
        s = stem(w)
        if s in gone or s in out:
            continue
        out.append(s)
    return out


_PART_SPLIT = re.compile(r"[,;:!?]|\.(?:\s|$)|\band then\b|\bthen\b|\band\b|\balso\b|\bwith\b", re.I)


def goal_parts(goal: str, limit: int = 4) -> List[str]:
    """The clauses of a multi-part goal ("do X, then Y and Z")."""
    parts = [p.strip() for p in _PART_SPLIT.split(goal or "") if p and p.strip()]
    parts = [p for p in parts if terms(p)]
    # A one-word clause ("with drums") is too thin to search alone: it joins
    # the clause before it (or after it, when it comes first).
    out: List[str] = []
    for p in parts:
        if out and len(terms(p)) < 2:
            out[-1] = out[-1] + " " + p
        elif out and len(terms(out[-1])) < 2:
            out[-1] = out[-1] + " " + p
        else:
            out.append(p)
    return out[:limit]


# ---------------------------------------------------------------- index decode
# A .cshelpindex file is lzfse-compressed. Inside is an NSKeyedArchiver plist
# of CSSearchableItems; each item's attribute set is a blob in a small Apple
# binary coding: a header (`de ba 00 01`, u16 0, u32 total length, u32 offset of
# the key table), length-prefixed values, then records of 9 bytes (u8 flag,
# u32 key offset relative to the key table, u32 absolute value offset), then
# the key table of `u16 length, name, NUL` entries. Values: a string is
# `u32 length (with NUL), bytes, NUL`; a UTF-16 string has a `ff fe` mark after
# its length; a string array is `u32 size, u16 count, u32 bytes, count strings`.

_BLOB_MAGIC = b"\xde\xba\x00\x01"
_STRING_KEYS = ("_kMDItemHelpTitle", "kMDItemDisplayName", "kMDItemDescription",
                "_kMDItemHelpSummary", "_kMDItemHelpIdentifier", "_kMDItemHelpPath",
                "kMDItemTextContent", "kMDItemContentType", "kMDItemTitle")
_ARRAY_KEYS = ("kMDItemKeywords", "_kMDItemHelpTags")


def _u32(b: bytes, i: int) -> int:
    if i < 0 or i + 4 > len(b):
        raise ValueError("offset out of range")
    return struct.unpack_from("<I", b, i)[0]


def _u16(b: bytes, i: int) -> int:
    if i < 0 or i + 2 > len(b):
        raise ValueError("offset out of range")
    return struct.unpack_from("<H", b, i)[0]


def _key_table(b: bytes, k: int) -> Dict[int, str]:
    keys: Dict[int, str] = {}
    i = k
    while i + 3 <= len(b):
        n = _u16(b, i)
        if n == 0 or i + 3 + n > len(b) or b[i + 2 + n] != 0:
            break
        name = b[i + 2: i + 2 + n]
        if not re.match(rb"^[A-Za-z_][A-Za-z0-9_:.]*$", name):
            break
        keys[i - k] = name.decode("ascii")
        i += 3 + n
    return keys


def _string_at(b: bytes, v: int, limit: int) -> Optional[str]:
    n = _u32(b, v)
    if n == 0 or v + 4 + n > limit:
        return None
    body = b[v + 4: v + 4 + n]
    if body[:2] == b"\xff\xfe":
        return body[2:].decode("utf-16-le", "replace").rstrip("\x00")
    if body[-1:] == b"\x00" and b"\x00" not in body[:-1]:
        return body[:-1].decode("utf-8", "replace")
    return None


def _array_at(b: bytes, v: int, limit: int) -> Optional[List[str]]:
    size = _u32(b, v)
    if v + 4 + size > limit + 4:
        return None
    count = _u16(b, v + 4)
    i = v + 10
    out: List[str] = []
    for _ in range(min(count, 500)):
        n = _u32(b, i)
        if n == 0 or i + 4 + n > limit:
            return None
        out.append(b[i + 4: i + 4 + n].rstrip(b"\x00").decode("utf-8", "replace"))
        i += 4 + n
    return out


def decode_attributes(blob: bytes) -> Dict[str, Any]:
    """The attributes of one CSSearchableItemAttributeSet blob, by key name.
    Raises ValueError for a blob that is not in the expected coding."""
    b = bytes(blob)
    if len(b) < 32 or not b.startswith(_BLOB_MAGIC):
        raise ValueError("not an attribute blob")
    k = _u32(b, 10)
    if not 16 < k < len(b):
        raise ValueError("bad key table offset")
    keys = _key_table(b, k)
    n = len(keys)
    if not n:
        raise ValueError("empty key table")
    start = None
    for r in range(k - 9 * n, 15, -1):
        try:
            if {_u32(b, r + 9 * j) for j in range(n)} == set(keys):
                start = r
                break
        except ValueError:
            continue
    if start is None:
        raise ValueError("no record table")
    out: Dict[str, Any] = {}
    for j in range(n):
        name = keys[_u32(b, start + 9 * j)]
        v = _u32(b, start + 9 * j + 4)
        if not 0 < v < k:
            continue
        try:
            if name in _ARRAY_KEYS:
                val: Any = _array_at(b, v, k)
            elif name in _STRING_KEYS or not name.endswith("Date"):
                val = _string_at(b, v, k)
            else:
                val = None
        except ValueError:
            val = None
        if val is not None:
            out[name] = val
    return out


def _archive_blobs(archive: Dict[str, Any]) -> List[bytes]:
    objs = archive.get("$objects") or []
    blobs = [o for o in objs if isinstance(o, (bytes, bytearray)) and bytes(o[:4]) == _BLOB_MAGIC]
    return [bytes(x) for x in blobs]


_TOPIC_IN_PATH = re.compile(r"[?&]topic=([A-Za-z0-9]+)|#([A-Za-z0-9]+)$")


def topic_from_attributes(a: Dict[str, Any]) -> Optional[Dict[str, Any]]:
    """One topic record (id, title, summary, keywords, text) or None."""
    title = one_line(a.get("_kMDItemHelpTitle") or a.get("kMDItemDisplayName") or a.get("kMDItemTitle"), 200)
    tid = (a.get("_kMDItemHelpIdentifier") or "").strip()
    path = a.get("_kMDItemHelpPath") or ""
    if not _ID_OK.match(tid):
        m = _TOPIC_IN_PATH.search(path)
        tid = (m.group(1) or m.group(2)) if m else ""
    if not title or not _ID_OK.match(tid):
        return None
    summary = one_line(a.get("_kMDItemHelpSummary") or a.get("kMDItemDescription"), 400)
    kws: List[str] = []
    for kw in a.get("kMDItemKeywords") or []:
        kw = one_line(kw, 60)
        if kw and kw.casefold() not in {x.casefold() for x in kws}:
            kws.append(kw)
    text = one_line(a.get("kMDItemTextContent"), TEXT_KEEP)
    return {"id": tid, "title": title, "summary": summary, "keywords": kws[:40], "text": text}


def decode_index_bytes(raw: bytes, timeout_s: float = 30.0) -> List[Dict[str, Any]]:
    """Topics of one help index file's bytes (lzfse-compressed or a plain
    binary plist). Raises ValueError when the bytes are not an index."""
    data = raw
    if not data.startswith(b"bplist"):
        if not data[:4] in (b"bvx2", b"bvx1", b"bvxn", b"bvx-"):
            raise ValueError("not an lzfse stream or plist")
        if not os.path.exists(COMPRESSION_TOOL):
            raise ValueError("compression_tool missing")
        try:
            done = subprocess.run([COMPRESSION_TOOL, "-decode", "-a", "lzfse"], input=data,
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                  timeout=timeout_s, check=True)
        except (OSError, subprocess.SubprocessError) as e:
            raise ValueError("decode failed: %s" % type(e).__name__)
        data = done.stdout
    try:
        archive = plistlib.loads(data)
    except Exception as e:  # plistlib raises several types on garbage
        raise ValueError("not a plist: %s" % type(e).__name__)
    if not isinstance(archive, dict):
        raise ValueError("not an archive")
    topics: List[Dict[str, Any]] = []
    seen: Set[str] = set()
    for blob in _archive_blobs(archive):
        try:
            t = topic_from_attributes(decode_attributes(blob))
        except ValueError:
            continue
        if t and t["id"] not in seen:
            seen.add(t["id"])
            topics.append(t)
    return topics


# ---------------------------------------------------------------- book metadata

def _resolve(objs: List[Any], x: Any, depth: int = 0) -> Any:
    if depth > 12:
        return None
    if isinstance(x, plistlib.UID):
        x = objs[x.data] if 0 <= x.data < len(objs) else None
    if isinstance(x, dict):
        if "NS.keys" in x and "NS.objects" in x:
            return {_resolve(objs, k, depth + 1): _resolve(objs, v, depth + 1)
                    for k, v in zip(x["NS.keys"], x["NS.objects"])}
        if "NS.objects" in x:
            return [_resolve(objs, v, depth + 1) for v in x["NS.objects"]]
        if "NS.string" in x:
            return x["NS.string"]
        if "NS.relative" in x:
            return _resolve(objs, x["NS.relative"], depth + 1)
        return {k: _resolve(objs, v, depth + 1) for k, v in x.items() if k != "$class"}
    if x == "$null":
        return None
    return x


def read_book_meta(path: str) -> Dict[str, Dict[str, str]]:
    """Help id (with version) -> {bundle, title, product, version} from the
    help daemon's HelpCache.plist. Empty when missing or unreadable."""
    out: Dict[str, Dict[str, str]] = {}
    try:
        with open(path, "rb") as f:
            archive = plistlib.load(f)
        objs = archive["$objects"]
        root = _resolve(objs, archive["$top"]["root"])
    except Exception:
        return out

    def walk(d: Any, depth: int = 0) -> None:
        if depth > 6 or not isinstance(d, dict):
            return
        bid = d.get("HPDBookIdentifier")
        if isinstance(bid, str):
            out[bid] = {k: str(d.get(src) or "") for k, src in (
                ("bundle", "HPDAppBundleID"), ("title", "HPDBookTitle"),
                ("product", "HPDProductName"), ("version", "HPDAppVersion"))}
            return
        for v in d.values():
            walk(v, depth + 1)

    walk(root)
    return out


def _version_key(v: str) -> Tuple[int, ...]:
    return tuple(int(x) for x in re.findall(r"\d+", v or "")[:6]) or (0,)


def _squash(s: str) -> str:
    return re.sub(r"[^a-z0-9]", "", (s or "").translate(_FOLD).casefold())


# ---------------------------------------------------------------- HTML -> steps

_VOID = frozenset("area base br col embed hr img input link meta param source track wbr".split())
_SKIP_TAGS = frozenset("script style svg noscript button form iframe template video audio "
                       "select textarea nav header footer canvas object".split())
_SKIP_CLASSES = ("LinkUniversal", "helpful", "feedback", "toc", "breadcrumb", "Video",
                 "LegalNotice", "legal", "globalfooter", "globalnav")
_BLOCK = frozenset("p div h1 h2 h3 h4 h5 h6 tr table section article blockquote dd dt pre caption figcaption".split())
_NOTE_PREFIX = re.compile(r"^(Tip|Note|Important|Warning|Caution)\s*:", re.I)


class _TopicHTML(HTMLParser):
    """Plain lines from a topic's body: list items become `- ` lines (nested
    ones indented), table cells are joined with ` | `, everything that is not
    the topic's own text is skipped."""

    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.lines: List[str] = []
        self._buf: List[str] = []
        self._prefix = ""
        self._stack: List[Tuple[str, bool]] = []
        self._lists = 0

    @property
    def _skip(self) -> bool:
        return bool(self._stack) and self._stack[-1][1]

    def _flush(self) -> None:
        text = one_line("".join(self._buf), 0)
        self._buf = []
        if text:
            self.lines.append(self._prefix + text)
            self._prefix = ""

    def _newline(self, prefix: Optional[str] = None) -> None:
        self._flush()
        if prefix is not None:
            self._prefix = prefix

    def handle_starttag(self, tag: str, attrs: List[Tuple[str, Optional[str]]]) -> None:
        a = {k: (v or "") for k, v in attrs}
        if tag in _VOID:
            if tag == "br" and not self._skip:
                self._newline()
            return
        cls = a.get("class", "") + " " + a.get("id", "")
        skip = self._skip or tag in _SKIP_TAGS
        if not skip and any(c.casefold() in cls.casefold() for c in _SKIP_CLASSES):
            skip = True
        if not skip and tag == "a" and a.get("href", "").startswith("x-help-action:"):
            skip = True
        if not skip and a.get("aria-hidden") == "true" and tag != "div":
            skip = True
        self._stack.append((tag, skip))
        if skip:
            return
        if tag in ("ul", "ol"):
            self._newline()
            self._lists += 1
        elif tag == "li":
            self._newline("  " * max(0, self._lists - 1) + "- ")
        elif tag in ("td", "th"):
            if "".join(self._buf).strip():
                self._buf.append(" | ")
        elif tag in _BLOCK:
            keep = self._prefix if not "".join(self._buf).strip() else None
            self._newline(keep)

    def handle_endtag(self, tag: str) -> None:
        if tag in _VOID:
            return
        idx = None
        for i in range(len(self._stack) - 1, -1, -1):
            if self._stack[i][0] == tag:
                idx = i
                break
        if idx is None:
            return
        was_skipped = self._stack[idx][1]
        del self._stack[idx:]
        if was_skipped:
            return
        if tag in ("ul", "ol"):
            self._newline()
            self._lists = max(0, self._lists - 1)
        elif tag == "li" or tag in _BLOCK:
            self._newline()
        elif tag in ("strong", "b", "em") and "".join(self._buf).rstrip().endswith(":"):
            self._buf.append(" ")

    def handle_data(self, data: str) -> None:
        if not self._skip:
            self._buf.append(data)

    def close(self) -> None:
        super().close()
        self._flush()


_TOPIC_BODY = re.compile(r"<body\b[^>]*\bclass=[\"'][^\"']*\bAppleTopic\b[^>]*>", re.I)
_BODY_END = re.compile(r"</body>|id=[\"']aside-hidden-content|id=[\"']helpful", re.I)


def _topic_region(page: str, title: str = "", topic_id: str = "") -> Optional[str]:
    # The page itself and the embedded topic both open a body with class
    # AppleTopic (sometimes both with the topic id); the topic's is the last.
    found = list(_TOPIC_BODY.finditer(page))
    own = [m for m in found if topic_id and re.search(r"\bid=[\"']%s[\"']" % re.escape(topic_id),
                                                      m.group(0), re.I)]
    m = (own or found)[-1] if (own or found) else None
    if m:
        e = _BODY_END.search(page, m.end())
        return page[m.end(): e.start() if e else len(page)]
    end_m = re.search(r"id=[\"']helpful", page)
    end = page.rfind("<", 0, end_m.start()) if end_m else len(page)
    end = end if end >= 0 else len(page)
    h1 = [x.start() for x in re.finditer(r"<h1\b", page[:end], re.I)]
    if h1:
        return page[h1[-1]: end]
    if title:
        for cand in (html.escape(title, quote=False), title):
            i = page.rfind(cand, 0, end)
            if i >= 0:
                return page[i: end]
    return None


def extract_steps(page: Any, title: str = "", topic_id: str = "") -> Optional[str]:
    """The topic's own text from a support page as plain lines: title, intro,
    `- ` steps with menu paths as written, short tips; the table of contents,
    version picker, "See also", feedback and legal text dropped. None when the
    page has no recognisable topic body."""
    try:
        if isinstance(page, (bytes, bytearray)):
            page = bytes(page[:MAX_BYTES]).decode("utf-8", "replace")
        if not isinstance(page, str) or "<" not in page:
            return None
        region = _topic_region(page[:MAX_BYTES], title, topic_id)
        if not region:
            return None
        p = _TopicHTML()
        p.feed(region)
        p.close()
        lines: List[str] = []
        for ln in p.lines:
            ln = ln.rstrip()
            body = ln.lstrip(" -")
            if not body or body.casefold() in ("see also", "helpful?"):
                continue
            n = 200 if _NOTE_PREFIX.match(body) else 400
            ln = one_line(ln, n) if not ln.startswith(" ") else "  " + one_line(ln, n)
            if lines and lines[-1] == ln:
                continue
            lines.append(ln)
        if not lines or not any(len(x) > 20 for x in lines):
            return None
        return cap_lines(lines, PAGE_KEEP)
    except Exception:
        return None


def brief_lines(lines: Sequence[str]) -> List[str]:
    """The lines of a topic worth a planner's budget: the intro, headings,
    steps, and tips or warnings cut short; other prose is dropped."""
    out: List[str] = []
    for i, x in enumerate(lines):
        body = x.strip()
        if body.startswith("- "):
            out.append(x if len(x) <= 260 else one_line(x, 260))
        elif i == 0 or _NOTE_PREFIX.match(body):
            out.append(one_line(x, BRIEF_PROSE))
        elif len(body) <= 60 and not body.endswith((".", ":")):
            out.append(body)                     # a section heading
    return out


_SENTENCE = re.compile(r"(?<=[.!?])\s+(?=[A-Z\"'(])")


# A sentence that tells the reader to do something. The topic text in the
# index opens with the summary, a run of search keywords, the title again and
# an introduction; the steps come after, and they are what the planner needs.
_STEPISH = re.compile(r"(?i)(\bchoose\b|\bclick|\bpress\b|\bdrag\b|\bselect\b|\benter\b|\btype\b|\bdouble-click"
                      r"|\bcontrol-click|\bhold\b|\btap\b|\bset\b|\bturn (on|off)\b| > |^(open|add|move|copy|rename|delete|remove)\b)")
_BOILERPLATE = re.compile(r"(?i)^(go to the .{1,60} app on your mac|do (one|any) of the following)[.:]?$")


def steps_from_index_text(title: str, summary: str, text: str) -> Optional[str]:
    """Plain lines from the topic text that is stored in the local index: it
    is the topic body flattened to one run, so each sentence becomes a line.
    The sentences that say what to do come first in the output's budget:
    when the topic has some, only those are kept, in their own order."""
    body = one_line(text, 0)
    if not body:
        return None
    title1 = one_line(title, 0)
    at = body.find(title1) if title1 else -1
    if 0 <= at < 2000:
        body = body[at + len(title1):].strip()      # past the summary and the keyword run
    else:
        for lead in (summary, title):
            lead = one_line(lead, 0)
            if lead and body.startswith(lead):
                body = body[len(lead):].strip()
    cut = body.rfind(" See also ")
    if cut > 0:
        body = body[:cut]
    sentences = [one_line(x, 400) for x in _SENTENCE.split(body) if x.strip()]
    sentences = [x for x in sentences if x and x != summary and x != title and not _BOILERPLATE.match(x)]
    if not sentences:
        return None
    doing = [x for x in sentences if _STEPISH.search(x)]
    lines = [title]
    if len(doing) >= 2:
        sentences = doing
    elif summary:
        lines.append(summary)
    lines.extend("- " + x for x in sentences)
    return cap_lines(lines, PAGE_KEEP)


# ---------------------------------------------------------------- network

def allowed_url(url: str) -> bool:
    """True for an https URL on one of Apple's help hosts, default port, no
    user info."""
    try:
        u = urllib.parse.urlsplit(url)
    except ValueError:
        return False
    if u.scheme != "https" or u.username or u.password or "@" in u.netloc:
        return False
    try:
        if u.port not in (None, 443):
            return False
    except ValueError:
        return False
    return (u.hostname or "").casefold() in ALLOWED_HOSTS


class _SameHostsRedirect(urllib.request.HTTPRedirectHandler):
    max_redirections = MAX_REDIRECTS

    def redirect_request(self, req, fp, code, msg, headers, newurl):  # type: ignore[override]
        newurl = urllib.parse.urljoin(req.full_url, newurl)
        if not allowed_url(newurl):
            raise urllib.error.HTTPError(newurl, code, "redirect off the allowed hosts", headers, fp)
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def read_capped(stream: Any, cap: int = MAX_BYTES, deadline: Optional[float] = None,
                chunk: int = 65536) -> Optional[bytes]:
    """Read `stream` whole, or None when it passes `cap` bytes or `deadline`."""
    parts: List[bytes] = []
    total = 0
    while True:
        if deadline is not None and time.monotonic() > deadline:
            return None
        data = stream.read(chunk)
        if not data:
            break
        total += len(data)
        if total > cap:
            return None
        parts.append(data)
    return b"".join(parts)


def http_get(url: str, timeout_s: float) -> Optional[bytes]:
    """GET `url` if it is allowed: a generic User-Agent, no cookies, redirects
    only within the allowed hosts, at most MAX_BYTES within `timeout_s`."""
    if not allowed_url(url):
        return None
    deadline = time.monotonic() + max(0.1, timeout_s)
    opener = urllib.request.build_opener(_SameHostsRedirect())
    req = urllib.request.Request(url, headers={
        "User-Agent": USER_AGENT, "Accept": "text/html", "Accept-Language": "en-US,en;q=0.8"})
    try:
        with opener.open(req, timeout=max(0.1, timeout_s)) as resp:
            if getattr(resp, "status", 200) != 200 or not allowed_url(resp.geturl()):
                return None
            length = resp.headers.get("Content-Length")
            if length and length.isdigit() and int(length) > MAX_BYTES:
                return None
            return read_capped(resp, MAX_BYTES, deadline)
    except Exception:
        return None


def topic_url(product: str, topic_id: str) -> Optional[str]:
    if not _SLUG_OK.match(product or "") or not _ID_OK.match(topic_id or ""):
        return None
    return "https://support.apple.com/guide/%s/%s/mac" % (product, topic_id)


# ---------------------------------------------------------------- the books

class Topic(object):
    """One help topic: `book` is the help id, `app` the app it documents."""

    __slots__ = ("book", "app", "id", "title", "summary", "keywords", "score")

    def __init__(self, book: str, app: str, id: str, title: str, summary: str = "",
                 keywords: Optional[List[str]] = None, score: float = 0.0) -> None:
        self.book = book
        self.app = app
        self.id = id
        self.title = title
        self.summary = summary
        self.keywords = list(keywords or [])
        self.score = float(score)

    def to_dict(self) -> Dict[str, Any]:
        return {k: getattr(self, k) for k in self.__slots__}

    def __repr__(self) -> str:
        return "Topic(%r, %r, %r, score=%.3f)" % (self.book, self.id, self.title, self.score)


class _Book(object):
    """A decoded index with its term tables."""

    def __init__(self, bid: str, app: str, product: str, topics: List[Dict[str, Any]]) -> None:
        self.id = bid
        self.app = app
        self.product = product
        self.topics = topics
        self.by_id = {t["id"]: t for t in topics}
        self.fields: List[Tuple[Set[str], Set[str], Set[str], Set[str]]] = []
        self.leads: List[str] = []
        df: Dict[str, int] = {}
        for t in topics:
            tl = terms(t["title"])
            self.leads.append(tl[0] if tl else "")
            ti = set(tl)
            kw = set(terms(" ".join(t.get("keywords") or [])))
            su = set(terms(t.get("summary") or ""))
            tx = set(terms((t.get("text") or "")[:2500]))
            self.fields.append((ti, kw, su, tx))
            for s in ti | kw | su | tx:
                df[s] = df.get(s, 0) + 1
        n = max(1, len(topics))
        self.idf = {s: math.log(1.0 + n / c) for s, c in df.items()}
        self.idf_unknown = math.log(1.0 + n)
        self.mean_w = (sum(math.sqrt(v) for v in self.idf.values()) / len(self.idf)) if self.idf else 1.0

    @property
    def name(self) -> str:
        return "%s User Guide" % self.app


_FIELD_W = (1.0, 0.7, 0.55, 0.25)  # title, keywords, summary, text
_SYN_W = 0.7
FLOOR = 0.42
LEAD_BONUS = 0.12
NORM_TERMS = 3
SYSTEM_WEIGHT = 0.75   # the macOS guide, when the app has its own book
TROUBLE_PENALTY = 0.1
_TROUBLE = re.compile(r"^(If|Why)\b", re.I)   # Apple's troubleshooting topics


def _knows(vocab: Any, q: str) -> bool:
    return q in vocab or any(s in vocab for s in _SYN.get(q, ()))


def _rank_book(book: _Book, qterms: List[str], known: Optional[Set[str]] = None) -> List[Tuple[float, int]]:
    """(score, topic index) pairs, best first. A score is the idf-weighted
    share of the query found, each word counted by its best field. Words that
    no searched book uses (`known` is their joint vocabulary; file names,
    people) say nothing about which topic helps and do not count; a word only
    another book uses counts against this one at an average weight."""
    known = book.idf.keys() if known is None else known
    qterms = [q for q in qterms if _knows(book.idf, q) or _knows(known, q)]
    if not any(_knows(book.idf, q) for q in qterms):
        return []
    weights = [math.sqrt(book.idf[q]) if q in book.idf else
               (book.mean_w if not _knows(book.idf, q) else math.sqrt(book.idf_unknown))
               for q in qterms]
    # Normalised by the query's strongest few words, so a long clause is not
    # punished for incidental words that no single topic covers.
    total = sum(sorted(weights, reverse=True)[:NORM_TERMS]) or 1.0
    out: List[Tuple[float, int]] = []
    for i, f in enumerate(book.fields):
        got = 0.0
        strong = 0
        for q, w in zip(qterms, weights):
            best = 0.0
            for cand, cw in ((q, 1.0),) + tuple((s, _SYN_W) for s in _SYN.get(q, ())):
                for fw, field in zip(_FIELD_W, f):
                    if cand in field:
                        best = max(best, fw * cw)
                        break
            if best >= _FIELD_W[2] * _SYN_W:
                strong += 1
            got += w * best
        if not strong:
            continue
        score = got / total
        title = book.topics[i]["title"]
        lead = book.leads[i]
        if lead and (lead == qterms[0] or lead in _SYN.get(qterms[0], ())):
            score += LEAD_BONUS     # help titles start with their action verb
        if f[0]:
            score += 0.05 * len(f[0] & set(qterms)) / len(f[0])
        if _TROUBLE.match(title):
            score -= TROUBLE_PENALTY
        out.append((score, i))
    out.sort(key=lambda x: (-x[0], len(book.topics[x[1]]["title"])))
    return out


class HelpBooks(object):
    """The help books on this Mac, searchable offline, with topic steps
    fetched from Apple's support site on demand and cached."""

    def __init__(self, cache_dir: str, fetch: bool = True, index_dir: Optional[str] = None,
                 timeout_s: float = 4.0, fetcher: Optional[Fetcher] = None) -> None:
        self.cache_dir = os.path.expanduser(cache_dir)
        self.fetch = bool(fetch)
        self.index_dir = os.path.expanduser(index_dir or DEFAULT_INDEX_DIR)
        self.timeout_s = float(timeout_s)
        self.fetcher: Fetcher = fetcher or http_get
        self._lock = threading.RLock()
        self._dirs: Optional[Dict[str, Tuple[str, str]]] = None  # base id -> (dir name, index path)
        self._meta: Dict[str, Dict[str, str]] = {}
        self._loaded: Dict[str, Optional[_Book]] = {}
        self._missing: Set[Tuple[str, str]] = set()
        self.fetches = 0

    # ---- discovery

    def _scan(self) -> Dict[str, Tuple[str, str]]:
        with self._lock:
            if self._dirs is not None:
                return self._dirs
            found: Dict[str, Tuple[str, str]] = {}
            try:
                names = sorted(os.listdir(self.index_dir))
            except OSError:
                names = []
            for name in names:
                d = os.path.join(self.index_dir, name)
                path = None
                for leaf in INDEX_NAMES + ("en_US.json",):
                    if os.path.isfile(os.path.join(d, leaf)):
                        path = os.path.join(d, leaf)
                        break
                if not path:
                    continue
                base, _, ver = name.partition("*")
                old = found.get(base)
                if old is None or _version_key(ver) > _version_key(old[0].partition("*")[2]):
                    found[base] = (name, path)
            self._meta = read_book_meta(os.path.join(os.path.dirname(self.index_dir.rstrip("/")),
                                                     "HelpCache.plist"))
            self._dirs = found
            return found

    def books(self) -> List[str]:
        """Help ids (without version) that have an index on this Mac."""
        try:
            return sorted(self._scan())
        except Exception:
            return []

    def _meta_for(self, base: str) -> Dict[str, str]:
        d = self._scan().get(base)
        return self._meta.get(d[0], {}) if d else {}

    def _app_name(self, base: str) -> str:
        m = self._meta_for(base)
        if m.get("title"):
            return m["title"]
        if base == SYSTEM_BOOK:
            return "macOS"
        stemname = re.sub(r"(\.remote)?\.help$", "", base)
        tail = stemname.rsplit(".", 1)[-1] if base.startswith("com.") else stemname
        return " ".join(w[:1].upper() + w[1:] for w in re.split(r"[-_]", tail) if w)

    def _product(self, base: str) -> str:
        m = self._meta_for(base)
        prod = m.get("product") or ("" if "." in base else base)
        return prod if _SLUG_OK.match(prod or "") else ""

    def book_for(self, bundle_id: Optional[str] = None, app_name: Optional[str] = None) -> Optional[str]:
        """The help book of an app, from its bundle id or its name: the book the
        help cache lists for the bundle, a book named `<bundle>.help` or
        `<bundle>.*.help`, or one whose title, product slug or id names the app."""
        try:
            return self._book_for(bundle_id, app_name)
        except Exception:
            return None

    def _book_for(self, bundle_id: Optional[str], app_name: Optional[str]) -> Optional[str]:
        dirs = self._scan()
        if not dirs:
            return None

        def prefer(cands: List[str]) -> Optional[str]:
            if not cands:
                return None
            return sorted(cands, key=lambda b: (not self._meta_for(b).get("bundle"),
                                                b.startswith("com.") is False, b))[0]

        if bundle_id:
            bl = bundle_id.strip().casefold()
            hits = [b for b in dirs if self._meta_for(b).get("bundle", "").casefold() == bl]
            hits += [b for b in dirs if b.casefold() == bl + ".help"
                     or (b.casefold().startswith(bl + ".") and b.casefold().endswith(".help"))]
            got = prefer(sorted(set(hits)))
            if got:
                return got
        if app_name:
            name = re.sub(r"\.app$", "", app_name.strip(), flags=re.I)
            name = re.sub(r"\s+for\s+mac$", "", name, flags=re.I)
            q = _squash(name)
            if not q:
                return None
            exact: List[str] = []
            near: List[str] = []
            for b in dirs:
                m = self._meta_for(b)
                tail = re.sub(r"(\.remote)?\.help$", "", b).rsplit(".", 1)[-1] if b.startswith("com.") else b
                cands = {_squash(m.get("title", "")), _squash(m.get("product", "")), _squash(tail)}
                cands.discard("")
                if q in cands:
                    exact.append(b)
                elif len(q) >= 4 and any((c.startswith(q) and len(c) - len(q) <= 2) or
                                         (q.startswith(c) and len(q) - len(c) <= 2 and len(c) >= 4)
                                         for c in cands):
                    near.append(b)
            return prefer(exact) or prefer(near)
        return None

    # ---- loading

    def _cache_path(self, *parts: str) -> str:
        return os.path.join(self.cache_dir, *parts)

    def _write_atomic(self, path: str, text: str) -> None:
        try:
            os.makedirs(os.path.dirname(path), exist_ok=True)
            fd, tmp = tempfile.mkstemp(dir=os.path.dirname(path), prefix=".tmp-")
            try:
                with os.fdopen(fd, "w", encoding="utf-8") as f:
                    f.write(text)
                os.replace(tmp, path)
            finally:
                if os.path.exists(tmp):
                    os.unlink(tmp)
        except OSError:
            pass

    def _load(self, base: str) -> Optional[_Book]:
        with self._lock:
            if base in self._loaded:
                return self._loaded[base]
            book = None
            try:
                book = self._load_uncached(base)
            except Exception:
                book = None
            self._loaded[base] = book
            return book

    def _load_uncached(self, base: str) -> Optional[_Book]:
        d = self._scan().get(base)
        if not d:
            return None
        name, path = d
        st = os.stat(path)
        topics: Optional[List[Dict[str, Any]]] = None
        if path.endswith(".json"):
            with open(path, "r", encoding="utf-8") as f:
                data = json.load(f)
            topics = data.get("topics") if isinstance(data, dict) else data
        else:
            key = hashlib.sha1(name.encode("utf-8")).hexdigest()[:16]
            cpath = self._cache_path("index", "%s.json" % key)
            stamp = {"schema": SCHEMA, "book": name, "size": st.st_size, "mtime": st.st_mtime_ns}
            try:
                with open(cpath, "r", encoding="utf-8") as f:
                    cached = json.load(f)
                if all(cached.get(k) == v for k, v in stamp.items()):
                    topics = cached.get("topics")
            except (OSError, ValueError):
                topics = None
            if topics is None:
                with open(path, "rb") as f:
                    raw = f.read(64 * 1024 * 1024)
                topics = decode_index_bytes(raw)
                self._write_atomic(cpath, json.dumps(dict(stamp, topics=topics), ensure_ascii=False))
        clean = []
        for t in topics or []:
            if isinstance(t, dict) and _ID_OK.match(str(t.get("id", ""))) and t.get("title"):
                clean.append({"id": str(t["id"]), "title": one_line(t["title"], 200),
                              "summary": one_line(t.get("summary"), 400),
                              "keywords": [one_line(k, 60) for k in (t.get("keywords") or [])][:40],
                              "text": one_line(t.get("text"), TEXT_KEEP)})
        return _Book(base, self._app_name(base), self._product(base), clean)

    # ---- search

    def search(self, query: str, bundle_id: Optional[str] = None, app_name: Optional[str] = None,
               k: int = 5, system: bool = True) -> List[Topic]:
        """Topics for `query` from the app's book (and the macOS User Guide
        when `system`), best first; [] when nothing clears the floor. Local
        only. A multi-part goal gets the best topic of each part first."""
        try:
            return self._search(query, bundle_id, app_name, k, system)
        except Exception:
            return []

    def _search(self, query: str, bundle_id: Optional[str], app_name: Optional[str],
                k: int, system: bool) -> List[Topic]:
        query = one_line(query, 600)
        if not query or k <= 0:
            return []
        app_book = self.book_for(bundle_id, app_name) if (bundle_id or app_name) else None
        books: List[Tuple[_Book, float]] = []
        if app_book:
            b = self._load(app_book)
            if b and b.topics:
                books.append((b, 1.0))
        if system and app_book != SYSTEM_BOOK and SYSTEM_BOOK in self._scan():
            b = self._load(SYSTEM_BOOK)
            if b and b.topics:
                books.append((b, SYSTEM_WEIGHT if app_book else 1.0))
        if not books:
            return []
        drop: Set[str] = set()
        for nm in (app_name, books[0][0].app if app_book else None):
            drop.update(terms(nm or ""))

        known: Set[str] = set()
        for b, _ in books:
            known.update(b.idf)

        def ranked(text: str) -> List[Tuple[float, _Book, int]]:
            q = terms(text, drop)
            res: List[Tuple[float, _Book, int]] = []
            for b, mult in books:
                for score, i in _rank_book(b, q, known)[: max(k, 5)]:
                    if score * mult >= FLOOR:
                        res.append((score * mult, b, i))
            # The app's own book answers first when it has anything relevant;
            # the macOS guide follows (and leads when the app has nothing).
            res.sort(key=lambda x: (x[1].id != app_book, -x[0]))
            return res

        parts = goal_parts(query)
        lists = [ranked(p) for p in parts] if len(parts) > 1 else []
        whole = ranked(query)
        picked: List[Tuple[float, _Book, int]] = []
        seen: Set[Tuple[str, str]] = set()

        def take(item: Tuple[float, _Book, int]) -> None:
            key = (item[1].id, item[1].topics[item[2]]["id"])
            title_key = (item[1].product or item[1].id, item[1].topics[item[2]]["title"].casefold())
            if key in seen or title_key in seen:
                return
            seen.add(key)
            seen.add(title_key)
            picked.append(item)

        # The best topic of each part; the strongest k of them, in goal order.
        heads = [(n, lst[0]) for n, lst in enumerate(lists) if lst]
        heads = sorted(sorted(heads, key=lambda x: -x[1][0])[:k], key=lambda x: x[0])
        for _, item in heads:
            take(item)
        depth = 1
        while len(picked) < k and any(len(lst) > depth for lst in lists):
            for lst in lists:
                if len(lst) > depth:
                    take(lst[depth])
            depth += 1
        for item in whole:
            take(item)
        firsts = picked[: len(heads)]
        rest = sorted(picked[len(heads):], key=lambda x: -x[0])
        out: List[Topic] = []
        for score, b, i in (firsts + rest)[:k]:
            t = b.topics[i]
            out.append(Topic(b.id, b.app, t["id"], t["title"], t["summary"], t["keywords"], round(score, 4)))
        return out

    # ---- steps

    def _page_path(self, product: str, tid: str) -> str:
        return self._cache_path("pages", product, "%s.txt" % tid)

    def steps(self, topic: Topic, max_chars: int = 1500) -> Optional[str]:
        """The topic's text as plain lines within `max_chars`: from the cache,
        else fetched from Apple (when `fetch`), else from the local index text.
        None when none of these has it. Never raises."""
        try:
            return self._steps(topic, max_chars)
        except Exception:
            return None

    def _steps(self, topic: Topic, max_chars: int) -> Optional[str]:
        if not isinstance(topic, Topic) or not _ID_OK.match(topic.id or "") or max_chars <= 0:
            return None
        book = self._load(topic.book) if topic.book in self._scan() else None
        product = book.product if book else ""
        text: Optional[str] = None
        if product:
            path = self._page_path(product, topic.id)
            try:
                with open(path, "r", encoding="utf-8") as f:
                    text = f.read(PAGE_KEEP * 4)
            except OSError:
                text = None
            if text is None and self.fetch:
                with self._lock:
                    tried = (product, topic.id) in self._missing
                if not tried:
                    url = topic_url(product, topic.id)
                    raw = None
                    if url and allowed_url(url):
                        with self._lock:
                            self.fetches += 1
                        try:
                            raw = self.fetcher(url, self.timeout_s)
                        except Exception:
                            raw = None
                    text = extract_steps(raw, topic.title, topic.id) if raw else None
                    if text:
                        self._write_atomic(path, text)
                    else:
                        with self._lock:
                            self._missing.add((product, topic.id))
        if text is None and book is not None:
            t = book.by_id.get(topic.id)
            if t:
                text = steps_from_index_text(t["title"], t["summary"], t.get("text", ""))
        if not text:
            return None
        lines = [one_line(x, 400) if not x.startswith("  ") else "  " + one_line(x, 400)
                 for x in text.splitlines()]
        return cap_lines([x for x in lines if x.strip()], max_chars) or None

    # ---- planner-facing

    def brief(self, goal: str, bundle_id: Optional[str] = None, app_name: Optional[str] = None,
              max_chars: int = 1400, k: int = 2) -> Optional[str]:
        """A block for the planner: up to `k` relevant topics with their steps,
        each headed by title and book, within `max_chars`; None when nothing
        relevant clears the floor. May fetch (off the hot path)."""
        try:
            topics = self.search(goal, bundle_id, app_name, k=max(1, k))
            if not topics:
                return None
            head = "Apple's help for this (hints only; trust the screen):"
            room = max_chars - len(head) - 1
            if room < 80:
                return None
            blocks: List[str] = []
            left = room
            for j, t in enumerate(topics):
                rest = len(topics) - j
                # The best topic gets the larger share; unused room carries on.
                per = left if rest == 1 else int(left * (0.6 if j == 0 else 1.0 / rest))
                label = "## %s (%s)" % (t.title, self._book_name(t.book))
                body = self.steps(t, PAGE_KEEP) or t.summary
                lines = body.splitlines()
                if lines and lines[0].strip() == t.title:
                    lines = lines[1:]
                block = cap_lines([one_line(label, 200)] + brief_lines(lines), max(0, per - 1))
                if block:
                    blocks.append(block)
                    left -= len(block) + 1
            return cap_lines([head] + "\n".join(blocks).splitlines(), max_chars) or None
        except Exception:
            return None

    def _book_name(self, base: str) -> str:
        b = self._loaded.get(base)
        return b.name if b else "%s User Guide" % self._app_name(base)

    def lookup(self, query: str, bundle_id: Optional[str] = None, app_name: Optional[str] = None,
               max_chars: int = 1800) -> str:
        """The answer to the planner's own help question: the best topic's
        steps and the titles of the next few, or one line saying nothing
        matched. Never raises."""
        try:
            q = one_line(query, 120)
            topics = self.search(q, bundle_id, app_name, k=4)
            if not topics:
                return 'help: no Apple help topic matched "%s".' % one_line(q, 80)
            best = topics[0]
            more = ""
            if len(topics) > 1:
                more = one_line("Other topics: " + "; ".join(
                    "%s (%s)" % (t.title, self._book_name(t.book)) for t in topics[1:]), 400)
            head = "help (%s): %s" % (self._book_name(best.book), best.title)
            room = max_chars - len(head) - len(more) - 2
            body = self.steps(best, max(60, room)) or best.summary
            lines = body.splitlines()
            if lines and lines[0].strip() == best.title:
                lines = lines[1:]
            out = [one_line(head, 300)] + lines + ([more] if more else [])
            return cap_lines(out, max_chars)
        except Exception:
            return "help: lookup failed."
