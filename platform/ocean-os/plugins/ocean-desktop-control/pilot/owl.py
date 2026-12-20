"""Adapter for GUI-Owl-1.5 (mPLUG GUI-Owl-1.5-8B-Instruct) as the acting model.

Like tars.py, this is for a model that decides from the screenshot alone and
answers in its own format. The model is served through an OpenAI-compatible
/v1/chat/completions endpoint and replies with::

    Action: Click the Wi-Fi icon in the menu bar.
    <tool_call>
    {"name": "computer_use", "arguments": {"action": "left_click", "coordinate": [912, 14]}}
    </tool_call>

Where the format comes from (the authors' published code, read for this
module, not run):
- SYSTEM is the desktop system prompt of the X-PLUG MobileAgent v3.5 cookbook
  (cookbook/end2end_usage_computer.ipynb), copied verbatim. The tool schema is
  plain text inside <tools> in the system message; the OpenAI `tools` request
  field is never used (an Ollama-style server would otherwise move the call
  out of `content`).
- The first user message text, the "Step k: <Action text>" lines for steps
  that fell out of the image window, and the replay of the last few turns as
  user(image) + assistant(raw reply) follow computer_use/utils.py
  build_messages and the OSWorld-MCP gui_owl_1_5_agent.py.
- Coordinates are relative to the whole image, 0..1000 on both axes ("The
  screen's resolution is 1000x1000"; README: "outputs relative coordinates
  (0-1000) by default"), so they are the pilot's own normalised space and need
  no resize arithmetic (unlike UI-TARS, see tars.py).
- left_click_drag drags from the CURRENT cursor position; scroll `pixels` is
  wheel clicks with positive meaning up; `wait` time is seconds (default 2);
  terminate carries status success|failure; answer ends the run with text;
  interact hands control to the person. Parser tolerance (literal_eval, action
  aliases, polluted `keys`) mirrors what the authors' parsers accept.

Inferred here, not stated by any source:
- hscroll sign: by analogy with scroll, positive pixels scroll left.
- One wheel click is taken as one scroll unit of the pilot (dy), capped as
  actions.validate caps it.
- The 1000 edge maps to the last pixel (w-1), as the report recommends; the
  OSWorld agent divides by 999 instead, the cookbook by 1000.
- `delete` from this model means the pyautogui forward delete; `backspace` is
  the Mac delete key.
- ctrl -> cmd for the standard shortcuts (CTRL_TO_CMD): the model was trained
  mostly on Windows/Linux, where those shortcuts use ctrl.
- The pilot has no plain pointer move, so mouse_move becomes a short wait and
  the caller remembers the point (pointer_after) for the next drag.
"""

import ast
import json
import re
from typing import Any, Dict, List, Optional, Sequence, Tuple, Union

from .actions import InvalidAction

