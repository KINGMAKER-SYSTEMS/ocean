"""Score a screen-grounding model on a set made by build.py.

For each example: send the screenshot and the instruction to an
OpenAI-compatible chat endpoint (streamed, so the time to the first token is
measured), parse the click point with pilot.grounders, and judge it.

    python3 -m bench.grounding.score SET_DIR --base-url URL --model NAME
        --family qwen|holo2|guiowl|tars [--style point|json] [--coords norm1000|pixels]
        [--max-width 1280] [--limit 60] [--seed 7] [--out FILE] [--extra JSON]

Results are appended one line per example to --out (default
SET_DIR/results/<model>-<family>-<style>-<width>.jsonl); a rerun skips the
examples already there, so a stopped run resumes. The summary (JSON and a
text table) is printed and written next to it as .summary.json.
"""

import argparse
import base64
import json
import os
import random
import re
import subprocess
import sys
import time
import urllib.request
from typing import Any, Dict, List, Optional, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(os.path.dirname(HERE)))   # plugin dir, for `pilot`

from pilot import grounders  # noqa: E402

NEAREST_MAX_PX = 60.0   # `nearest` also needs the point within this distance of the target's centre


def load_set(set_dir: str) -> List[Dict[str, Any]]:
    with open(os.path.join(set_dir, "examples.jsonl")) as fh:
        return [json.loads(l) for l in fh if l.strip()]


def pick(exs: List[Dict[str, Any]], limit: int, seed: int) -> List[Dict[str, Any]]:
    """A fixed, seeded order, so --limit 60 is a prefix of --limit 200."""
    order = sorted(exs, key=lambda e: e["id"])
    random.Random(seed).shuffle(order)
    return order[:limit] if limit else order


