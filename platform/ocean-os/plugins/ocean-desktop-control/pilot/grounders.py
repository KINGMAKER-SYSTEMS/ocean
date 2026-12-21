"""Prompt builders and reply parsers for screen-grounding models.

A grounder answers one question: given a screenshot and a description ("the
Save button"), where is it? Each family has its own documented prompt and its
own coordinate convention, and getting the convention wrong fails silently
(the point lands somewhere plausible but wrong), so each one is written down
here with where it came from.

    qwen    Qwen3.5 / Qwen3-VL plain vision models. The model card gives no
            grounding prompt; the Qwen3-VL family answers grounding in 0..1000
            coordinates of the image. Two styles: "point" asks for
            {"point_2d": [x, y]}; "json" asks for {"x": .., "y": ..}.
    holo2   Hcompany/Holo2-4B (fine-tuned from Qwen3-VL-4B-Thinking). Prompt
            and ClickCoordinates schema from the model's cookbook
            (hai-cookbook holo2/holo_2_localization_huggingface.ipynb): one
            user turn, image then text, thinking off, answer JSON {"x","y"}
            each 0..1000 of the image.
    guiowl  mPLUG/GUI-Owl-1.5-8B-Instruct (Qwen3-VL based). System prompt and
            parser from the project's grounding evaluation
            (Mobile-Agent-v3.5/grounding_and_kb/eval_grounding_benchmarks.py):
            a `computer_use` tool on a "1000x1000" screen, the user turn is
            image then the bare instruction, the answer is a <tool_call> whose
            coordinate is 0..1000 (that script sets resized size to 1000x1000
            for Qwen3-VL models); the last (x, y) or [x, y] pair in the reply.
    tars    UI-TARS. Delegates to tars.py: absolute pixels of the image as the
            server resized it (smart_resize), mapped back by tars.to_normalised.

Every parser returns a Point: x, y in pixels of the image that was sent
(`width` x `height`), the same as 0..1000 (`nx`, `ny`), and the size the
model's coordinates referred to (`seen_w`, `seen_h`: 1000x1000 for normalised
families, the resized image for UI-TARS). None when no point can be read.
"""

import json
import re
from typing import Any, Dict, List, Optional, Tuple

from . import tars

FAMILIES = ("qwen", "holo2", "guiowl", "tars")


class Point(object):
    __slots__ = ("x", "y", "nx", "ny", "seen_w", "seen_h", "raw")

    def __init__(self, x, y, nx, ny, seen_w, seen_h, raw=None):
        self.x, self.y = float(x), float(y)
        self.nx, self.ny = float(nx), float(ny)
        self.seen_w, self.seen_h = int(seen_w), int(seen_h)
        self.raw = raw

    def as_dict(self) -> Dict[str, Any]:
        return {"x": round(self.x, 1), "y": round(self.y, 1), "nx": round(self.nx, 1),
                "ny": round(self.ny, 1), "seen": [self.seen_w, self.seen_h], "raw": self.raw}

    def __repr__(self):
        return "Point(%.1f, %.1f)" % (self.x, self.y)


def _clamp(v: float, lo: float, hi: float) -> float:
    return max(lo, min(hi, v))


def from_norm1000(nx: float, ny: float, width: int, height: int, raw=None) -> Point:
    """0..1000 of the image -> pixels of the image that was sent."""
    nx, ny = _clamp(float(nx), 0.0, 1000.0), _clamp(float(ny), 0.0, 1000.0)
    return Point(nx / 1000.0 * width, ny / 1000.0 * height, nx, ny, 1000, 1000, raw)


def from_pixels(px: float, py: float, width: int, height: int, seen_w: int, seen_h: int,
                raw=None) -> Point:
    """Pixels of an image the model saw at seen_w x seen_h -> the sent image."""
    nx = _clamp(float(px) / float(seen_w) * 1000.0, 0.0, 1000.0)
    ny = _clamp(float(py) / float(seen_h) * 1000.0, 0.0, 1000.0)
    return Point(nx / 1000.0 * width, ny / 1000.0 * height, nx, ny, seen_w, seen_h, raw)