SYSTEM = """# Tools

You may call one or more functions to assist with the user query.

You are provided with function signatures within <tools></tools> XML tags:
<tools>
{"type": "function", "function": {"name": "computer_use", "description": "Use a mouse and keyboard to interact with a computer, and take screenshots.
* This is an interface to a desktop GUI. You do not have access to a terminal or applications menu. You must click on desktop icons to start applications.
* Some applications may take time to start or process actions, so you may need to wait and take successive screenshots to see the results of your actions. E.g. if you click on Firefox and a window doesn't open, try wait and taking another screenshot.
* The screen's resolution is 1000x1000.
* Whenever you intend to move the cursor to click on an element like an icon, you should consult a screenshot to determine the coordinates of the element before moving the cursor.
* If you tried clicking on a program or link but it failed to load, even after waiting, try adjusting your cursor position so that the tip of the cursor visually falls on the element that you want to click.
* Make sure to click any buttons, links, icons, etc with the cursor tip in the center of the element. Don't click boxes on their edges unless asked.", "parameters": {"properties": {"action": {"description": "The action to perform. The available actions are:
* `key`: Performs key down presses on the arguments passed in order, then performs key releases in reverse order.
* `type`: Type a string of text on the keyboard.
* `mouse_move`: Move the cursor to a specified (x, y) pixel coordinate on the screen.
* `left_click`: Click the left mouse button at a specified (x, y) pixel coordinate on the screen.
* `left_click_drag`: Click and drag the cursor to a specified (x, y) pixel coordinate on the screen.
* `right_click`: Click the right mouse button at a specified (x, y) pixel coordinate on the screen.
* `middle_click`: Click the middle mouse button at a specified (x, y) pixel coordinate on the screen.
* `double_click`: Double-click the left mouse button at a specified (x, y) pixel coordinate on the screen.
* `triple_click`: Triple-click the left mouse button at a specified (x, y) pixel coordinate on the screen (simulated as double-click since it's the closest action).
* `scroll`: Performs a scroll of the mouse scroll wheel.
* `hscroll`: Performs a horizontal scroll (mapped to regular scroll).
* `wait`: Wait specified seconds for the change to happen.
* `interact`: Resolve the blocking window by interacting with the user.
* `terminate`: Terminate the current task and report its completion status.
* `answer`: Answer a question.", "enum": ["key", "type", "mouse_move", "left_click", "left_click_drag", "right_click", "middle_click", "double_click", "triple_click", "scroll", "hscroll", "wait", "interact", "terminate", "answer"], "type": "string"}, "keys": {"description": "Required only by `action=key`.", "type": "array"}, "text": {"description": "Required only by `action=type`, `action=interact`, and `action=answer`.", "type": "string"}, "coordinate": {"description": "(x, y): The x (pixels from the left edge) and y (pixels from the top edge) coordinates to move the mouse to. Required only by `action=mouse_move` and `action=left_click_drag`.", "type": "array"}, "pixels": {"description": "The amount of scrolling to perform. Positive values scroll up, negative values scroll down. Required only by `action=scroll` and `action=hscroll`.", "type": "number"}, "time": {"description": "The seconds to wait. Required only by `action=wait`.", "type": "number"}, "status": {"description": "The status of the task. Required only by `action=terminate`.", "type": "string", "enum": ["success", "failure"]}}, "required": ["action"], "type": "object"}}}
</tools>

For each function call, return a json object with function name and arguments within <tool_call></tool_call> XML tags:
<tool_call>
{"name": <function-name>, "arguments": <args-json-object>}
</tool_call>

# Response format

Response format for every step:
1) Action: a short imperative describing what to do in the UI.
2) A single <tool_call>...</tool_call> block containing only the JSON: {"name": <function-name>, "arguments": <args-json-object>}.

Rules:
- Output exactly in the order: Action, <tool_call>.
- Be brief: one for Action.
- Do not output anything else outside those two parts.
- If finishing, use action=terminate in the tool call."""

# The first user message, as utils.py builds it; "None" when nothing came before.
INSTRUCTION = ("Please generate the next move according to the UI screenshot, instruction and previous actions.\n"
               "\n"
               "Instruction: {goal}\n"
               "\n"
               "Previous actions:\n"
               "{prev}")

ACTIONS = ("key", "type", "mouse_move", "left_click", "left_click_drag", "right_click", "middle_click",
           "double_click", "triple_click", "scroll", "hscroll", "wait", "interact", "terminate", "answer")

# Names the authors' parsers accept for an action, and a few more seen from
# models of this family.
ACTION_ALIASES = {
    "click": "left_click", "left_single": "left_click", "tap": "left_click", "leftclick": "left_click",
    "right click": "right_click", "right_single": "right_click", "rightclick": "right_click",
    "double click": "double_click", "left_double": "double_click", "doubleclick": "double_click",
    "triple click": "triple_click", "tripleclick": "triple_click",
    "middle click": "middle_click",
    "hotkey": "key", "press": "key", "keypress": "key", "key_press": "key", "press_key": "key",
    "drag": "left_click_drag", "left_drag": "left_click_drag",
    "move": "mouse_move", "hover": "mouse_move", "move_mouse": "mouse_move",
    "write": "type", "input": "type", "typing": "type", "type_text": "type",
    "sleep": "wait", "pause": "wait",
    "stop": "terminate", "done": "terminate", "finish": "terminate", "finished": "terminate",
    "call_user": "interact", "ask": "interact",
    "horizontal_scroll": "hscroll",
}

