"""Build a grounding test set from the pilot's recorded runs.

Input is a pilot state directory run with --keep-frames: `tasks/*.jsonl`
(journal rows) and `frames/<task>/NNN.jpg`. A `model_request` row that sent a
screenshot carries `image` (sha256 of the base64 JPEG, first 16 hex) and an
`observation` text whose element lines end in `@x,y`: the element's centre in
0..1000 coordinates of that screenshot (observe.Frame.to_norm). The matching
frame is found by recomputing that hash over each kept frame, so the pairing is
exact, not guessed from row order.

The journal keeps element centres only, not their sizes, so each example's box
is an estimate (`box_source: "estimated"`): it is centred on the element and
reaches halfway to the nearest other element on the same line (horizontally)
or in the same column (vertically), clamped to role-based limits. That box is
deliberately small. score.py also reports `nearest`: whether the predicted
point is closer to the target's centre than to any other element's centre.

    python3 -m bench.grounding.build STATE_DIR OUT_DIR [--draw N]

writes OUT_DIR/examples.jsonl and OUT_DIR/images/<hash>.jpg. `--draw N` also
writes N annotated PNG copies to OUT_DIR/check/ (needs macOS `sips`) so the
mapping can be checked by eye. Never point OUT_DIR inside the repository: the
images are someone's real screen.
"""

import argparse
import base64
import glob
import hashlib
import json
import os
import random
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from typing import Any, Dict, List, Optional, Tuple

# roles a person would name as a click target
TARGET_ROLES = {
    "button": "button", "row": "row", "radiobutton": "option", "popupbutton": "pop-up menu",
    "menubutton": "menu button", "textfield": "text field", "textarea": "text area",
    "checkbox": "checkbox", "link": "link", "menuitem": "menu item", "tab": "tab",
    "disclosuretriangle": "disclosure triangle", "cell": "cell", "combobox": "combo box",
    "searchfield": "search field", "switch": "switch",
}
# roles whose centre says little about where they are (big containers)
CONTAINER_ROLES = {"outline", "group", "list", "tabgroup", "webarea", "scrollarea", "splitgroup",
                   "toolbar", "table", "browser", "sheet", "window", "layoutarea", "unknown",
                   "collection", "grid"}
# half-size limits of the estimated box, in image pixels: (min_w, max_w, min_h, max_h)
HALF_LIMITS = {"row": (8, 45, 5, 11), "textfield": (10, 120, 6, 14), "textarea": (10, 200, 8, 60)}
DEFAULT_HALF = (6, 45, 5, 12)
LINE_TOL = 6.0       # px: two centres within this many pixels in y are on one line
MAX_NAME = 40

_LINE = re.compile(r'^(\d+) (\w+)(.*?) @(-?\d+),(-?\d+)$')
_FLAGS = re.compile(r'\s\(([^()]*)\)$')


def parse_observation(text: str) -> Tuple[Optional[str], List[Dict[str, Any]]]:
    """(frontmost app, elements) from an observation text. Each element:
    idx, role, name (the quoted label, or None), value, flags, nx, ny."""
    app = None
    out = []
    for line in (text or "").splitlines():
        if line.startswith("Frontmost app: "):
            app = line[len("Frontmost app: "):].strip() or None
            continue
        m = _LINE.match(line)
        if not m:
            continue
        rest = m.group(3)
        flags = []
        fm = _FLAGS.search(rest)
        if fm:
            flags = [f.strip() for f in fm.group(1).split(",")]
            rest = rest[:fm.start()]
        name = value = None
        rest = rest.strip()
        if rest.startswith('"'):
            # the label is quoted; a value, if any, follows the closing quote as ` =...`
            vm = re.search(r'" =(.*)$', rest)
            if vm:
                name, value = rest[1:vm.start()], vm.group(1)
            elif rest.endswith('"'):
                name = rest[1:-1]
            else:
                name = rest[1:]
        elif rest.startswith("="):
            value = rest[1:]
        out.append({"idx": int(m.group(1)), "role": m.group(2), "name": name, "value": value,
                    "flags": flags, "nx": int(m.group(4)), "ny": int(m.group(5))})
    return app, out


def clean_name(name: Optional[str]) -> Optional[str]:
    """The part of a label a person would say: observe joins title and
    description with ' / ' and row texts with ' | '."""
    if not name:
        return None
    n = name.split(" | ")[0].split(" / ")[0].strip()
    if n.endswith("\u2026") or n.endswith("..."):
        n = n  # menu titles keep their ellipsis
    if not n or len(n) > MAX_NAME or "/" in n and n.count("/") > 1:
        return None
    if not re.search(r"[A-Za-z]", n):
        return None
    return n


