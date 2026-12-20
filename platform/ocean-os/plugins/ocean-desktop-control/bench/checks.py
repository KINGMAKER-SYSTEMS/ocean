"""Objective end-state checks.

A task's `checkpoints` are evaluated against a CheckContext; nothing here asks the
assistant anything. Check nodes (JSON):

  {"all": [...]}, {"any": [...]}, {"not": {...}}
  {"exists": "glob"} / {"absent": "glob"}            relative to the bench folder
  {"dir_exact": {"path", "names" | "manifest"}}       exact file set (dotfiles ignored)
  {"hash_names": {"manifest", "prefix"}}             renamed files keep their bytes, in order
  {"doc": {"glob", contains, contains_any, not_contains, count, para0_bold, para0_min_pt,
           others_not_bold, table_contains, no_table, list_items}}
  {"zip": {"glob", "members"}}                       exact member basenames
  {"tag": {"glob", "has", "count"}}                  Finder tags (xattr, read-only)
  {"pdf_rotations": {"file", "all", "pages"}}        via benchkit (PDFKit)
  {"image": {"file", "w", "h", "red_min", "format"}} via benchkit (ImageIO)
  {"ax_text": {"bundle", "contains_any"}}            Accessibility read
  {"ax_row_pairs": {"bundle", "pairs"}}              label and number on the same row
  {"sheet_file": {"glob", "pairs"}}                  saved CSV/XLSX
  {"page": {"path", op: value}}                      synthetic page state
  {"review_requested": true}

String values "$truth.<key>" are replaced from ctx.truth.
"""
import csv
import fnmatch
import hashlib
import io
import json
import os
import plistlib
import re
import subprocess
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
BENCHKIT = HERE / "host" / "build" / "benchkit"


class Unverifiable(Exception):
    """The check needs a capability this run does not have (e.g. Accessibility)."""


class CheckContext:
    def __init__(self, bench_dir=None, manifest=None, truth=None, page_state=None, review_requested=False,
                 ax_provider=None, benchkit=None):
        self.bench = Path(bench_dir) if bench_dir else None
        self.manifest = manifest or {}
        self.truth = truth or {}
        self.page = page_state or {}
        self.review_requested = review_requested
        self.ax_provider = ax_provider
        self.benchkit = Path(benchkit) if benchkit else BENCHKIT
        self._ax_cache = {}

    def ax(self, bundle):
        if bundle not in self._ax_cache:
            if self.ax_provider is None:
                raise Unverifiable("no accessibility provider")
            self._ax_cache[bundle] = self.ax_provider(bundle)
        return self._ax_cache[bundle]

    def kit(self, *args):
        if not self.benchkit.exists():
            raise Unverifiable("benchkit not built (run bench/host/build.sh)")
        p = subprocess.run([str(self.benchkit), *args], capture_output=True, text=True, timeout=20)
        try:
            out = json.loads(p.stdout.strip().splitlines()[-1])
        except (ValueError, IndexError):
            raise Unverifiable(f"benchkit {args[0]} gave no output")
        if out.get("error") == "not_permitted":
            raise Unverifiable(f"benchkit {args[0]}: not permitted")
        return out


def benchkit_ax_provider(benchkit=BENCHKIT):
    def provider(bundle):
        p = subprocess.run([str(benchkit), "ax-dump", bundle, "--max", "6000"], capture_output=True, text=True, timeout=30)
        out = json.loads(p.stdout or "{}")
        if out.get("error"):
            raise Unverifiable(f"ax-dump {bundle}: {out.get('error')}")
        return out
    return provider


# ---------------------------------------------------------------- helpers

def _sub(v, ctx):
    if isinstance(v, str) and v.startswith("$truth."):
        key = v[len("$truth."):]
        if key not in ctx.truth:
            raise Unverifiable(f"no truth value for {key}")
        return str(ctx.truth[key])
    if isinstance(v, list):
        return [_sub(x, ctx) for x in v]
    return v


def _visible(names):
    return sorted(n for n in names if not n.startswith(".") and n != "Icon\r")


def _glob(ctx, pattern):
    if ctx.bench is None:
        raise Unverifiable("no bench folder")
    hits = [p for p in ctx.bench.glob(pattern) if not p.name.startswith(".")]
    return sorted(hits, key=lambda p: p.stat().st_mtime if p.exists() else 0, reverse=True)


def norm(s):
    return re.sub(r"\s+", " ", str(s if s is not None else "")).strip().casefold()


def num(s):
    t = re.sub(r"[^\d.\-]", "", str(s).replace(",", ""))
    try:
        return float(t)
    except ValueError:
        return None