# Key names this model uses (pyautogui style) -> the names actions.validate
# accepts (see actions.COMBO_RE, MOD_NAMES, KEY_NAMES).
KEY_MAP = {
    "control": "ctrl", "ctl": "ctrl",
    "command": "cmd", "win": "cmd", "windows": "cmd", "super": "cmd", "meta": "cmd", "cmdormeta": "cmd",
    "option": "alt", "opt": "alt", "altleft": "alt", "altright": "alt",
    "ctrlleft": "ctrl", "ctrlright": "ctrl", "shiftleft": "shift", "shiftright": "shift",
    "enter": "return", "esc": "escape",
    "backspace": "delete", "delete": "forward_delete", "del": "forward_delete",
    "arrowleft": "left", "arrowright": "right", "arrowup": "up", "arrowdown": "down",
    "pgup": "pageup", "pgdn": "pagedown", "page_up": "pageup", "page_down": "pagedown",
    "spacebar": "space", " ": "space",
}
MODIFIERS = ("cmd", "ctrl", "alt", "shift", "fn")

# The one place ctrl becomes cmd. This model learnt these shortcuts on
# Windows/Linux, where they use ctrl; on a Mac the same shortcut uses cmd.
# Applies to ctrl+<key> and ctrl+shift+<key> only; any other ctrl combination
# (ctrl+tab, ctrl+alt+..., ctrl+left) is sent as written.
#   a select all  c copy   v paste   x cut    z undo (shift: redo)
#   s save        f find   n new     o open   w close window
#   q quit        t new tab          p print
CTRL_TO_CMD = frozenset("acvxzsfnowqtp")

SCROLL_CAP = 50          # actions.validate clamps dx/dy to this
DEFAULT_SCROLL = 5       # what the loop uses for one plain "scroll down"
DEFAULT_WAIT_S = 2.0     # the executors' default for `wait`


def is_owl(model_name: Optional[str], style: str = "auto") -> bool:
    """True for a GUI-Owl acting model: vision style "owl"/"guiowl", or
    "auto" and a model name that names it."""
    s = (style or "auto").strip().lower()
    if s in ("owl", "guiowl", "gui-owl"):
        return True
    if s != "auto":
        return False
    n = (model_name or "").lower()
    return "gui-owl" in n or "guiowl" in n or "gui_owl" in n


def request_extras() -> Dict[str, Any]:
    """Request fields the report recommends for this model (section 5)."""
    return {"temperature": 0, "top_p": 0.9, "max_tokens": 512}


# ---------------------------------------------------------------------------
# messages
# ---------------------------------------------------------------------------

def _image_part(image_b64: str, mime: str = "image/jpeg") -> Dict[str, Any]:
    return {"type": "image_url", "image_url": {"url": "data:%s;base64,%s" % (mime, image_b64)}}


def _turn_action(turn: Dict[str, Any]) -> str:
    a = turn.get("action")
    if isinstance(a, str) and a.strip():
        return " ".join(a.split())
    say = action_text(turn.get("reply") or "")
    return say or "(no action text)"


def instruction_text(goal: str, older: Sequence[Dict[str, Any]], note: Optional[str] = None,
                     guides: Union[None, str, Sequence[str]] = None) -> str:
    """The text of the first user message: the authors' instruction, the
    steps that are no longer shown with a picture, then the pilot's note and
    help lines, each under its own heading."""
    prev = "\n".join("Step %d: %s" % (i + 1, _turn_action(t)) for i, t in enumerate(older)) or "None"
    text = INSTRUCTION.format(goal=(goal or "").strip(), prev=prev)
    if note and note.strip():
        text += "\n\nNote from the controller:\n" + note.strip()
    if guides:
        lines = [guides] if isinstance(guides, str) else [str(g) for g in guides]
        lines = [l.strip() for l in lines if l and l.strip()]
        if lines:
            text += "\n\nHelp for this task:\n" + "\n".join(lines)
    return text


