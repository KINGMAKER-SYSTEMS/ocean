"""Replay held-out steps against a model and score its replies.

    python3 -m train.eval --base-url http://127.0.0.1:8080/v1 --model <name> --heldout <dir>/heldout-steps.jsonl

For each example the model gets the same messages the pilot sent (system,
goal, observation; with --images the kept screenshot too) and its reply is
compared with the reply that was sent in a run that was verified to work:

  exact       the same commands, parsed (same element numbers, keys, text)
  equivalent  the same commands on the same named elements: element numbers
              are mapped to role and name through the observation, press and
              click count as one, typed text is compared ignoring case and
              surrounding space
  first       the first command is equivalent (the one that runs first)
  parsed      the reply was a command line the pilot could run at all

Latency is the wall time of each request. Run it once against the base model
and once against the tuned one, with the same file, to compare them. Nothing
is hard-coded: the endpoint and model come from the command line, and an API
key, if one is needed, from the environment variable named by --api-key-env.
"""

import argparse
import base64
import json
import os
import re
import statistics
import sys
import time
import urllib.error
import urllib.request
from typing import Any, Dict, List, Optional, Tuple

if __package__ in (None, ""):
    sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from pilot.actions import InvalidAction, parse_reply   # noqa: E402

ELEMENT_LINE = re.compile(r'^(\d+) ([a-z]+)(?: "([^"\n]*)")?', re.M)


def elements(observation: str) -> Dict[int, Tuple[str, str]]:
    return {int(m.group(1)): (m.group(2), m.group(3) or "") for m in ELEMENT_LINE.finditer(observation or "")}


def parse(text: str) -> Optional[List[Dict[str, Any]]]:
    try:
        _, acts = parse_reply(text or "")
    except (InvalidAction, ValueError, TypeError):
        return None
    acts = [a for a in acts or [] if a.get("do") != "_rejected"]
    return acts or None


def _exact_key(a: Dict[str, Any]) -> str:
    return json.dumps({k: v for k, v in a.items() if k != "risk"}, sort_keys=True, ensure_ascii=False)


def _equiv_key(a: Dict[str, Any], els: Dict[int, Tuple[str, str]]) -> str:
    do = a.get("do")
    if do == "press":
        do = "click" if not a.get("modifiers") else do
    t = a.get("target")
    if isinstance(t, int):
        role, name = els.get(t, ("?", "#%d" % t))
        tgt = "%s:%s" % (role, name.strip().lower()) if name else "%s#%d" % (role, t)
    elif isinstance(t, dict):
        tgt = "point"           # a point cannot be named; any point counts the same
    else:
        tgt = ""
    rest = []
    for k in ("combo", "app", "place", "ms"):
        if a.get(k) is not None:
            rest.append("%s=%s" % (k, str(a[k]).lower()))
    if a.get("text") is not None:
        rest.append("text=%s" % re.sub(r"\s+", " ", a["text"]).strip().lower())
    if a.get("path"):
        rest.append("path=%s" % ">".join(p.strip().lower() for p in a["path"]))
    if a.get("modifiers"):
        rest.append("mods=%s" % "+".join(sorted(a["modifiers"])))
    for k in ("dx", "dy"):
        if a.get(k):
            rest.append("%s=%s" % (k, "+" if a[k] > 0 else "-"))
    if do == "done":
        rest = []               # any summary will do
    return "|".join([do or "", tgt] + rest)


def score(expected: str, got: str, observation: str) -> Dict[str, bool]:
    want, have = parse(expected), parse(got)
    if have is None or want is None:
        return {"parsed": have is not None, "exact": False, "equivalent": False, "first": False}
    els = elements(observation)
    ew = [_equiv_key(a, els) for a in want]
    eh = [_equiv_key(a, els) for a in have]
    return {"parsed": True,
            "exact": [_exact_key(a) for a in want] == [_exact_key(a) for a in have],
            "equivalent": ew == eh,
            "first": ew[0] == eh[0]}