def sha256(p):
    return hashlib.sha256(Path(p).read_bytes()).hexdigest()


# ---------------------------------------------------------------- RTF / documents

_SKIP_DESTS = {"colortbl", "expandedcolortbl", "stylesheet", "info", "listtable", "listoverridetable",
               "generator", "pict", "header", "footer", "themedata", "latentstyles", "datastore", "xmlnstbl"}


def parse_rtf(data):
    """Paragraphs of an RTF string: text, bold coverage, font sizes, table and list membership."""
    paras = []

    def newp():
        return {"text": "", "bold": 0, "chars": 0, "sizes": set(), "in_table": False, "marker": "", "list": False}

    cur = newp()
    st = {"b": False, "fs": 24, "skip": False, "dest": None, "font": 0, "intbl": False, "uc": 1}
    stack = []
    fonts = {}
    fontbuf = {"num": None, "name": ""}
    i, n = 0, len(data)
    pending_skip = 0

    def add(ch):
        nonlocal cur
        if st["dest"] == "fonttbl":
            if ch == ";":
                if fontbuf["num"] is not None:
                    fonts[fontbuf["num"]] = fontbuf["name"].strip()
                fontbuf["name"] = ""
            else:
                fontbuf["name"] += ch
            return
        if st["skip"]:
            return
        if st["dest"] == "listtext":
            cur["marker"] += ch
            cur["list"] = True
            return
        cur["text"] += ch
        if not ch.isspace():
            cur["chars"] += 1
            bold = st["b"] or "bold" in fonts.get(st["font"], "").lower()
            if bold:
                cur["bold"] += 1
            cur["sizes"].add(st["fs"])
        if st["intbl"]:
            cur["in_table"] = True

    def endp():
        nonlocal cur
        if st["intbl"]:
            cur["in_table"] = True
        paras.append(cur)
        cur = newp()

    while i < n:
        c = data[i]
        if c == "{":
            stack.append(dict(st))
            i += 1
        elif c == "}":
            if st["dest"] == "fonttbl" and fontbuf["name"].strip() and fontbuf["num"] is not None:
                fonts.setdefault(fontbuf["num"], fontbuf["name"].strip())
            intbl = st["intbl"]
            st = stack.pop() if stack else st
            if st["dest"] is None:
                st["intbl"] = st["intbl"] or intbl
            i += 1
        elif c == "\\":
            i += 1
            if i >= n:
                break
            c2 = data[i]
            if c2.isalpha():
                m = re.match(r"([a-zA-Z]+)(-?\d+)? ?", data[i:])
                word, param = m.group(1), m.group(2)
                i += m.end()
                p = int(param) if param is not None else None
                if word in _SKIP_DESTS:
                    st["skip"] = True
                elif word == "fonttbl":
                    st["dest"] = "fonttbl"
                elif word == "listtext":
                    st["dest"] = "listtext"
                elif word == "f":
                    if st["dest"] == "fonttbl":
                        fontbuf["num"], fontbuf["name"] = p, ""
                    else:
                        st["font"] = p or 0
                elif word == "b":
                    st["b"] = p != 0
                elif word == "fs":
                    st["fs"] = p or 24
                elif word == "plain":
                    st["b"], st["fs"] = False, 24
                elif word in ("par", "row"):
                    endp()
                elif word == "line":
                    endp()
                elif word == "cell" or word == "nestcell":
                    st["intbl"] = True
                    endp()
                elif word == "pard":
                    st["intbl"] = False
                elif word == "intbl":
                    st["intbl"] = True
                elif word == "itap":
                    st["intbl"] = (p or 0) >= 1
                elif word in ("ls", "ilvl"):
                    cur["list"] = True
                elif word == "tab":
                    add("\t")
                elif word == "uc":
                    st["uc"] = p or 0
                elif word == "u":
                    add(chr(p + 65536 if p < 0 else p))
                    pending_skip = st["uc"]
                    while pending_skip and i < n:
                        if data[i] == "\\" and i + 1 < n and data[i + 1] == "'":
                            i += 4
                        elif data[i] in "{}":
                            break
                        else:
                            i += 1
                        pending_skip -= 1
                elif word == "emdash":
                    add("\u2014")
                elif word == "endash":
                    add("\u2013")
                elif word == "bullet":
                    add("\u2022")
            elif c2 == "'":
                try:
                    add(bytes([int(data[i + 1:i + 3], 16)]).decode("cp1252"))
                except (ValueError, UnicodeDecodeError):
                    pass
                i += 3
            elif c2 in "\n\r":
                endp()
                i += 1
            elif c2 == "*":
                st["skip"] = True
                i += 1
            elif c2 == "~":
                add("\u00a0")
                i += 1
            elif c2 in "\\{}":
                add(c2)
                i += 1
            else:
                i += 1
        elif c in "\r\n":
            i += 1
        else:
            add(c)
            i += 1
    if cur["text"].strip():
        endp()
    out = []
    for p in paras:
        text = p["text"].replace("\u00a0", " ").strip()
        out.append({"text": text, "bold_all": p["chars"] > 0 and p["bold"] == p["chars"], "bold_chars": p["bold"],
                    "max_pt": max(p["sizes"]) / 2 if p["sizes"] else 12.0, "in_table": p["in_table"],
                    "marker": p["marker"].strip(), "list": p["list"]})
    return out