def estimate_box(t: Dict[str, Any], others: List[Dict[str, Any]], w: int, h: int) -> List[int]:
    lim = HALF_LIMITS.get(t["role"], DEFAULT_HALF)
    cx, cy = t["px"], t["py"]
    dx_min = dy_min = None
    for o in others:
        if o is t:
            continue
        dx, dy = abs(o["px"] - cx), abs(o["py"] - cy)
        if dy <= LINE_TOL and dx > 0.5:
            dx_min = dx if dx_min is None else min(dx_min, dx)
        if dx <= lim[1] and dy > 0.5:
            dy_min = dy if dy_min is None else min(dy_min, dy)
    hw = lim[1] if dx_min is None else max(lim[0], min(lim[1], dx_min / 2.0))
    hh = lim[3] if dy_min is None else max(lim[2], min(lim[3], dy_min / 2.0))
    x0, y0 = max(0.0, cx - hw), max(0.0, cy - hh)
    x1, y1 = min(float(w), cx + hw), min(float(h), cy + hh)
    return [int(round(x0)), int(round(y0)), int(round(x1 - x0)), int(round(y1 - y0))]


def instruction_for(name: str, role: str) -> str:
    return 'the "%s" %s' % (name, TARGET_ROLES.get(role, role))


def image_hash(path: str) -> str:
    with open(path, "rb") as fh:
        return "sha256:" + hashlib.sha256(base64.b64encode(fh.read())).hexdigest()[:16]


def screens(state_dir: str) -> List[Dict[str, Any]]:
    """Every (frame file, w, h, observation, task) pair whose frame is the exact
    image a model_request sent."""
    out = []
    for jf in sorted(glob.glob(os.path.join(state_dir, "tasks", "*.jsonl"))):
        rows = []
        with open(jf) as fh:
            for line in fh:
                try:
                    rows.append(json.loads(line))
                except ValueError:
                    continue
        frames = {}
        for r in rows:
            if r.get("kind") == "frame" and r.get("file"):
                p = os.path.join(state_dir, r["file"])
                if os.path.isfile(p):
                    frames.setdefault(image_hash(p), (p, r.get("w"), r.get("h")))
        for r in rows:
            if r.get("kind") != "model_request" or not r.get("image"):
                continue
            hit = frames.get(r["image"])
            if not hit or not hit[1] or not hit[2]:
                continue
            out.append({"path": hit[0], "w": int(hit[1]), "h": int(hit[2]), "hash": r["image"],
                        "observation": r.get("observation") or "",
                        "task": os.path.basename(jf)[:-len(".jsonl")]})
    return out


def examples_from(screen: Dict[str, Any]) -> List[Dict[str, Any]]:
    app, els = parse_observation(screen["observation"])
    w, h = screen["w"], screen["h"]
    for e in els:
        e["px"], e["py"] = e["nx"] / 1000.0 * w, e["ny"] / 1000.0 * h
    leaves = [e for e in els if e["role"] not in CONTAINER_ROLES]
    counts = {}
    for e in els:
        n = clean_name(e["name"])
        if n:
            counts[n.lower()] = counts.get(n.lower(), 0) + 1
    out = []
    for e in leaves:
        if e["role"] not in TARGET_ROLES:
            continue
        n = clean_name(e["name"])
        if not n or counts.get(n.lower(), 0) > 1:
            continue          # unnamed, or the name is not unique on this screen
        if not (0 < e["nx"] < 1000 and 0 < e["ny"] < 1000):
            continue          # off-screen or on the very edge
        box = estimate_box(e, leaves, w, h)
        if box[2] < 8 or box[3] < 6:
            continue          # too small to judge a click against
        out.append({"instruction": instruction_for(n, e["role"]), "name": n, "role": e["role"],
                    "app": app or "?", "box": box, "center": [round(e["px"], 1), round(e["py"], 1)],
                    "box_source": "estimated", "w": w, "h": h, "task": screen["task"],
                    "image_hash": screen["hash"],
                    # every other leaf centre, for the `nearest` score
                    "others": [[round(o["px"], 1), round(o["py"], 1)] for o in leaves if o is not e]})
    return out