def strip_thinking(text: str) -> str:
    """Drop a <think>...</think> block (closed or left open at the start)."""
    t = text or ""
    t = re.sub(r"(?s)<think>.*?</think>", "", t)
    if "</think>" in t:            # template opened the block for the model
        t = t.split("</think>")[-1]
    elif "<think>" in t:
        t = t.split("<think>")[0]
    return t.strip()


_NUM = r"(-?\d+(?:\.\d+)?)"
_PAIR = re.compile(r"[\[(]\s*" + _NUM + r"\s*,\s*" + _NUM + r"\s*[\])]")


def _json_objects(text: str) -> List[Any]:
    """Every JSON object that parses inside `text` (outermost braces)."""
    out = []
    depth, start = 0, None
    for i, ch in enumerate(text):
        if ch == "{":
            if depth == 0:
                start = i
            depth += 1
        elif ch == "}" and depth:
            depth -= 1
            if depth == 0 and start is not None:
                try:
                    out.append(json.loads(text[start:i + 1]))
                except ValueError:
                    pass
    return out


def _xy_from_obj(o: Any) -> Optional[Tuple[float, float]]:
    if isinstance(o, list):
        for it in o:
            r = _xy_from_obj(it)
            if r:
                return r
        return None
    if not isinstance(o, dict):
        return None
    for key in ("point_2d", "point", "coordinate", "click", "position"):
        v = o.get(key)
        if isinstance(v, (list, tuple)) and len(v) >= 2 and all(isinstance(n, (int, float)) for n in v[:2]):
            return float(v[0]), float(v[1])
    if isinstance(o.get("x"), (int, float)) and isinstance(o.get("y"), (int, float)):
        return float(o["x"]), float(o["y"])
    for key in ("bbox_2d", "bbox"):
        v = o.get(key)
        if isinstance(v, (list, tuple)) and len(v) == 4 and all(isinstance(n, (int, float)) for n in v):
            return (v[0] + v[2]) / 2.0, (v[1] + v[3]) / 2.0
    for v in o.values():
        if isinstance(v, (dict, list)):
            r = _xy_from_obj(v)
            if r:
                return r
    return None


def _first_xy(text: str) -> Optional[Tuple[float, float]]:
    for o in _json_objects(text):
        r = _xy_from_obj(o)
        if r:
            return r
    # a bare JSON array: [{"point_2d": [..]}] or [x, y]
    s = text.strip()
    if s.startswith("["):
        try:
            r = _xy_from_obj(json.loads(s))
            if r:
                return r
        except ValueError:
            pass
    m = _PAIR.search(text)
    if m:
        return float(m.group(1)), float(m.group(2))
    m = re.search(r'"?x"?\s*[:=]\s*' + _NUM + r'.{0,20}?"?y"?\s*[:=]\s*' + _NUM, text, re.S)
    if m:
        return float(m.group(1)), float(m.group(2))
    return None


def _image_part(image_b64: str, mime: str) -> Dict[str, Any]:
    return {"type": "image_url", "image_url": {"url": "data:%s;base64,%s" % (mime, image_b64)}}


# --- qwen (plain Qwen3.5 / Qwen3-VL) ------------------------------------------

QWEN_POINT = ('Locate {target} in this screenshot. Reply with only JSON '
              '{{"point_2d": [x, y]}}: the point to click, with x and y in 0-1000 relative '
              'coordinates of the image.')
QWEN_JSON = ('Find {target} in this screenshot and give the point to click. '
             'Answer with only JSON {{"x": <0-1000>, "y": <0-1000>}}, where 0,0 is the top left '
             'of the image and 1000,1000 the bottom right.')


def qwen_messages(target: str, image_b64: str, style: str = "point",
                  mime: str = "image/jpeg") -> List[Dict[str, Any]]:
    tpl = QWEN_JSON if style == "json" else QWEN_POINT
    return [{"role": "user", "content": [_image_part(image_b64, mime),
                                         {"type": "text", "text": tpl.format(target=target)}]}]