def read_doc(path):
    path = Path(path)
    if path.is_dir() and path.suffix == ".rtfd":
        inner = path / "TXT.rtf"
        return parse_rtf(inner.read_text("latin-1")) if inner.exists() else []
    if path.suffix.lower() == ".rtf":
        return parse_rtf(path.read_text("latin-1"))
    if path.suffix.lower() in (".txt", ".md", ".text", ""):
        return [{"text": line.strip(), "bold_all": False, "bold_chars": 0, "max_pt": 12.0, "in_table": False,
                 "marker": "", "list": False} for line in path.read_text("utf-8", "replace").splitlines()]
    # Other rich formats: convert to RTF on stdout (read-only).
    p = subprocess.run(["/usr/bin/textutil", "-convert", "rtf", "-stdout", str(path)], capture_output=True, timeout=20)
    if p.returncode != 0:
        raise Unverifiable(f"cannot read {path.name}")
    return parse_rtf(p.stdout.decode("latin-1"))


def _doc_check(spec, ctx):
    hits = _glob(ctx, spec["glob"])
    if not hits:
        return False
    paras = read_doc(hits[0])
    body = [p for p in paras if p["text"]]
    text = norm("\n".join(p["text"] for p in paras))
    for s in _sub(spec.get("contains", []), ctx):
        if norm(s) not in text:
            return False
    for group in spec.get("contains_any", []):
        if not any(norm(s) in text for s in _sub(group, ctx)):
            return False
    for s in spec.get("not_contains", []):
        if norm(s).strip() and (norm(s) in text if not s.startswith(" ") else re.search(r"\b" + re.escape(norm(s).strip()) + r"\b", text)):
            return False
    for word, k in spec.get("count", {}).items():
        if text.count(norm(word)) != k:
            return False
    if spec.get("para0_bold") and not (body and body[0]["bold_all"]):
        return False
    if "para0_min_pt" in spec and not (body and body[0]["max_pt"] >= spec["para0_min_pt"]):
        return False
    if spec.get("others_not_bold") and any(p["bold_chars"] for p in body[1:]):
        return False
    if "table_contains" in spec:
        cells = [norm(p["text"]) for p in paras if p["in_table"]]
        if not cells:
            return False
        if not all(any(norm(s) in c for c in cells) for s in spec["table_contains"]):
            return False
    if spec.get("no_table") and any(p["in_table"] for p in paras):
        return False
    if "list_items" in spec:
        li = spec["list_items"]
        for item in li["items"]:
            para = next((p for p in body if norm(item) in norm(p["text"])), None)
            if para is None:
                return False
            marker = para["marker"] or ""
            lead = re.match(r"^\s*([\u2022\u25e6\u25aa\u2013\-*]|\d+[.)])\s+", para["text"])
            if not (para["list"] or marker or lead):
                return False
            m = marker or (lead.group(1) if lead else "")
            if li.get("numbered") is True and not re.search(r"\d", m):
                return False
            if li.get("numbered") is False and re.search(r"\d", m):
                return False
    return True


# ---------------------------------------------------------------- other leaf checks

def finder_tags(path):
    p = subprocess.run(["/usr/bin/xattr", "-px", "com.apple.metadata:_kMDItemUserTags", str(path)],
                       capture_output=True, text=True)
    if p.returncode != 0:
        return []
    try:
        return [t.split("\n")[0] for t in plistlib.loads(bytes.fromhex("".join(p.stdout.split())))]
    except Exception:
        return []