def build(state_dir: str, out_dir: str, per_screen: int = 30, seed: int = 7) -> List[Dict[str, Any]]:
    img_dir = os.path.join(out_dir, "images")
    os.makedirs(img_dir, mode=0o700, exist_ok=True)
    seen_screens = set()
    seen_targets = set()
    exs = []
    for s in screens(state_dir):
        if s["hash"] in seen_screens:
            continue
        seen_screens.add(s["hash"])
        name = s["hash"].split(":")[1] + ".jpg"
        dst = os.path.join(img_dir, name)
        if not os.path.exists(dst):
            shutil.copyfile(s["path"], dst)
        mine = examples_from(s)
        if per_screen and len(mine) > per_screen:
            # one busy screen should not outweigh the rest; fixed seed, same set every time
            mine = sorted(random.Random("%s:%d" % (s["hash"], seed)).sample(mine, per_screen),
                          key=lambda e: (e["center"][1], e["center"][0]))
        for ex in mine:
            # the same element on a near-identical later screen adds nothing
            key = (ex["app"], ex["role"], ex["name"].lower(),
                   int(ex["center"][0] // 16), int(ex["center"][1] // 16))
            if key in seen_targets:
                continue
            seen_targets.add(key)
            ex["image"] = os.path.join("images", name)
            ex["id"] = "%s-%03d" % (s["hash"].split(":")[1][:10], len(exs))
            exs.append(ex)
    with open(os.path.join(out_dir, "examples.jsonl"), "w") as fh:
        for ex in exs:
            fh.write(json.dumps(ex, ensure_ascii=False) + "\n")
    return exs


# --- drawing, for checking the mapping by eye ---------------------------------

def _read_bmp(path: str):
    with open(path, "rb") as fh:
        data = bytearray(fh.read())
    off = struct.unpack_from("<I", data, 10)[0]
    w, h = struct.unpack_from("<ii", data, 18)
    bpp = struct.unpack_from("<H", data, 28)[0]
    return data, off, w, h, bpp


def draw_boxes(jpg: str, out_png: str, boxes: List[Tuple[List[int], Tuple[int, int, int]]],
               points: Optional[List[Tuple[float, float, Tuple[int, int, int]]]] = None) -> None:
    """Draw rectangles (and crosses) on a copy of a JPEG with sips + raw BMP
    pixels. macOS only; for debugging, not used in scoring."""
    tmp = tempfile.mkdtemp()
    try:
        bmp = os.path.join(tmp, "a.bmp")
        subprocess.check_call(["sips", "-s", "format", "bmp", jpg, "--out", bmp],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        data, off, w, h, bpp = _read_bmp(bmp)
        bottom_up = h > 0
        h = abs(h)
        step = bpp // 8
        row = ((w * bpp + 31) // 32) * 4

        def put(x, y, c):
            if 0 <= x < w and 0 <= y < h:
                yy = (h - 1 - y) if bottom_up else y
                i = off + yy * row + x * step
                data[i], data[i + 1], data[i + 2] = c[2], c[1], c[0]

        for (bx, by, bw, bh), c in boxes:
            for t in range(2):
                for x in range(bx, bx + bw + 1):
                    put(x, by - t, c)
                    put(x, by + bh + t, c)
                for y in range(by, by + bh + 1):
                    put(bx - t, y, c)
                    put(bx + bw + t, y, c)
        for px, py, c in points or []:
            for d in range(-7, 8):
                for t in (-1, 0, 1):
                    put(int(px) + d, int(py) + t, c)
                    put(int(px) + t, int(py) + d, c)
        with open(bmp, "wb") as fh:
            fh.write(data)
        subprocess.check_call(["sips", "-s", "format", "png", bmp, "--out", out_png],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("state_dir")
    ap.add_argument("out_dir")
    ap.add_argument("--per-screen", type=int, default=30, help="at most this many examples per screen (0: all)")
    ap.add_argument("--draw", type=int, default=0, help="annotate this many screens into OUT_DIR/check")
    a = ap.parse_args(argv)
    exs = build(a.state_dir, a.out_dir, a.per_screen)
    by_role, by_app = {}, {}
    for e in exs:
        by_role[e["role"]] = by_role.get(e["role"], 0) + 1
        by_app[e["app"]] = by_app.get(e["app"], 0) + 1
    print("%d examples from %d screens" % (len(exs), len({e["image"] for e in exs})))
    print("roles: %s" % json.dumps(by_role, sort_keys=True))
    print("apps: %s" % json.dumps(by_app, sort_keys=True))
    if a.draw:
        chk = os.path.join(a.out_dir, "check")
        os.makedirs(chk, exist_ok=True)
        imgs = []
        for e in exs:
            if e["image"] not in imgs:
                imgs.append(e["image"])
        for im in imgs[:a.draw]:
            mine = [e for e in exs if e["image"] == im]
            draw_boxes(os.path.join(a.out_dir, im),
                       os.path.join(chk, os.path.basename(im)[:-4] + ".png"),
                       [(e["box"], (255, 0, 0)) for e in mine],
                       [(e["center"][0], e["center"][1], (0, 200, 0)) for e in mine])
        print("drew %d screens into %s" % (min(a.draw, len(imgs)), chk))
    return 0


if __name__ == "__main__":
    sys.exit(main())
