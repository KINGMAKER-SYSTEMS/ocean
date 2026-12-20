"""Adapter for UI-TARS style screen models.

These models decide from a screenshot alone and answer in their own format::

    Thought: the Save button is at the bottom right.
    Action: click(start_box='(912,640)')

The coordinates are pixels in the image *as the model server resized it*, not
in the image we sent, so they have to be mapped back before use. The resize is
the Qwen2-VL rule: both sides become multiples of 28 and the pixel count is
clamped to a range. The range is a property of the serving build, so it is
configurable (Config.tars_min_image_tokens / tars_max_image_tokens, in 28x28
patches); the defaults are what was measured on the build this was written
against, where 1920x1080 became 1680x924 and 1280x720 became 1288x728.
"""

import math
from typing import Any, Dict, List, Optional, Tuple

PATCH = 28

TEMPLATE = """You are a GUI agent on macOS. You are given a task and your action history, with a screenshot. You need to perform the next action to complete the task.

## Output Format
```
Thought: ...
Action: ...
```

## Action Space

click(start_box='(x1,y1)')
left_double(start_box='(x1,y1)')
right_single(start_box='(x1,y1)')
drag(start_box='(x1,y1)', end_box='(x3,y3)')
hotkey(key='')
type(content='') #If you want to submit your input, use "\\n" at the end of `content`.
scroll(start_box='(x1,y1)', direction='down or up or right or left')
wait() #Sleep and take a screenshot to check for any changes.
finished(content='xxx')
call_user(content='xxx') #Ask the person when the task cannot go on without them.

## Note
- Use English in `Thought` part.
- Keep `Thought` to one short sentence naming the target element, then give exactly one action.
- Hotkeys use macOS names separated by spaces, for example hotkey(key='cmd s').

## User Instruction
{instruction}
"""


def is_tars(model_name: Optional[str], style: str = "auto") -> bool:
    if style == "tars":
        return True
    if style == "generic":
        return False
    return "tars" in (model_name or "").lower()


def smart_resize(height: int, width: int, min_tokens: int = 1024, max_tokens: int = 2048,
                 factor: int = PATCH) -> Tuple[int, int]:
    """The size (height, width) the server resizes an image to before the
    model sees it. `min_tokens` / `max_tokens` are in factor x factor patches."""
    height, width = max(1, int(height)), max(1, int(width))
    min_pixels = min_tokens * factor * factor
    max_pixels = max_tokens * factor * factor
    h_bar = max(factor, int(round(height / float(factor))) * factor)
    w_bar = max(factor, int(round(width / float(factor))) * factor)
    if h_bar * w_bar > max_pixels:
        beta = math.sqrt((height * width) / float(max_pixels))
        h_bar = max(factor, int(math.floor(height / beta / factor)) * factor)
        w_bar = max(factor, int(math.floor(width / beta / factor)) * factor)
    elif h_bar * w_bar < min_pixels:
        beta = math.sqrt(min_pixels / float(height * width))
        h_bar = int(math.ceil(height * beta / factor)) * factor
        w_bar = int(math.ceil(width * beta / factor)) * factor
    return h_bar, w_bar


def to_normalised(x: float, y: float, width: int, height: int, min_tokens: int = 1024,
                  max_tokens: int = 2048) -> Tuple[float, float]:
    """Model pixel coordinates -> the pilot's 0..1000 coordinates of the image
    that was sent (`width` x `height`)."""
    h_r, w_r = smart_resize(height, width, min_tokens, max_tokens)
    nx = max(0.0, min(1000.0, float(x) / w_r * 1000.0))
    ny = max(0.0, min(1000.0, float(y) / h_r * 1000.0))
    return nx, ny


def convert_actions(acts: List[Dict[str, Any]], width: int, height: int, min_tokens: int = 1024,
                    max_tokens: int = 2048) -> List[Dict[str, Any]]:
    """Map every point in parsed UI-TARS actions (see actions.parse_uitars)
    from model pixels to 0..1000."""
    out = []
    for a in acts:
        a = dict(a)
        for key in ("target", "to"):
            pt = a.get(key)
            if isinstance(pt, dict) and "x" in pt and "y" in pt:
                nx, ny = to_normalised(pt["x"], pt["y"], width, height, min_tokens, max_tokens)
                a[key] = {"x": round(nx, 1), "y": round(ny, 1)}
        out.append(a)
    return out


def thought_of(text: str) -> Optional[str]:
    """The model's one-line thought, for the caption."""
    for line in (text or "").splitlines():
        line = line.strip()
        if line.lower().startswith("thought:"):
            t = line[len("thought:"):].strip()
            return t or None
    return None


def messages(goal_text: str, recent: List[str], image_b64: str,
             note: Optional[str] = None) -> List[Dict[str, Any]]:
    """One user turn: the documented template with the task, the recent
    actions as text, and the current screenshot."""
    instruction = goal_text.strip()
    if recent:
        instruction += "\n\n## Action History\n" + "\n".join("- " + r for r in recent[-6:])
    if note:
        instruction += "\n\n## Note from the controller\n" + note
    text = TEMPLATE.format(instruction=instruction)
    return [{"role": "user", "content": [
        {"type": "text", "text": text},
        {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64," + image_b64}}]}]