def messages(goal: str, history: Sequence[Dict[str, Any]], image_b64: str, note: Optional[str] = None,
             guides: Union[None, str, Sequence[str]] = None, max_image_turns: int = 3,
             mime: str = "image/jpeg") -> List[Dict[str, Any]]:
    """The chat messages for one step.

    `history` is the past turns, oldest first, each a dict with
    "reply" (the model's full raw reply), "action" (its Action: sentence) and
    optionally "image" (that turn's screenshot, base64 JPEG). The latest
    `max_image_turns` turns that carry a screenshot are replayed as
    user(image) + assistant(reply); every earlier turn becomes a
    "Step k: <Action text>" line. The instruction goes on the first user
    message, which carries the oldest replayed screenshot (or the current one
    when nothing is replayed)."""
    history = list(history or [])
    keep = 0
    n = max(0, int(max_image_turns or 0))
    while keep < n and keep < len(history) and history[len(history) - 1 - keep].get("image"):
        keep += 1
    older, shown = history[:len(history) - keep], history[len(history) - keep:]
    text = instruction_text(goal, older, note, guides)
    msgs = [{"role": "system", "content": SYSTEM}]  # type: List[Dict[str, Any]]
    first = True
    for t in shown:
        content = [_image_part(t["image"], mime)]
        if first:
            content.insert(0, {"type": "text", "text": text})
            first = False
        msgs.append({"role": "user", "content": content})
        msgs.append({"role": "assistant", "content": str(t.get("reply") or "")})
    content = [_image_part(image_b64, mime)]
    if first:
        content.insert(0, {"type": "text", "text": text})
    msgs.append({"role": "user", "content": content})
    return msgs


# ---------------------------------------------------------------------------
# parsing
# ---------------------------------------------------------------------------

_THINK = re.compile(r"<think(?:ing)?>.*?</think(?:ing)?>", re.S | re.I)
_ACTION_LINE = re.compile(r"(?:^|\n)\s*(?:\d\)\s*)?\**Action\**\s*:\s*(.*?)\s*(?=<tool_call>|\n|$)", re.I | re.S)
_OPEN = re.compile(r"<tool_call>", re.I)
_CLOSE = re.compile(r"</tool_call>", re.I)
_FENCE = re.compile(r"^```[A-Za-z]*\s*|\s*```$")


def action_text(reply: str) -> Optional[str]:
    """The sentence after "Action:", for the caption and the step lines."""
    m = _ACTION_LINE.search(_THINK.sub("", reply or ""))
    if not m:
        return None
    s = m.group(1).strip()
    return s or None


def _load(s: str) -> Any:
    """json, then Python literals, then JSON words as Python, then the same
    with up to three closing braces added (a reply cut off at the end)."""
    s = _FENCE.sub("", s.strip()).strip()
    i = s.find("{")
    if i < 0:
        return None
    s = s[i:]
    j = s.rfind("}")
    tries = [s[:j + 1]] if j >= 0 else []
    tries += [s + "}" * k for k in (1, 2, 3)]
    for t in tries:
        for fn in (json.loads, ast.literal_eval,
                   lambda x: ast.literal_eval(re.sub(r"\btrue\b", "True", re.sub(
                       r"\bfalse\b", "False", re.sub(r"\bnull\b", "None", x))))):
            try:
                v = fn(t)
            except (ValueError, SyntaxError, TypeError, MemoryError, RecursionError):
                continue
            if isinstance(v, dict):
                return v
    return None