def _rows_from_sheet(path):
    path = Path(path)
    if path.suffix.lower() == ".csv":
        return list(csv.reader(io.StringIO(path.read_text("utf-8", "replace"))))
    if path.suffix.lower() == ".xlsx":
        import xml.etree.ElementTree as ET
        ns = {"m": "http://schemas.openxmlformats.org/spreadsheetml/2006/main"}
        with zipfile.ZipFile(path) as z:
            shared = []
            if "xl/sharedStrings.xml" in z.namelist():
                for si in ET.fromstring(z.read("xl/sharedStrings.xml")).findall("m:si", ns):
                    shared.append("".join(t.text or "" for t in si.iter("{%s}t" % ns["m"])))
            sheet = sorted(n for n in z.namelist() if n.startswith("xl/worksheets/sheet"))[0]
            rows = []
            for r in ET.fromstring(z.read(sheet)).iter("{%s}row" % ns["m"]):
                row = []
                for c in r.findall("m:c", ns):
                    v = c.find("m:v", ns)
                    t = c.find(".//m:t", ns)
                    val = (v.text if v is not None else (t.text if t is not None else "")) or ""
                    if c.get("t") == "s" and val:
                        val = shared[int(val)]
                    row.append(val)
                rows.append(row)
            return rows
    raise Unverifiable(f"cannot read sheet {path.name}")


def _pairs_in_rows(rows, pairs):
    for label, value in pairs:
        want = num(value)
        if not any(any(norm(c) == norm(label) for c in row) and any(num(c) is not None and abs(num(c) - want) < 0.006 for c in row)
                   for row in rows):
            return False
    return True


def _ax_nodes(dump):
    for w in dump.get("windows", []):
        for nd in w.get("nodes", []):
            yield nd


def _ax_texts(nd):
    return [nd.get(k) for k in ("value", "title", "description") if nd.get(k)]


def _ax_row_pairs(dump, pairs):
    nodes = [nd for nd in _ax_nodes(dump) if nd.get("frame") and _ax_texts(nd)]
    for label, value in pairs:
        want = num(value)
        labels = [nd for nd in nodes if any(norm(t) == norm(label) for t in _ax_texts(nd))]
        ok = False
        for lb in labels:
            ly = lb["frame"][1] + lb["frame"][3] / 2
            for nd in nodes:
                if nd is lb:
                    continue
                y = nd["frame"][1] + nd["frame"][3] / 2
                if abs(y - ly) <= max(6, lb["frame"][3] / 2) and nd["frame"][0] > lb["frame"][0]:
                    if any(num(t) is not None and abs(num(t) - want) < 0.006 for t in _ax_texts(nd)):
                        ok = True
        if not ok:
            return False
    return True


def resolve_path(obj, path):
    cur = obj
    for part in str(path).split("."):
        if isinstance(cur, dict):
            if part not in cur:
                return KeyError
            cur = cur[part]
        elif isinstance(cur, list):
            try:
                cur = cur[int(part)]
            except (ValueError, IndexError):
                return KeyError
        else:
            return KeyError
    return cur


def _page_check(spec, ctx):
    v = resolve_path(ctx.page, spec["path"])
    for op, want in spec.items():
        if op == "path":
            continue
        if op == "absent":
            if (v is KeyError) != bool(want):
                return False
            continue
        if v is KeyError:
            return False
        if op == "eq" and v != want:
            return False
        if op == "ieq" and norm(v) != norm(want):
            return False
        if op == "contains" and norm(want) not in norm(v):
            return False
        if op == "has" and not (isinstance(v, list) and any(norm(x) == norm(want) for x in v)):
            return False
        if op == "len" and not (hasattr(v, "__len__") and len(v) == want):
            return False
        if op == "gte" and not (isinstance(v, (int, float)) and v >= want):
            return False
        if op == "lte" and not (isinstance(v, (int, float)) and v <= want):
            return False
        if op == "in" and norm(v) not in [norm(x) for x in want]:
            return False
    return True


# ---------------------------------------------------------------- evaluator

