"""Find files on this Mac by name or by what they say.

Finder's search and the search panel answer from the Spotlight index. Where
that index is off or stale they find nothing by content, and a planner that
trusts them concludes the files are not there. This module is the same
question answered from the disk: it reads file names and the text of plain
documents under the folders it is given, and says what it could not read
rather than calling it a miss. Read-only, local, Python standard library only;
PDFs are read by the PDF reader macOS has (pdf_pages), page by page.
Nothing here leaves the process but the answer the planner is shown."""

import json
import os
import re
import subprocess
import time
import zipfile
from typing import Dict, Iterable, List, Optional, Tuple

from .places import SKIP_DIRS

TEXT_EXT = frozenset("""txt text md markdown csv tsv json log html htm xml yaml yml ini cfg conf toml
    py js ts c h cpp java rb go rs swift sh sql tex srt vtt strings plist rtf docx""".split())
# kinds a person would call a document that cannot be read here as text
OPAQUE_EXT = frozenset("pdf pages numbers key doc xls xlsx ppt pptx odt epub".split())
_BUNDLES = (".app", ".photoslibrary", ".xcodeproj", ".rtfd", ".bundle", ".framework")
_FOLD = str.maketrans({"\u2018": "'", "\u2019": "'", "\u201c": '"', "\u201d": '"', "\u00a0": " ", "\u202f": " "})

_RTF_SKIP = re.compile(r"\{\\(?:fonttbl|colortbl|stylesheet|info|\*\\[a-z]+)[^{}]*(?:\{[^{}]*\}[^{}]*)*\}", re.S)
_RTF_HEX = re.compile(r"\\'([0-9a-fA-F]{2})")
_RTF_UNI = re.compile(r"\\u(-?\d+)\??")
_RTF_WORD = re.compile(r"\\([a-zA-Z]+)(-?\d+)? ?")
_XML_TAG = re.compile(r"<[^>]+>")


def fold(s: str) -> str:
    """Lower case, straight quotes, one space between words: what two spellings of one phrase share."""
    return re.sub(r"\s+", " ", (s or "").translate(_FOLD)).strip().lower()


def rtf_text(raw: str) -> str:
    s = _RTF_SKIP.sub("", raw)
    s = _RTF_HEX.sub(lambda m: bytes([int(m.group(1), 16)]).decode("cp1252", "ignore"), s)
    s = _RTF_UNI.sub(lambda m: chr(int(m.group(1)) % 65536), s)
    s = _RTF_WORD.sub(lambda m: "\n" if m.group(1) in ("par", "line", "row", "sect", "page") else
                      "\t" if m.group(1) in ("tab", "cell") else "", s)
    return s.replace("\\{", "{").replace("\\}", "}").replace("\\\\", "\\").replace("{", "").replace("}", "")


def read_text(path: str, max_bytes: int = 2000000) -> Optional[str]:
    """The text of a plain document, or None when this file is not one that can be read as text."""
    ext = os.path.splitext(path)[1].lower().lstrip(".")
    if ext not in TEXT_EXT:
        return None
    try:
        if ext == "docx":
            with zipfile.ZipFile(path) as z:
                with z.open("word/document.xml") as f:
                    xml = f.read(max_bytes).decode("utf-8", "ignore")
            return _XML_TAG.sub("", re.sub(r"</w:p>", "\n", xml))
        with open(path, "rb") as f:
            raw = f.read(max_bytes)
    except (OSError, KeyError, zipfile.BadZipFile):
        return None
    if raw[:2] in (b"\xff\xfe", b"\xfe\xff"):
        s = raw.decode("utf-16", "ignore")
    else:
        if b"\x00" in raw[:4096]:
            return None         # binary under a text name
        s = raw.decode("utf-8", "ignore")
    if ext == "rtf":
        return rtf_text(s)
    if ext in ("html", "htm"):
        return _XML_TAG.sub(" ", s)
    return s


# Reads files and prints text; sends nothing to any app, so macOS has nothing to ask about.
_PDF_JS = """ObjC.import('Quartz'); ObjC.import('Foundation');
function run(argv) {
  var most = Number(argv[0]), end = Date.now() + Number(argv[1]), out = [];
  for (var a = 2; a < argv.length && Date.now() < end; a++) {
    var d = $.PDFDocument.alloc.initWithURL($.NSURL.fileURLWithPath(argv[a])), pages = [];
    if (d.isNil() || d.isLocked) { out.push(null); continue; }
    var n = Number(d.pageCount);
    for (var i = 0; i < n && i < most && Date.now() < end; i++) {
      var s = d.pageAtIndex(i).string;
      pages.push(s.isNil() ? '' : s.js);
    }
    out.push({n: n, pages: pages});
  }
  return JSON.stringify(out);
}"""
PDF_FILES, PDF_PAGES, PDF_BYTES = 40, 200, 40000000