def norm_action(name: Any) -> Optional[str]:
    if not isinstance(name, str):
        return None
    n = name.strip().strip("'\"`").lower()
    if n.startswith("computer_") and n != "computer_use":
        n = n[len("computer_"):]
    n = ACTION_ALIASES.get(n, ACTION_ALIASES.get(n.replace("_", " "), n))
    return n


def _args_of(obj: Dict[str, Any]) -> Optional[Dict[str, Any]]:
    """The argument dict of one call, nested ({"name", "arguments"}) or flat."""
    name = obj.get("name") if isinstance(obj.get("name"), str) else None
    args = obj.get("arguments", obj.get("parameters", obj.get("args")))
    if isinstance(args, str):
        args = _load(args)
    if isinstance(args, dict):
        args = dict(args)
    elif "action" in obj:
        args = {k: v for k, v in obj.items() if k not in ("name",)}
    else:
        return None
    if "action" not in args and name and name.lower() != "computer_use":
        args["action"] = name
    act = norm_action(args.get("action"))
    if not act:
        return None
    args["action"] = act
    return args


def parse(reply: str) -> Tuple[Optional[str], List[Dict[str, Any]]]:
    """(say, calls): the Action sentence (or None) and the argument dict of
    every <tool_call> block that parses, in order (the first is the step's
    action; the loop runs one). A missing closing tag takes the rest of the
    reply; with no tag at all, a bare {...} that names an action is accepted.
    Raises InvalidAction when nothing parses."""
    if not reply or not reply.strip():
        raise InvalidAction("empty reply")
    body = _THINK.sub("", reply)
    say = action_text(body)
    calls = []  # type: List[Dict[str, Any]]
    parts = _OPEN.split(body)
    if len(parts) > 1:
        for seg in parts[1:]:
            seg = _CLOSE.split(seg)[0]
            obj = _load(seg)
            args = _args_of(obj) if obj is not None else None
            if args is not None:
                calls.append(args)
    else:
        obj = _load(_CLOSE.sub("", body))
        args = _args_of(obj) if obj is not None else None
        if args is not None:
            calls.append(args)
    if not calls:
        raise InvalidAction("no tool_call in reply: %r" % body.strip()[:160])
    return say, calls


# ---------------------------------------------------------------------------
# conversion to the pilot's raw action dicts
# ---------------------------------------------------------------------------

_NUMS = re.compile(r"-?\d+(?:\.\d+)?")


def _xy(v: Any) -> Optional[Tuple[float, float]]:
    """A point given as [x, y], (x, y), [[x, y]], {"x", "y"} or "x, y"."""
    if isinstance(v, dict) and "x" in v and "y" in v:
        v = [v["x"], v["y"]]
    if isinstance(v, (list, tuple)) and len(v) == 1 and isinstance(v[0], (list, tuple, str)):
        v = v[0]
    if isinstance(v, str):
        v = _NUMS.findall(v)
    if isinstance(v, (list, tuple)) and len(v) >= 2:
        try:
            return float(v[0]), float(v[1])
        except (TypeError, ValueError):
            return None
    return None


def _point_of(args: Dict[str, Any]) -> Optional[Tuple[float, float]]:
    for k in ("coordinate", "coordinates", "coord", "point", "position", "start_box"):
        if k in args:
            p = _xy(args[k])
            if p is not None:
                return p
    if "x" in args and "y" in args:
        return _xy([args["x"], args["y"]])
    return None


def to_norm(x: float, y: float, frame_w: float = 0, frame_h: float = 0) -> Dict[str, float]:
    """Model 0..1000 (whole image) -> the pilot's 0..1000. The same space;
    clamped, with 1000 landing on the last pixel rather than one past it."""
    hi_x = 1000.0 * (frame_w - 1) / frame_w if frame_w and frame_w > 1 else 1000.0
    hi_y = 1000.0 * (frame_h - 1) / frame_h if frame_h and frame_h > 1 else 1000.0
    return {"x": round(max(0.0, min(hi_x, float(x))), 1), "y": round(max(0.0, min(hi_y, float(y))), 1)}