def _image_part(path: str) -> Optional[Dict[str, Any]]:
    try:
        with open(path, "rb") as fh:
            b = base64.b64encode(fh.read()).decode("ascii")
    except OSError:
        return None
    return {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64," + b}}


def request(base_url: str, model: str, messages: List[Dict[str, Any]], timeout: float, api_key: Optional[str],
            max_tokens: int) -> Tuple[str, float]:
    body = json.dumps({"model": model, "messages": messages, "temperature": 0, "max_tokens": max_tokens,
                       "stream": False}).encode("utf-8")
    req = urllib.request.Request(base_url.rstrip("/") + "/chat/completions", data=body, method="POST",
                                 headers={"Content-Type": "application/json"})
    if api_key:
        req.add_header("Authorization", "Bearer " + api_key)
    t0 = time.monotonic()
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        d = json.loads(resp.read().decode("utf-8"))
    ms = (time.monotonic() - t0) * 1000
    msg = ((d.get("choices") or [{}])[0].get("message") or {})
    return str(msg.get("content") or ""), ms


def evaluate(path: str, base_url: str, model: str, limit: int = 0, timeout: float = 60.0,
             api_key: Optional[str] = None, images: bool = False, max_tokens: int = 200,
             out: Optional[str] = None) -> Dict[str, Any]:
    rows = []
    with open(path, "r", encoding="utf-8") as fh:
        for line in fh:
            try:
                ex = json.loads(line)
            except ValueError:
                continue
            if (ex.get("meta") or {}).get("kind", "step") == "step":
                rows.append(ex)
    if limit:
        rows = rows[:limit]
    tally = {"parsed": 0, "exact": 0, "equivalent": 0, "first": 0}
    lat = []  # type: List[float]
    errors = 0
    detail = []
    for ex in rows:
        msgs = [dict(m) for m in ex["messages"][:-1]]
        expected = ex["messages"][-1]["content"]
        observation = msgs[-1]["content"]
        if images and ex.get("images"):
            part = _image_part(ex["images"][0])
            if part:
                msgs[-1] = {"role": "user", "content": [{"type": "text", "text": observation}, part]}
        try:
            got, ms = request(base_url, model, msgs, timeout, api_key, max_tokens)
        except (urllib.error.URLError, OSError, ValueError) as e:
            errors += 1
            detail.append({"task": (ex.get("meta") or {}).get("task"), "error": str(e)[:200]})
            continue
        lat.append(ms)
        s = score(expected, got, observation)
        for k in tally:
            tally[k] += int(s[k])
        detail.append({"task": (ex.get("meta") or {}).get("task"), "ms": round(ms, 1), **s,
                       "expected": expected.split("\n")[-1], "got": got.strip().split("\n")[-1][:300]})
    n = len(rows) - errors
    res = {"model": model, "examples": len(rows), "errors": errors,
           "rates": {k: (round(v / float(n), 3) if n else None) for k, v in tally.items()},
           "latency_ms": {"median": round(statistics.median(lat), 1) if lat else None,
                          "p95": round(sorted(lat)[max(0, int(len(lat) * 0.95 + 0.5) - 1)], 1) if lat else None}}
    if out:
        fd = os.open(out, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            for d in detail:
                fh.write(json.dumps(d, ensure_ascii=False) + "\n")
    return res


def main(argv=None):
    ap = argparse.ArgumentParser(description="Score a model on held-out pilot steps.")
    ap.add_argument("--base-url", required=True, help="OpenAI-compatible base URL, e.g. http://127.0.0.1:8080/v1")
    ap.add_argument("--model", required=True)
    ap.add_argument("--heldout", required=True, help="heldout-steps.jsonl from train/export.py")
    ap.add_argument("--limit", type=int, default=0)
    ap.add_argument("--timeout", type=float, default=60.0)
    ap.add_argument("--max-tokens", type=int, default=200)
    ap.add_argument("--images", action="store_true", help="send the kept screenshot with each step")
    ap.add_argument("--api-key-env", default=None, help="name of an environment variable holding an API key")
    ap.add_argument("--details", default=None, help="write per-step results to this file")
    a = ap.parse_args(argv)
    key = os.environ.get(a.api_key_env) if a.api_key_env else None
    res = evaluate(a.heldout, a.base_url, a.model, a.limit, a.timeout, key, a.images, a.max_tokens, a.details)
    print(json.dumps(res, indent=2))
    return res


if __name__ == "__main__":
    main()