def pdf_pages(paths: List[str], budget_ms: float = 1500.0) -> Dict[str, Tuple[int, List[str]]]:
    """{path: (page count, the text of each page read)} for the PDFs macOS could open in time.
    One that is locked, broken, or was not reached is left out."""
    paths = list(paths)[:PDF_FILES]
    if not paths:
        return {}
    try:
        p = subprocess.run(["/usr/bin/osascript", "-l", "JavaScript", "-e", _PDF_JS, str(PDF_PAGES),
                            str(int(budget_ms))] + paths, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                           stdin=subprocess.DEVNULL, timeout=budget_ms / 1000.0 + 1.0)
        got = json.loads(p.stdout.decode("utf-8", "ignore")) if p.returncode == 0 else []
    except (OSError, ValueError, subprocess.SubprocessError):
        return {}
    return {path: (int(d["n"]), d["pages"]) for path, d in zip(paths, got) if d}


def _search_pdfs(res: "Result", paths: List[str], want: str, limit: int, budget_ms: float) -> None:
    got = pdf_pages(paths, budget_ms)
    for path in paths:
        n, pages = got.get(path) or (0, [])
        flat = [fold(t) for t in pages]
        if not any(flat):
            res.unread["pdf"] = res.unread.get("pdf", 0) + 1      # locked, a scan, or not reached
            continue
        res.read += 1
        on = [i for i, t in enumerate(flat) if want in t]
        if on and len(res.hits) < limit:
            where = "page %s of %d" % (", ".join(str(i + 1) for i in on[:6]) + (" and more" if len(on) > 6 else ""), n)
            res.hits.append((path, "text", "%s: %s" % (where, _snippet(flat[on[0]], flat[on[0]].find(want), len(want)))))