def qwen_parse(text: str, width: int, height: int, coords: str = "norm1000",
               seen: Optional[Tuple[int, int]] = None) -> Optional[Point]:
    """`coords` "norm1000" (Qwen3-VL family) or "pixels" (Qwen2.5-VL style,
    absolute pixels of the image at `seen`, default the sent size)."""
    xy = _first_xy(strip_thinking(text))
    if not xy:
        return None
    if coords == "pixels":
        sw, sh = seen or (width, height)
        return from_pixels(xy[0], xy[1], width, height, sw, sh, raw=list(xy))
    return from_norm1000(xy[0], xy[1], width, height, raw=list(xy))


# --- holo2 --------------------------------------------------------------------

# str() of pydantic's ClickCoordinates.model_json_schema() in the cookbook
HOLO2_SCHEMA = ("{'properties': {'x': {'description': 'The x coordinate, normalized between 0 and 1000.', "
                "'maximum': 1000, 'minimum': 0, 'title': 'X', 'type': 'integer'}, 'y': {'description': "
                "'The y coordinate, normalized between 0 and 1000.', 'maximum': 1000, 'minimum': 0, "
                "'title': 'Y', 'type': 'integer'}}, 'required': ['x', 'y'], 'title': 'ClickCoordinates', "
                "'type': 'object'}")
HOLO2_PROMPT = ("Localize an element on the GUI image according to the provided target and output a click "
                "position.\n     * You must output a valid JSON following the format: " + HOLO2_SCHEMA +
                "\n     Your target is:")


def holo2_messages(target: str, image_b64: str, mime: str = "image/jpeg") -> List[Dict[str, Any]]:
    return [{"role": "user", "content": [_image_part(image_b64, mime),
                                         {"type": "text", "text": HOLO2_PROMPT + "\n" + target}]}]


def holo2_parse(text: str, width: int, height: int) -> Optional[Point]:
    xy = _first_xy(strip_thinking(text))
    if not xy:
        return None
    return from_norm1000(xy[0], xy[1], width, height, raw=list(xy))


# --- GUI-Owl 1.5 --------------------------------------------------------------

GUIOWL_SYSTEM = (
    '# Tools\n\nYou may call one or more functions to assist with the user query.\n\nYou are provided with '
    'function signatures within <tools></tools> XML tags:\n<tools>\n{"type": "function", "function": '
    '{"name": "computer_use", "description": "Use a mouse to interact with a computer.\\n* The screen\'s '
    'resolution is 1000x1000.\\n* Make sure to click any buttons, links, icons, etc with the cursor tip in '
    'the center of the element. Don\'t click boxes on their edges unless asked.\\n* don\'t use any other '
    'computer use tool like type, key, scroll, left_click_drag and so on.\\n* you can only use the '
    'left_click and mouse_move action to interact with the computer. if you can\'t find the element, you '
    'should terminate the task and report the failure.", "parameters": {"properties": {"action": '
    '{"description": "The action to perform. The available actions are:\\n* `mouse_move`: Move the cursor '
    'to a specified (x, y) pixel coordinate on the screen.\\n* `left_click`: Click the left mouse button '
    'with coordinate (x, y) pixel coordinate on the screen.", "enum": ["mouse_move", "left_click"], '
    '"type": "string"}, "coordinate": {"description": "(x, y): The x (pixels from the left edge) and y '
    '(pixels from the top edge) coordinates to move the mouse to. Required only by `action=mouse_move` '
    'and `action=left_click`.", "type": "array"}}, "required": ["action"], "type": "object"}}}\n</tools>\n\n'
    'For each function call, return a json object with function name and arguments within '
    '<tool_call></tool_call> XML tags:\n<tool_call>\n{"name": <function-name>, "arguments": '
    '<args-json-object>}\n</tool_call>\n')


def guiowl_messages(target: str, image_b64: str, mime: str = "image/jpeg") -> List[Dict[str, Any]]:
    return [{"role": "system", "content": GUIOWL_SYSTEM},
            {"role": "user", "content": [_image_part(image_b64, mime), {"type": "text", "text": target}]}]


_OWL_PAREN = re.compile(r"\(\s*" + _NUM + r"\s*,\s*" + _NUM + r"\s*\)")
_OWL_BRACKET = re.compile(r"\[\s*" + _NUM + r"\s*,\s*" + _NUM + r"\s*\]")