def _key_items(v: Any) -> List[str]:
    """`keys` as a list, a "+"/space joined string, or polluted text such as
    "keys=['ctrl'" -> clean lower-case names."""
    if isinstance(v, (list, tuple)):
        raw = []  # type: List[str]
        for x in v:
            raw.extend(_key_items(x) if isinstance(x, (list, tuple)) else _split_keys(str(x)))
        return raw
    if isinstance(v, str):
        return _split_keys(v)
    return []


def _split_keys(s: str) -> List[str]:
    s = re.sub(r"^\s*keys?\s*=\s*", "", s.strip(), flags=re.I)
    s = s.strip().strip("[](){}").strip()
    if len(s) == 1:
        return [s.lower()] if s.strip() else ["space"]
    out = []
    for p in re.split(r"\s*\+\s*|\s*,\s*|\s+", s):
        p = p.strip().strip("[](){}'\"` ").lower()
        if p:
            out.append(p)
    if not out and "+" in s:
        out = ["+"]
    return out


def combo_of(keys: Any) -> str:
    """The pilot's "+"-joined combo for this model's key list, with key names
    the pilot accepts and the ctrl -> cmd shortcuts of CTRL_TO_CMD applied."""
    names = [KEY_MAP.get(k, k) for k in _key_items(keys)]
    mods = [k for k in names if k in MODIFIERS]
    rest = [k for k in names if k not in MODIFIERS]
    mods = [m for i, m in enumerate(mods) if m not in mods[:i]]
    if len(rest) == 1 and rest[0] in CTRL_TO_CMD and "ctrl" in mods and \
            set(mods) <= {"ctrl", "shift"}:
        mods = ["cmd" if m == "ctrl" else m for m in mods]
    return "+".join(mods + rest)


def _num(v: Any, default: float) -> float:
    if isinstance(v, bool):
        return default
    try:
        return float(v)
    except (TypeError, ValueError):
        m = _NUMS.search(str(v)) if v is not None else None
        return float(m.group(0)) if m else default


def _reject(name: str, why: str) -> Dict[str, Any]:
    # actions.validate turns this into InvalidAction carrying the reason
    return {"do": "_rejected", "text": name, "why": why}