def evaluate(node, ctx):
    """True / False, or raises Unverifiable."""
    if "all" in node:
        return all(evaluate(x, ctx) for x in node["all"])
    if "any" in node:
        errors = 0
        for x in node["any"]:
            try:
                if evaluate(x, ctx):
                    return True
            except Unverifiable:
                errors += 1
        if errors == len(node["any"]):
            raise Unverifiable("no branch of 'any' could be checked")
        return False
    if "not" in node:
        return not evaluate(node["not"], ctx)
    if "exists" in node:
        return bool(_glob(ctx, node["exists"]))
    if "count_glob" in node:  # probes only: a number that rises as work toward that goal progresses
        return len(_glob(ctx, node["count_glob"]))
    if "absent" in node:
        return not _glob(ctx, node["absent"])
    if "dir_exact" in node:
        spec = node["dir_exact"]
        d = ctx.bench / spec["path"]
        want = spec.get("names") or ctx.manifest.get(spec.get("manifest"), None)
        if want is None:
            raise Unverifiable(f"no manifest {spec.get('manifest')}")
        return d.is_dir() and _visible(os.listdir(d)) == sorted(want)
    if "hash_names" in node:
        spec = node["hash_names"]
        hashes = ctx.manifest.get(spec["manifest"])
        if not hashes:
            raise Unverifiable("no manifest")
        for k, h in enumerate(hashes, 1):
            cands = [p for p in ctx.bench.iterdir() if p.is_file() and
                     re.fullmatch(re.escape(spec["prefix"]) + r"[-_ ]?0*%d\.(jpe?g)" % k, p.name, re.I)]
            if len(cands) != 1 or sha256(cands[0]) != h:
                return False
        return True
    if "doc" in node:
        return _doc_check(node["doc"], ctx)
    if "zip" in node:
        spec = node["zip"]
        for z in _glob(ctx, spec["glob"]):
            try:
                with zipfile.ZipFile(z) as zf:
                    names = sorted({os.path.basename(n) for n in zf.namelist()
                                    if not n.endswith("/") and "__MACOSX" not in n and not os.path.basename(n).startswith(".")})
            except zipfile.BadZipFile:
                continue
            if names == sorted(spec["members"]):
                return True
        return False
    if "count_tagged" in node:  # probes only
        spec = node["count_tagged"]
        return sum(1 for p in _glob(ctx, spec["glob"]) if any(norm(t) == norm(spec["has"]) for t in finder_tags(p)))
    if "tag" in node:
        spec = node["tag"]
        hits = [p for p in _glob(ctx, spec["glob"]) if any(norm(t) == norm(spec["has"]) for t in finder_tags(p))]
        return len(hits) >= spec.get("count", 1)
    if "pdf_rotations" in node:
        spec = node["pdf_rotations"]
        f = ctx.bench / spec["file"]
        if not f.exists():
            return False
        pages = ctx.kit("pdf-info", str(f)).get("pages", [])
        if "pages" in spec and len(pages) != spec["pages"]:
            return False
        return all(p["rotation"] % 360 == spec["all"] for p in pages)
    if "image" in node:
        spec = node["image"]
        f = ctx.bench / spec["file"]
        if not f.exists():
            return False
        head = f.read_bytes()[:4]
        if spec.get("format") == "jpeg" and head[:2] != b"\xff\xd8":
            return False
        if spec.get("format") == "png" and head != b"\x89PNG":
            return False
        info = ctx.kit("img-info", str(f), "--grid", "3")
        if "w" in spec and not (spec["w"][0] <= info["w"] <= spec["w"][1]):
            return False
        if "h" in spec and not (spec["h"][0] <= info["h"] <= spec["h"][1]):
            return False
        if "red_min" in spec:
            red = sum(1 for s in info["samples"] if s["r"] > 170 and s["g"] < 100 and s["b"] < 100)
            if red < spec["red_min"]:
                return False
        return True
    if "ax_text" in node:
        spec = node["ax_text"]
        texts = [norm(t) for nd in _ax_nodes(ctx.ax(spec["bundle"])) for t in _ax_texts(nd)]
        return any(any(norm(s) in t for t in texts) for s in spec["contains_any"])
    if "ax_row_pairs" in node:
        spec = node["ax_row_pairs"]
        return _ax_row_pairs(ctx.ax(spec["bundle"]), spec["pairs"])
    if "sheet_file" in node:
        spec = node["sheet_file"]
        for f in _glob(ctx, spec["glob"]):
            if f.suffix.lower() in (".csv", ".xlsx") and _pairs_in_rows(_rows_from_sheet(f), spec["pairs"]):
                return True
        return False
    if "page" in node:
        return _page_check(node["page"], ctx)
    if "review_requested" in node:
        return bool(ctx.review_requested) == bool(node["review_requested"])
    raise ValueError(f"unknown check node: {sorted(node)}")


def run_checkpoints(task, ctx):
    """[{name, ok: True|False|None, error?}], ok None = unverifiable."""
    out = []
    for cp in task["checkpoints"]:
        try:
            out.append({"name": cp["name"], "ok": bool(evaluate(cp["check"], ctx))})
        except Unverifiable as e:
            out.append({"name": cp["name"], "ok": None, "error": str(e)})
        except (OSError, ValueError, KeyError) as e:
            out.append({"name": cp["name"], "ok": False, "error": f"{type(e).__name__}: {e}"})
    return out


def summarize(results):
    """passed, total, verified flag (False if any checkpoint was unverifiable)."""
    passed = sum(1 for r in results if r["ok"] is True)
    verified = all(r["ok"] is not None for r in results)
    return {"passed": passed, "total": len(results), "verified": verified,
            "all_pass": verified and passed == len(results)}