def guiowl_parse(text: str, width: int, height: int) -> Optional[Point]:
    """The last (x, y) pair, else the last [x, y] pair, as the project's
    evaluation reads it; 0..1000."""
    t = strip_thinking(text)
    pairs = _OWL_PAREN.findall(t) or _OWL_BRACKET.findall(t)
    if not pairs:
        xy = _first_xy(t)
        if not xy:
            return None
        pairs = [xy]
    x, y = pairs[-1]
    return from_norm1000(float(x), float(y), width, height, raw=[float(x), float(y)])


# --- UI-TARS (delegates to tars.py) ------------------------------------------

def tars_messages(target: str, image_b64: str) -> List[Dict[str, Any]]:
    return tars.messages("Click " + target + ".", [], image_b64)


def tars_parse(text: str, width: int, height: int, min_tokens: int = 1024,
               max_tokens: int = 2048) -> Optional[Point]:
    from .actions import parse_uitars
    for a in parse_uitars(text or ""):
        t = a.get("target")
        if isinstance(t, dict) and "x" in t and "y" in t:
            sh, sw = tars.smart_resize(height, width, min_tokens, max_tokens)
            nx, ny = tars.to_normalised(t["x"], t["y"], width, height, min_tokens, max_tokens)
            return Point(nx / 1000.0 * width, ny / 1000.0 * height, nx, ny, sw, sh, raw=[t["x"], t["y"]])
    return None


# --- one entry point ----------------------------------------------------------

def request_extras(family: str) -> Dict[str, Any]:
    """Fields to add to an OpenAI-compatible chat request for this family.
    Holo2's cookbook localises with thinking off; Qwen3.5 thinks by default."""
    ex = {"temperature": 0.0, "max_tokens": 96}
    if family in ("qwen", "holo2", "guiowl"):
        ex["reasoning_effort"] = "none"
    if family == "tars":
        ex["max_tokens"] = 160
    return ex


def build_messages(family: str, target: str, image_b64: str, style: str = "",
                   mime: str = "image/jpeg") -> List[Dict[str, Any]]:
    if family == "qwen":
        return qwen_messages(target, image_b64, style or "point", mime)
    if family == "holo2":
        return holo2_messages(target, image_b64, mime)
    if family == "guiowl":
        return guiowl_messages(target, image_b64, mime)
    if family == "tars":
        return tars_messages(target, image_b64)
    raise ValueError("unknown grounder family %r" % family)


def parse(family: str, text: str, width: int, height: int, **kw) -> Optional[Point]:
    if family == "qwen":
        return qwen_parse(text, width, height, kw.get("coords", "norm1000"), kw.get("seen"))
    if family == "holo2":
        return holo2_parse(text, width, height)
    if family == "guiowl":
        return guiowl_parse(text, width, height)
    if family == "tars":
        return tars_parse(text, width, height, kw.get("min_tokens", 1024), kw.get("max_tokens", 2048))
    raise ValueError("unknown grounder family %r" % family)


# --- looking at a picture (Qwen3-VL family: boxes in 0-1000 of the image) -------

LOOK_LIST = ("This is one window of a Mac app. List each distinct thing drawn in the picture, page or canvas it "
             "shows: shapes, panels, photos, charts, blocks of text. Leave out the app's own toolbar, buttons and "
             'title bar. Reply with only JSON: [{"label": "<a few words: colour and what it is>", '
             '"bbox_2d": [x1, y1, x2, y2]}], at most 12 items.')
# "At most 6" ended every list at six without a word: 13 pictures in a folder were 6, and the last pair of
# copies was never seen. The label is described in a sentence because a described blank ("<a few words: ...>")
# came back as the label itself.
LOOK_FIND = ('Find {target} in this screenshot. Reply with only a JSON list: {{"label": "...", "bbox_2d": [x1, y1, x2,'
             ' y2]}} for each match. One thing (a list, a page, a panel, a bar) is one item: do not list its parts. '
             'Several things of a kind are one item each, all of them, at most 24. The label is a few words of your '
             'own: its main colour, what it shows, and its name if one is written on, under or beside it. Only what '
             'really is {target} counts: if nothing is, reply [].')