def convert(calls: Sequence[Dict[str, Any]], frame_w: float, frame_h: float,
            pointer: Optional[Tuple[float, float]] = None,
            say: Optional[str] = None) -> List[Dict[str, Any]]:
    """GUI-Owl calls (see parse) -> the loop's raw action dicts, with points in
    the pilot's 0..1000 space as {"x", "y"} (what tars.convert_actions yields).

    `pointer` is where the cursor is now, in that same space, or None when
    unknown; left_click_drag starts there, and a click without a coordinate
    clicks there. The pointer is followed through the calls in order.
    `say` (the Action sentence) becomes the summary of terminate/answer."""
    out = []  # type: List[Dict[str, Any]]
    ptr = tuple(pointer) if pointer is not None else None
    for c in calls:
        if not isinstance(c, dict):
            continue
        act = norm_action(c.get("action")) or ""
        pt = _point_of(c)
        tgt = to_norm(pt[0], pt[1], frame_w, frame_h) if pt is not None else None
        if act in ("left_click", "middle_click", "double_click", "triple_click", "right_click"):
            if tgt is None and ptr is not None:
                tgt = {"x": float(ptr[0]), "y": float(ptr[1])}
            if tgt is None:
                out.append(_reject(act, "a click needs a coordinate"))
                continue
            do = {"right_click": "right_click", "double_click": "double_click",
                  "triple_click": "double_click"}.get(act, "click")
            out.append({"do": do, "target": tgt})
        elif act == "mouse_move":
            if tgt is None:
                out.append(_reject(act, "mouse_move needs a coordinate"))
                continue
            # the pilot has no plain move: a short pause, and the caller keeps
            # the point (pointer_after) for a following left_click_drag
            out.append({"do": "wait", "ms": 200, "summary": "pointer to %g,%g" % (tgt["x"], tgt["y"])})
        elif act == "left_click_drag":
            if tgt is None:
                out.append(_reject(act, "left_click_drag needs the coordinate to drag to"))
                continue
            if ptr is None:
                out.append(_reject(act, "a drag starts where the pointer is, and its position is not "
                                        "known: use mouse_move to the start point first"))
                continue
            out.append({"do": "drag", "target": {"x": float(ptr[0]), "y": float(ptr[1])}, "to": tgt})
        elif act == "type":
            t = c.get("text", c.get("content"))
            if not isinstance(t, str) or t == "":
                out.append(_reject(act, "type needs text"))
                continue
            out.append({"do": "type", "text": t})
        elif act == "key":
            combo = combo_of(c.get("keys", c.get("key", c.get("text"))))
            if not combo:
                out.append(_reject(act, "key needs keys"))
                continue
            out.append({"do": "key", "combo": combo})
        elif act in ("scroll", "hscroll"):
            # the model: positive scrolls up (hscroll: left); the pilot: positive dy is down, dx right
            px = _num(c.get("pixels", c.get("amount", c.get("clicks"))), 0.0)
            n = int(round(-px)) if px else 0
            if n == 0:
                d = str(c.get("direction", "")).lower()
                n = {"up": -DEFAULT_SCROLL, "left": -DEFAULT_SCROLL}.get(d, DEFAULT_SCROLL)
            n = max(-SCROLL_CAP, min(SCROLL_CAP, n))
            a = {"do": "scroll", "dx": n if act == "hscroll" else 0, "dy": 0 if act == "hscroll" else n}
            if tgt is not None:
                a["target"] = tgt
            out.append(a)
        elif act == "wait":
            s = _num(c.get("time", c.get("seconds", c.get("duration"))), DEFAULT_WAIT_S)
            out.append({"do": "wait", "ms": int(max(0.0, s) * 1000)})
        elif act == "terminate":
            st = str(c.get("status", "success")).strip().lower()
            if st in ("failure", "fail", "failed", "error"):
                # as tars maps call_user: the person decides, the task is not marked done
                q = "I could not finish this. What should I do?"
                if say:
                    q = "I could not finish this (%s). What should I do?" % say.rstrip(". ")
                out.append({"do": "ask", "question": q})
            else:
                out.append({"do": "done", "summary": say or "Done."})
        elif act == "answer":
            t = c.get("text", c.get("content"))
            out.append({"do": "done", "summary": t if isinstance(t, str) and t.strip() else (say or "Done.")})
        elif act == "interact":
            t = c.get("text", c.get("content"))
            q = t if isinstance(t, str) and t.strip() else (say or "I need your help to go on.")
            out.append({"do": "ask", "question": q})
        else:
            out.append(_reject(str(c.get("action"))[:40], "not an action of this model"))
            continue
        ptr = pointer_after([c], ptr, frame_w, frame_h)
    return out


def pointer_after(calls: Sequence[Dict[str, Any]], pointer: Optional[Tuple[float, float]] = None,
                  frame_w: float = 0, frame_h: float = 0) -> Optional[Tuple[float, float]]:
    """Where the cursor is after these calls, in the pilot's 0..1000 space,
    for the next step's left_click_drag. Unknown stays None."""
    ptr = tuple(pointer) if pointer is not None else None
    for c in calls:
        if not isinstance(c, dict):
            continue
        act = norm_action(c.get("action")) or ""
        if act in ("left_click", "middle_click", "double_click", "triple_click", "right_click",
                   "mouse_move", "left_click_drag", "scroll", "hscroll"):
            pt = _point_of(c)
            if pt is not None:
                n = to_norm(pt[0], pt[1], frame_w, frame_h)
                ptr = (n["x"], n["y"])
    return ptr