def sized_image(set_dir: str, rel: str, max_width: int) -> Tuple[str, int, int]:
    """(path, w, h) of the image to send: the original, or a copy scaled to
    max_width with macOS `sips`, cached under SET_DIR/sized/<width>/."""
    src = os.path.join(set_dir, rel)
    w, h = _dims(src)
    if not max_width or w <= max_width:
        return src, w, h
    d = os.path.join(set_dir, "sized", str(max_width))
    os.makedirs(d, exist_ok=True)
    dst = os.path.join(d, os.path.basename(rel))
    if not os.path.exists(dst):
        subprocess.check_call(["sips", "--resampleWidth", str(max_width), src, "--out", dst],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    w2, h2 = _dims(dst)
    return dst, w2, h2


def _dims(path: str) -> Tuple[int, int]:
    """Pixel size of a JPEG, read from its SOF marker."""
    with open(path, "rb") as fh:
        data = fh.read()
    i = 2
    while i < len(data) - 9:
        if data[i] != 0xFF:
            i += 1
            continue
        marker = data[i + 1]
        if marker in (0xC0, 0xC1, 0xC2, 0xC3, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF):
            h = (data[i + 5] << 8) | data[i + 6]
            w = (data[i + 7] << 8) | data[i + 8]
            return w, h
        if marker in (0xD8, 0x01) or 0xD0 <= marker <= 0xD7:
            i += 2
            continue
        seg = (data[i + 2] << 8) | data[i + 3]
        i += 2 + seg
    raise ValueError("no JPEG size in %s" % path)


def call(base_url: str, model: str, messages: List[Dict[str, Any]], extra: Dict[str, Any],
         timeout: float) -> Dict[str, Any]:
    """One streamed chat completion. Returns text, reasoning, ttft_s, total_s,
    error. The first token is the first non-empty delta of content or reasoning."""
    body = {"model": model, "messages": messages, "stream": True}
    body.update(extra)
    req = urllib.request.Request(base_url.rstrip("/") + "/chat/completions",
                                 data=json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json"})
    t0 = time.monotonic()
    ttft = None
    text, reasoning = [], []
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            for raw in resp:
                line = raw.decode("utf-8", "replace").strip()
                if not line.startswith("data:"):
                    continue
                payload = line[5:].strip()
                if payload == "[DONE]":
                    break
                try:
                    chunk = json.loads(payload)
                except ValueError:
                    continue
                for ch in chunk.get("choices") or []:
                    d = ch.get("delta") or {}
                    c = d.get("content") or ""
                    r = d.get("reasoning") or d.get("reasoning_content") or ""
                    if (c or r) and ttft is None:
                        ttft = time.monotonic() - t0
                    text.append(c)
                    reasoning.append(r)
    except Exception as e:  # noqa: BLE001 - every failure is a scored failure
        return {"text": "".join(text), "reasoning": "".join(reasoning), "ttft_s": ttft,
                "total_s": time.monotonic() - t0, "error": "%s: %s" % (type(e).__name__, str(e)[:200])}
    return {"text": "".join(text), "reasoning": "".join(reasoning), "ttft_s": ttft,
            "total_s": time.monotonic() - t0, "error": None}


def judge(ex: Dict[str, Any], x: float, y: float) -> Dict[str, Any]:
    bx, by, bw, bh = ex["box"]
    cx, cy = ex["center"]
    hit = bx <= x <= bx + bw and by <= y <= by + bh
    d = ((x - cx) ** 2 + (y - cy) ** 2) ** 0.5
    nearest = d <= NEAREST_MAX_PX and all(((x - ox) ** 2 + (y - oy) ** 2) ** 0.5 >= d
                                          for ox, oy in ex.get("others") or [])
    return {"hit": hit, "nearest": nearest, "dist_px": round(d, 1)}


def pct(xs: List[float], q: float) -> Optional[float]:
    if not xs:
        return None
    s = sorted(xs)
    k = (len(s) - 1) * q
    lo = int(k)
    hi = min(lo + 1, len(s) - 1)
    return s[lo] + (s[hi] - s[lo]) * (k - lo)


def summarise(rows: List[Dict[str, Any]]) -> Dict[str, Any]:
    def block(rs):
        n = len(rs)
        ok = [r for r in rs if r.get("point")]
        lat = [r["total_s"] for r in rs if r.get("total_s") is not None and not r.get("error")]
        ttft = [r["ttft_s"] for r in rs if r.get("ttft_s") is not None]
        dist = [r["dist_px"] for r in ok]
        cold = [r["total_s"] for r in rs if r.get("cold") and not r.get("error") and r.get("total_s") is not None]
        warm = [r["total_s"] for r in rs if r.get("cold") is False and not r.get("error")
                and r.get("total_s") is not None]
        return {"n": n, "hit": round(sum(1 for r in rs if r.get("hit")) / float(n), 3) if n else None,
                "nearest": round(sum(1 for r in rs if r.get("nearest")) / float(n), 3) if n else None,
                "parse_fail": sum(1 for r in rs if not r.get("point") and not r.get("error")),
                "errors": sum(1 for r in rs if r.get("error")),
                "median_s": _r(pct(lat, 0.5)), "p90_s": _r(pct(lat, 0.9)),
                "ttft_median_s": _r(pct(ttft, 0.5)), "ttft_p90_s": _r(pct(ttft, 0.9)),
                "median_dist_px": _r(pct(dist, 0.5)),
                "cold_n": len(cold), "cold_median_s": _r(pct(cold, 0.5)), "cold_p90_s": _r(pct(cold, 0.9)),
                "warm_median_s": _r(pct(warm, 0.5))}

    out = {"all": block(rows), "role": {}, "app": {}}
    for key in ("role", "app"):
        groups = {}
        for r in rows:
            groups.setdefault(r[key], []).append(r)
        out[key] = {k: block(v) for k, v in sorted(groups.items())}
    return out


def _r(v):
    return None if v is None else round(v, 2)


def table(summary: Dict[str, Any], title: str) -> str:
    cols = ("n", "hit", "nearest", "parse_fail", "errors", "median_s", "p90_s", "ttft_median_s",
            "cold_median_s", "warm_median_s", "median_dist_px")
    heads = {"parse_fail": "parsefail", "median_s": "med_s", "ttft_median_s": "ttft_med",
             "cold_median_s": "cold_med", "warm_median_s": "warm_med", "median_dist_px": "dist_px"}
    lines = [title, "%-22s " % "" + " ".join("%9s" % heads.get(c, c)[:9] for c in cols)]

    def row(name, b):
        lines.append("%-22s " % name[:22] + " ".join("%9s" % ("-" if b.get(c) is None else b.get(c))
                                                     for c in cols))
    row("ALL", summary["all"])
    for key in ("role", "app"):
        lines.append("by %s" % key)
        for k, b in summary[key].items():
            row("  " + k, b)
    return "\n".join(lines)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("set_dir")
    ap.add_argument("--base-url", required=True, help="OpenAI-compatible base, e.g. http://127.0.0.1:11434/v1")
    ap.add_argument("--model", required=True)
    ap.add_argument("--family", required=True, choices=grounders.FAMILIES)
    ap.add_argument("--style", default="", help="prompt style within a family (qwen: point|json)")
    ap.add_argument("--coords", default="norm1000", choices=("norm1000", "pixels"),
                    help="qwen only: how to read the numbers")
    ap.add_argument("--max-width", type=int, default=0, help="scale images down to this width first")
    ap.add_argument("--limit", type=int, default=60)
    ap.add_argument("--seed", type=int, default=7)
    ap.add_argument("--timeout", type=float, default=120.0)
    ap.add_argument("--extra", default="", help="JSON merged into each request (overrides the family's)")
    ap.add_argument("--out", default="")
    a = ap.parse_args(argv)

    exs = pick(load_set(a.set_dir), a.limit, a.seed)
    tag = "%s-%s-%s-%s" % (re.sub(r"[^A-Za-z0-9.]+", "_", a.model), a.family, a.style or "default",
                           a.max_width or "orig")
    if a.family == "qwen" and a.coords != "norm1000":
        tag += "-" + a.coords
    out = a.out or os.path.join(a.set_dir, "results", tag + ".jsonl")
    os.makedirs(os.path.dirname(out), exist_ok=True)
    done = {}
    if os.path.exists(out):
        with open(out) as fh:
            for l in fh:
                try:
                    r = json.loads(l)
                    done[r["id"]] = r
                except (ValueError, KeyError):
                    pass
    extra = grounders.request_extras(a.family)
    if a.extra:
        extra.update(json.loads(a.extra))

    # an image's first request in a run pays for encoding it; servers that
    # cache the image make later questions about the same screen much cheaper,
    # and the pilot asks about a new screen almost every step
    seen_images = set()
    for e in exs:
        if e["id"] in done:
            seen_images.add(e["image"])
    with open(out, "a") as fh:
        for i, ex in enumerate(exs):
            if ex["id"] in done:
                continue
            cold = ex["image"] not in seen_images
            seen_images.add(ex["image"])
            path, sw, sh = sized_image(a.set_dir, ex["image"], a.max_width)
            with open(path, "rb") as imf:
                b64 = base64.b64encode(imf.read()).decode("ascii")
            msgs = grounders.build_messages(a.family, ex["instruction"], b64, a.style)
            res = call(a.base_url, a.model, msgs, extra, a.timeout)
            pt = None
            if not res["error"]:
                pt = grounders.parse(a.family, res["text"], sw, sh, coords=a.coords)
            row = {"id": ex["id"], "role": ex["role"], "app": ex["app"], "instruction": ex["instruction"],
                   "sent": [sw, sh], "ttft_s": _r3(res["ttft_s"]), "total_s": _r3(res["total_s"]),
                   "error": res["error"], "reply": res["text"][:300], "cold": cold,
                   "reasoning_chars": len(res["reasoning"]), "point": None}
            if pt is not None:
                # back to the pixels of the original frame, where the box is
                x, y = pt.x * ex["w"] / float(sw), pt.y * ex["h"] / float(sh)
                row["point"] = [round(x, 1), round(y, 1)]
                row["model_point"] = pt.as_dict()
                row.update(judge(ex, x, y))
            else:
                row.update({"hit": False, "nearest": False})
            fh.write(json.dumps(row, ensure_ascii=False) + "\n")
            fh.flush()
            done[ex["id"]] = row
            print("%3d/%d %-5s %-7s %5.2fs %s | %s" % (
                i + 1, len(exs), "HIT" if row.get("hit") else ("near" if row.get("nearest") else "miss"),
                ex["role"][:7], res["total_s"], ex["instruction"][:40], (res["error"] or res["text"])[:60].replace("\n", " ")),
                file=sys.stderr)

    rows = [done[e["id"]] for e in exs if e["id"] in done]
    summ = summarise(rows)
    summ["config"] = {"model": a.model, "family": a.family, "style": a.style, "coords": a.coords,
                      "max_width": a.max_width, "limit": a.limit, "seed": a.seed, "extra": extra}
    with open(out[:-len(".jsonl")] + ".summary.json", "w") as fh:
        json.dump(summ, fh, indent=1)
    print(table(summ, tag))
    return 0


def _r3(v):
    return None if v is None else round(v, 3)


if __name__ == "__main__":
    sys.exit(main())