LOOK_ASK = ("Answer from what this screenshot shows, in one or two short sentences. Say so if it cannot be told "
            "from the screenshot. The question: {target}")
LOOK_CLOSE = ('This is a close-up of one part of a Mac app window: {target}. List each distinct thing drawn inside it: '
              'blocks, bars, handles, knobs, marks, shapes, words. Reply with only JSON: [{{"label": "<a few words: its '
              'colour and what it is>", "bbox_2d": [x1, y1, x2, y2]}}], at most 8 items.')
DIFF_ASK = ("In one short sentence, say what changed in the picture or document shown in the window. If nothing in it "
            "changed, reply exactly: nothing changed.")


def diff_messages(before_b64: str, after_b64: str, mime: str = "image/jpeg") -> List[Dict[str, Any]]:
    """Two captures of one window, before and after a step, and the question of what the
    step did to what the window shows. Measured on frames from a live run with a Qwen 3.5
    9B vision model: a crop, a new selection and no change were each named correctly."""
    def img(b64):
        return {"type": "image_url", "image_url": {"url": "data:%s;base64,%s" % (mime, b64)}}
    return [{"role": "user", "content": [
        {"type": "text", "text": "First screenshot: a window before an action."}, img(before_b64),
        {"type": "text", "text": "Second screenshot: the same window after the action."}, img(after_b64),
        {"type": "text", "text": DIFF_ASK}]}]


LOOK_MANY = 24       # the most things one look lists
LOOK_KINDS = ("list", "find", "ask", "close")


def look_messages(kind: str, words: str, image_b64: str, mime: str = "image/jpeg") -> List[Dict[str, Any]]:
    """One question to a Qwen3-VL family model about a screenshot: `list` what is
    drawn, `find` the thing called `words`, `ask` the question in `words`, or, for
    a `close`-up of the thing called `words`, list what is drawn inside it."""
    if kind not in LOOK_KINDS:
        raise ValueError("unknown look %r" % kind)
    text = LOOK_LIST if kind == "list" else {"find": LOOK_FIND, "ask": LOOK_ASK, "close": LOOK_CLOSE}[kind].format(target=words)
    return [{"role": "user", "content": [_image_part(image_b64, mime), {"type": "text", "text": text}]}]


# The closing bracket is not asked for: one model writes [26, 214, 967, 750} when it lists many boxes fast,
# and every box of such a reply was being thrown away.
_BOX_RX = re.compile(r'"bbox_2d"\s*:\s*\[\s*(-?\d+(?:\.\d+)?)\s*,\s*(-?\d+(?:\.\d+)?)\s*,'
                     r'\s*(-?\d+(?:\.\d+)?)\s*,\s*(-?\d+(?:\.\d+)?)\s*(?=[\]}])')
_LABEL_RX = re.compile(r'"label"\s*:\s*"((?:[^"\\]|\\.)*)"')


def parse_boxes(text: str, limit: int = 12) -> List[Tuple[str, float, float, float, float]]:
    """(label, x1, y1, x2, y2) for each box in a reply, in the image's 0..1000
    coordinates, corners put in order and kept inside the image. A box with no
    area is dropped. Read item by item, so one cut-off item loses only itself."""
    out = []  # type: List[Tuple[str, float, float, float, float]]
    t = strip_thinking(text)
    for item in re.findall(r"\{[^{}]*\}", t):
        m = _BOX_RX.search(item)
        if not m:
            continue
        x1, y1, x2, y2 = (max(0.0, min(1000.0, float(v))) for v in m.groups())
        x1, x2 = min(x1, x2), max(x1, x2)
        y1, y2 = min(y1, y2), max(y1, y2)
        if x2 - x1 < 2 or y2 - y1 < 2:
            continue
        lm = _LABEL_RX.search(item)
        label = " ".join((lm.group(1) if lm else "").replace('\\"', '"').split())[:60]
        out.append((label, x1, y1, x2, y2))
        if len(out) >= limit:
            break
    return out