def _snippet(text: str, at: int, n: int, width: int = 70) -> str:
    a, b = max(0, at - width // 2), min(len(text), at + n + width // 2)
    s = re.sub(r"\s+", " ", text[a:b]).strip()
    return ("…" if a > 0 else "") + s + ("…" if b < len(text) else "")


def _size(path: str) -> int:
    try:
        return os.path.getsize(path)
    except OSError:
        return 1 << 60


CLOUD = "in iCloud only"
_DATALESS = 0x40000000      # SF_DATALESS: the name is here, the contents are not


def in_cloud(st: os.stat_result) -> bool:
    """A file or folder whose contents are not on this disk. Reading one downloads it. Live, in a
    ~/Documents kept mostly in iCloud, each search got through two more files before its time was up."""
    return bool(getattr(st, "st_flags", 0) & _DATALESS)


class Result(object):
    __slots__ = ("hits", "read", "unread", "stopped", "ms", "roots")

    def __init__(self):
        self.hits = []        # type: List[Tuple[str, str, str]]   (path, "name" | "text", snippet)
        self.read = 0         # files whose text was read
        self.unread = {}      # type: Dict[str, int]   extension -> documents that could not be read as text
        self.stopped = False  # the time or file budget ran out before every folder was read
        self.ms = 0.0
        self.roots = []       # type: List[str]


def search(query: str, roots: Iterable[str], contents: bool = True, budget_ms: float = 2000.0,
           max_files: int = 6000, max_bytes: int = 2000000, limit: int = 25) -> Result:
    """Files under `roots` whose name has the words of `query`, or whose text has the phrase.

    A name matches when every word of the query is in it; text matches the
    whole phrase, case and spacing ignored. Hidden files, app bundles and the
    folders a walk never enters are skipped. Folders are read most recently
    changed first, so what a task just made is found before the budget ends.
    The roots share the time evenly, so a large one does not keep a small one
    from being read to its end. What is in iCloud only is matched by name and
    never opened."""
    res = Result()
    want = fold(query)
    t0 = time.monotonic()
    if not want:
        return res
    words = [w for w in re.split(r"[^\w]+", want) if w]
    seen = set()
    left = []           # one [time spent, folders to read] for each root
    for r in roots:
        r = os.path.realpath(os.path.expanduser(r))
        if os.path.isdir(r) and r not in seen:
            seen.add(r); left.append([0.0, [r]]); res.roots.append(r)
    t_end = t0 + budget_ms / 1000.0
    n = 0
    pdfs = []  # type: List[str]
    while any(q for _, q in left):
        turn = min((x for x in left if x[1]), key=lambda x: x[0])      # the root that has had the least time
        stack, t_dir = turn[1], time.monotonic()
        d = stack.pop(0)
        subs, files = [], []
        try:
            with os.scandir(d) as it:
                for e in it:
                    if e.name.startswith("."):
                        continue
                    try:
                        if e.is_dir(follow_symlinks=False):
                            if e.name not in SKIP_DIRS and not e.name.endswith(_BUNDLES):
                                st = e.stat(follow_symlinks=False)
                                if in_cloud(st):
                                    res.unread[CLOUD] = res.unread.get(CLOUD, 0) + 1
                                else:
                                    subs.append((st.st_mtime, e.path))
                        elif e.is_file(follow_symlinks=False):
                            files.append((e.path, in_cloud(e.stat(follow_symlinks=False))))
                    except OSError:
                        continue
        except OSError:
            continue
        for path, cloud in sorted(files):
            if time.monotonic() >= t_end or n >= max_files:
                res.stopped = True
                break
            n += 1
            name = fold(re.sub(r"[-_.]+", " ", os.path.basename(path)))
            hit = None
            if words and all(w in name for w in words):
                hit = (path, "name", "")
            ext = os.path.splitext(path)[1].lower().lstrip(".")
            if contents and hit is None and cloud:
                if ext in TEXT_EXT or ext in OPAQUE_EXT:
                    res.unread[CLOUD] = res.unread.get(CLOUD, 0) + 1
            elif contents and hit is None:
                text = read_text(path, max_bytes)
                if text is None:
                    if ext == "pdf" and len(pdfs) < PDF_FILES and _size(path) <= PDF_BYTES:
                        pdfs.append(path)       # read together, once the walk is done
                    elif ext in OPAQUE_EXT:
                        res.unread[ext] = res.unread.get(ext, 0) + 1
                else:
                    res.read += 1
                    flat = fold(text)
                    at = flat.find(want)
                    if at >= 0:
                        hit = (path, "text", _snippet(flat, at, len(want)))
            if hit is not None and len(res.hits) < limit:
                res.hits.append(hit)
        if res.stopped:
            break
        subs.sort(reverse=True)
        for _, p in subs:
            rp = os.path.realpath(p)
            if rp not in seen:
                seen.add(rp); stack.append(p)
        turn[0] += time.monotonic() - t_dir
    if pdfs:
        _search_pdfs(res, pdfs, want, limit, min(budget_ms, 1500.0))
    res.ms = (time.monotonic() - t0) * 1000
    return res


def listing(res: Result, home: Optional[str] = None, limit: int = 20) -> str:
    """What a search found, one file to a line, for the planner to keep by it for the rest of
    the task: a planner that was told once found the files, made a folder, and searched again
    seven times to recall which they were. "" when nothing was found."""
    home = home or os.path.expanduser("~")
    if not res.hits or not res.roots:
        return ""
    out = ["%d found, read from the disk under %s:" % (len(res.hits), ", ".join(r.replace(home, "~", 1)
                                                                                 for r in res.roots[:3]))]
    for path, _, _ in res.hits[:limit]:
        rel = next((path[len(r.rstrip("/")) + 1:] for r in res.roots if path.startswith(r.rstrip("/") + "/")),
                   path.replace(home, "~", 1))
        out.append(rel)
    if len(res.hits) > limit:
        out.append("and %d more" % (len(res.hits) - limit))
    return "\n".join(out)


def render(res: Result, query: str, home: Optional[str] = None, max_chars: int = 1400) -> str:
    """One paragraph for the planner: what was found and where, and what was not read."""
    home = home or os.path.expanduser("~")

    def short(p: str) -> str:
        for r in res.roots:
            if p.startswith(r.rstrip("/") + "/"):
                return p[len(r.rstrip("/")) + 1:]
        return p.replace(home, "~", 1)

    if not res.roots:
        return ("No folder is in front to search in. Open the folder in Finder (goto \"Name\") and send the "
                "search again.")
    where = ", ".join(r.replace(home, "~", 1) for r in res.roots[:3])
    tail = []
    if res.unread:
        tail.append("Not read (their text cannot be read from the disk here; open one to check it): %s."
                    % ", ".join("%d %s" % (c, e if e == CLOUD else "." + e) for e, c in sorted(res.unread.items())))
    if res.stopped:
        tail.append("The search ran out of time before every folder was read: name a smaller folder to be sure.")
    if not res.hits:
        return ('No file under %s has "%s" in its name or text (%d files read). %s'
                % (where, query, res.read, " ".join(tail))).strip()
    parts, used = [], 0
    for path, kind, snip in res.hits:
        s = short(path) + (' (says: "%s")' % snip if kind == "text" and snip else " (its name)")
        if used + len(s) > max_chars:
            tail.append("%d more not shown." % (len(res.hits) - len(parts)))
            break
        parts.append(s); used += len(s)
    return ('Files under %s with "%s" in their name or text, %d found (%d files read): %s. %s'
            % (where, query, len(res.hits), res.read, " | ".join(parts), " ".join(tail))).strip()
