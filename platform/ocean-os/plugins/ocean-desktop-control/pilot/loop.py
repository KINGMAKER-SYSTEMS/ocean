"""The pilot loop and state machine (PILOT.md).

One worker thread runs tasks. Everything that can interrupt it (an utterance,
stop, the user's own mouse or keyboard) bumps a monotonically increasing epoch;
an action planned under an older epoch is dropped, never replayed. Every input
request to the helper goes through a guard that checks the epoch and the stop
latch immediately before it is written."""

import base64
import collections
import hashlib
import json
import math
import os
import queue
import re
import threading
import time
import urllib.parse
import uuid
from typing import Any, Callable, Deque, Dict, List, Optional, Tuple

from . import prompts
from . import owl, tars
from .actions import installed_app_names
from .actions import (Action, InvalidAction, execute, ground, parse_reply, parse_uitars,
                      split_reply, validate, why_not_a_command, working_of)
from . import discover
from . import guide
from . import grounders
from . import menus as menu_names
from . import notebook as notes_mod
from . import skills as skills_mod
from .deskd_client import (BadRequest, DeskdError, DeskdGone, DeskdTimeout, NotFound,
                           NotPermitted, SecureInput, Stopped, SystemPrompt, UserActive)
from .instant import installed_apps, instant_command
from .journal import Journal
from .memory import Memory
from .model import ModelCall, ModelCancelled, ModelClient, ModelError, ModelTimeout, ModelUnavailable
from .observe import (DIALOG_SUBROLES, READABLE_ROLES, ROW_ROLES, WINDOW_BUTTON_SUBROLES, Candidate, Frame, Observation, NOTHING_CHANGED, changes_between, find_named, items_of,
                      match_candidate, observe, short_role,
                      one_line, same_element)
from .places import FILE_PANEL_BUTTONS, PlaceIndex, file_panel, resolve_place
from . import panels
from . import search as file_search
from .risk import (ORDER, bare_site, canon_combo, classify, host_was_asked_for, is_nav_combo, is_return_combo,
                   is_shell, review_text, web_host, trashes_open_file)

def _norm_title(s: str) -> str:
    return re.sub(r"\s+", " ", (s or "")).strip().casefold()


_TERMINAL_ASKED = re.compile(r"\b(terminal|shell|command[ -]?line|console|iterm|zsh|bash|script)\b", re.I)


def terminal_unasked(a: Action, ob: Optional[Observation], asked: str) -> bool:
    """Typing at a shell prompt when nothing the person said mentions one.
    The text would sit at the prompt for their next Return, so it is theirs
    to allow even without the Return."""
    return a.do == "type" and is_shell(ob) and not _TERMINAL_ASKED.search(asked or "")

# Actions that can land on a point; a point with no element under it in the
# snapshot is resolved with the helper's ax_at before it is classified.
POINTER_KINDS = frozenset(["press", "click", "double_click", "right_click", "type", "drag"])
SELECT_ALL = canon_combo("cmd+a")
_EDIT_KEYS = frozenset(canon_combo(k) for k in ("delete", "forward_delete", "cmd+delete", "cmd+v", "cmd+x"))
_ASKED_PANEL = re.compile(r"^key cmd\+(?:shift\+|alt\+)*[so] -> ok")
# After select-all, these replace or remove everything selected.
REPLACE_KEYS = frozenset(canon_combo(k) for k in ("delete", "forwarddelete", "forward_delete", "cmd+x", "cmd+v"))
ANSWER_SHORT = 220      # an answer up to this long is a caption, a longer one a text file
STEPS_THROUGH = frozenset(["down", "up", "left", "right", "tab", "shift+tab", "pagedown", "pageup", "space"])   # each goes one on
STEP_MAX = 40
HOLD_IT = re.compile(r"^\W*(?:no|nope|wait|don'?t|do not|not (?:that|there|this)|hold|undo|go back|oh no|whoa)\b", re.I)   # halt first, then ask why
ASIDE = "That was not for me."
TALK_KEPT = 8          # requests of this conversation the next one is told about
OVERHEAD_KEEP = 1000   # cycle overhead samples kept for the session (500 per task)

STOP_WORDS = {"stop", "stop it", "stop now", "halt", "abort", "emergency stop", "stop stop"}
PAUSE_WORDS = {"pause", "wait", "hold on", "hold", "hang on", "one sec", "one second",
               "wait a second", "wait a sec", "just a sec"}
CONTINUE_WORDS = {"continue", "go on", "carry on", "keep going", "go ahead", "resume"}
YES_WORDS = {"yes", "approve", "allow", "yes do it", "do it", "confirm", "yep", "yeah",
             "ok", "okay", "sure", "go for it", "approved"}
NO_WORDS = {"no", "deny", "don't", "dont", "do not", "nope", "denied", "don't do it"}
CANCEL_WORDS = {"cancel", "never mind", "nevermind", "forget it", "cancel that", "cancel it"}


def _norm_words(text: str) -> str:
    t = text.lower().strip()
    t = re.sub(r"[^\w\s']", " ", t)
    return " ".join(t.split())


class PilotError(Exception):
    def __init__(self, code: str, message: str = ""):
        super().__init__(message or code)
        self.code = code
        self.message = message or code


class Abandon(Exception):
    def __init__(self, reason: str):
        super().__init__(reason)
        self.reason = reason


def _fail_note(a, e, how: str) -> str:
    """What a step that did not run tells the planner."""
    if a.do == "select" and getattr(e, "code", "") == "ambiguous":
        return ('%s was not run: those words are there more than once. Say which one with a number after '
                'them: select "%s" 2 is the second place they are.' % (a.describe(), one_line(a.text or "", 40)))
    return "That action %s (%s)." % (how, one_line(e, 200))


def _row_names(ob: Observation) -> Dict[str, int]:
    out = {}   # type: Dict[str, int]
    for c in ob.candidates:
        if c.role in ROW_ROLES and c.label:
            n = c.label.split(" | ")[0]
            out[n] = out.get(n, 0) + 1
    return out


def _drag_names(a, cand: Optional[Candidate], ob: Observation) -> Optional[Dict[str, Any]]:
    """A row dragged onto another row is a drag and drop that should take the
    row (and every row selected with it) out of this list. What to look for
    on the next look; None for any other drag."""
    if a.do != "drag" or not isinstance(a.to, int) or cand is None or cand.role not in ROW_ROLES:
        return None
    dest = ob.by_idx.get(a.to)
    if dest is None or dest.role not in ROW_ROLES or dest.id == cand.id or not cand.label or not dest.label:
        return None
    rows = [c for c in ob.candidates if c.role in ROW_ROLES and c.selected and c.label] if cand.selected else [cand]
    names = []   # type: List[str]
    for c in rows:
        n = c.label.split(" | ")[0]
        if n not in names:
            names.append(n)
    return {"names": names, "before": _row_names(ob), "dest": dest.label.split(" | ")[0],
            "window": ob.window.get("title") if isinstance(ob.window, dict) else None}


def _window_moved(wc, ob: Observation) -> Optional[str]:
    """One plain line when a drag moved the window itself instead of something in it. Live, a planner that
    meant to select part of a recording dragged the player's window across the screen four times, and off it."""
    w = ob.window if isinstance(ob.window, dict) else {}
    title, fr = wc
    now = list(w.get("frame") or [])
    if w.get("title") != title or len(fr) != 4 or len(now) != 4:
        return None
    dx, dy = now[0] - fr[0], now[1] - fr[1]
    if max(abs(dx), abs(dy)) < 4 or abs(now[2] - fr[2]) > 2 or abs(now[3] - fr[3]) > 2:
        return None
    return ("Your drag moved the window itself (%+d across, %+d down) and changed nothing inside it: the place you "
            "dragged from is not a control. Do not drag there again. Places from earlier looks moved with the window: "
            "look again before using one." % (round(dx), round(dy)))


def _only_picks(ob: Observation, raw: Dict[str, Any]) -> bool:
    """Whether a press or click only picks something out or works the window itself: a row, a page
    in a list of pages, a line of text, the close button. None of these changes the file."""
    if raw.get("do") not in ("press", "click", "double_click") or not isinstance(raw.get("target"), int):
        return False
    c = ob.by_idx.get(raw["target"])
    return c is not None and (c.role in ROW_ROLES or c.role in ("AXCell", "AXStaticText")
                              or c.subrole in WINDOW_BUTTON_SUBROLES)


_EDIT_WORD = re.compile(r"^(?:insert|delete|remove|rotate|crop|flip|paste|cut|adjust|resize|replace|move|add|trim|clear)\b", re.I)
_LOOK_MENUS = frozenset(["apple", "file", "view", "window", "go", "help", "history", "bookmarks"])


def _edits(ob: Observation, raw: Dict[str, Any]) -> bool:
    """Whether a command changes what is in the open file, as far as its own words say: used for a
    file that is only to be read, where pressing, finding, selecting and copying are all ordinary."""
    do = raw.get("do")
    c = ob.by_idx.get(raw["target"]) if isinstance(raw.get("target"), int) else None
    f = c or ob.focused()
    if do == "type":
        return f is not None and f.role == "AXTextArea"
    if do == "drag":
        return c is not None and (c.role in ROW_ROLES or c.role in ("AXCell", "AXStaticText", "AXImage")) \
            and isinstance(raw.get("to"), int)
    if do == "key":
        in_field = f is not None and f.is_text and f.role != "AXTextArea"
        return canon_combo(str(raw.get("combo") or "")) in _EDIT_KEYS and not in_field
    if do == "menu":
        p = [str(x).strip() for x in raw.get("path") or []]
        return bool(p) and p[0].lower() not in _LOOK_MENUS and any(_EDIT_WORD.match(x) for x in p[1:] or p)
    return do in ("press", "click") and c is not None and c.role in ("AXButton", "AXMenuItem") and \
        bool(_EDIT_WORD.match((c.label or "").strip()))


def _front_file(ob: Observation) -> Optional[str]:
    """The path of the file the front window has open, or None (no file, a folder, a web page)."""
    d = one_line((ob.window or {}).get("document"), 1000) if isinstance(ob.window, dict) else ""
    if d.startswith("file://"):
        d = urllib.parse.unquote(d[7:])
    d = os.path.expanduser(d)
    return d if d.startswith("/") and os.path.isfile(d) else None


def _drag_outcome(dc: Dict[str, Any], ob: Observation) -> Optional[str]:
    """One plain line on whether the rows that were dragged left the list."""
    if (ob.window.get("title") if isinstance(ob.window, dict) else None) != dc.get("window"):
        return None
    now, before = _row_names(ob), dc.get("before") or {}
    still = [n for n in dc["names"] if now.get(n, 0) >= before.get(n, 1)]
    moved = [n for n in dc["names"] if n not in still]

    def listed(ns):
        return ", ".join('"%s"' % one_line(n, 40) for n in ns[:4]) + (" and %d more" % (len(ns) - 4) if len(ns) > 4 else "")
    if moved and not still:
        return ('Your drag worked: %s left this list, dropped on "%s". That move is done: do not repeat it.'
                % (listed(moved), one_line(dc["dest"], 40)))
    if moved:
        return ('Your drag moved %s onto "%s", but %s still in this list.'
                % (listed(moved), one_line(dc["dest"], 40), listed(still) + (" is" if len(still) == 1 else " are")))
    return ('Your drag moved nothing: %s still in this list.'
            % (listed(still) + (" is" if len(still) == 1 else " are")))


class Task(object):
    def __init__(self, goal: str, source: str, turn_id: str, t_heard: float,
                 parent: Optional[str] = None, context: Optional[str] = None):
        self.id = time.strftime("%Y%m%d-%H%M%S") + "-" + uuid.uuid4().hex[:6]
        self.goal = goal
        self.source = source
        self.turn_id = turn_id
        self.parent = parent
        self.context = context
        self.corrections = []      # type: List[str]
        self.started = time.time()
        self.t0 = t_heard          # monotonic time the instruction arrived
        self.steps = 0             # input actions attempted
        self.captured = False
        self.finished = 0          # step events emitted (finished, ok or not)
        self.cycles = 0
        self.first_action_ms = None  # type: Optional[float]
        self.recent = []           # type: List[str]
        self.owl_turns = []        # type: List[Dict[str, Any]]   # acting screen model: its reply, sentence and picture per step
        self.owl_pointer = None    # where that model's last pointer action left the cursor, 0..1000
        self.notes = []            # type: List[str]
        self.prev_signature = None
        self.prev_items = None       # what the look the planner last saw showed (observe.items_of)
        self.saw = collections.OrderedDict()   # "App: window, what was looked for" -> what the look showed, newest last
        self.seen_text = collections.OrderedDict()   # "App: window" -> the main text it showed, newest last
        self.found = set()           # find questions already answered in this task
        self.search_hits = {}        # type: Dict[str, list]   # what a search for these words has found so far
        self.recalled_for = set()    # apps whose notes were already shown in this task
        self.guided_for = set()      # apps whose help book was already asked about this goal
        self.guides = collections.OrderedDict()   # what the help books said: app or question -> marked lines
        self.recalled = []           # ids of the notebook notes shown
        self.force_vision = False
        self.last_key = None
        self.just_selected = False  # the last step that ran was select-all
        self.plan_ready = None      # type: Optional[Dict[str, Any]]  a plan that landed after the first steps began
        self.plan_said = 0          # how much the person had added when it was asked for
        self.trash_told = False     # told once that a command trashes the open file, not the selection
        self.stuck_on = None        # a first command that did nothing twice already, until its reply is complete
        self.same = 0
        self.think_next = False    # let the model reason on the next plan call (stuck)
        self.thought = 0           # plan calls made with reasoning on
        self.declined_again = 0    # times a step the person declined was sent again
        self.looked = None         # type: Optional[str]   # what the last `look` saw, shown again for a few turns
        self.looked_ttl = 0
        self.look_shot = None      # type: Optional[Tuple[str, str, Any]]  # the picture as last seen: (jpeg, digest, app pid)
        self.look_steps = 0        # steps taken when it was seen
        self.pic_watch = 0         # planner turns left in which a step's effect on that picture is checked
        self.pic_moved = None      # type: Optional[bool]  # that picture is not as it was a turn ago (None: not compared)
        self.pic_sent = False      # the planner's last request had the front window's picture in it
        self.last_chance = False   # one reasoned turn was given instead of asking the person (reset by a step that runs)
        self.pic_diffs = 0         # before-and-after questions put to the screen model in this task
        self.menu_state = None     # type: Optional[Dict[str, Any]]  # the front app's menus as last read (menus.state)
        self.outline = None        # type: Optional[List[str]]   # the plan thought through before the first step
        self.planned = False       # that was tried (once per task, whatever came of it)
        self.keys = []             # type: List[str]  recent action keys, for the loop guard
        self.places = {}           # type: Dict[str, str]  "App window 'Title'" -> path
        self.goto_misses = 0       # goto commands in a row that found no such folder
        self.saved_seen = set()    # documents this task has been told are saved
        self.seeded = False        # other apps' window locations noted once, before the first look
        self.instant = None        # rule name, once the request was answered without the planner
        self.invalid = 0
        self.said_first = goal     # the request as it was said, before any correction is merged into it
        self.skills = []           # type: List[Tuple[str, str]]  # know-how picked for this request
        self.skills_ready = None   # type: Optional[threading.Event]
        self.steering = 0          # things said while it works that are still being understood
        self.goal_rev = self.sent_rev = 0       # the goal as it is, and as the planner last saw it
        self.for_me = None         # type: Optional[threading.Event]  # whether the request was meant for the assistant
        self.aside = False
        self.dead = {}             # type: Dict[str, str]  # moves that led nowhere in this task, by key: not run again
        self.dead_hits = 0         # times one of them was sent again
        self.stepped = 0           # arrow keys and the like that did move something
        self.stuck_key = None      # type: Optional[str]
        self.skip_think = 0      # the last thought used up its room and said nothing: answer plainly now
        self.rejected = {}          # type: Dict[str, int]  # commands turned down as impossible, and how often
        self.last_invalid = None   # type: Optional[str]   # the last reply that had no command, to spot it sent again
        self.unread_reply = None   # type: Optional[str]   # a reply with no command, shown back once so it can be put right
        self.to_write = None       # words the goal asks to have written -> whether they were typed or seen (_wrote)
        self.done_checked = False  # a long task's "done" is checked against the goal once
        self.done_unwritten = False  # told once that words it was asked to write were never typed
        self.done_untouched = False    # a "done" sent before anything was done has been questioned
        self.done_missing = 0      # times a "done" was refused for naming a file that is not there
        self.last_look = ""        # the look the planner was last shown, for the second pass on a reply with no command
        self.restated = 0
        self.said = []             # type: List[str]   # the planner's own remarks, carried as its working memory
        self.working = None        # type: Optional[str]   # what it last worked out on paper before a command
        self.panel_commit = None   # type: Optional[Dict[str, Any]]   # a Save / Export just pressed in a file panel
        self.keep = {}             # path of a file open here from before the task -> what happens to it (_ask_keep)
        self.panel_places = set()  # folders a panel was in that the planner was told this task had not used
        self.panel_told = 0        # times the planner was told the panel is in another folder of the same name
        self.acted = []            # type: List[Tuple[str, str]]   # each action that ran: its key, and the screen it was chosen on
        self.repeat_warned = 0
        self.declined = 0          # reviews the person said no to in this task
        self.declined_what = []    # type: List[str]  # those actions, as they were described
        self.declined_ctl = set()  # the controls they would have pressed, as (role, name): a no is to the control
        self.look_cache = {}       # type: Dict[Tuple[str, str, str], Tuple[list, str, Optional[list]]]  # an unchanged picture, asked again
        self.held_back = None      # type: Optional[Tuple[str, int]]  a risky step held back mid-reply, and in which cycle
        self.drag_check = None     # type: Optional[Dict[str, Any]]  rows a drag and drop should have moved
        self.win_check = None      # (title, frame) of the window in front before a drag, to tell if the drag moved it
        self.model_failures = 0
        self.model_answered = False  # the model has replied at least once in this task
        self.refusals = 0
        self.waiting_answer = False
        self.plan = None
        self.prefix_hash = None
        self.ack_ms = None
        self.state = "running"
        self.last_obs_summary = None
        self.overhead_ms = collections.deque(maxlen=OVERHEAD_KEEP // 2)  # type: Deque[float]


class Review(object):
    def __init__(self, task_id, title, detail, risk, timeout_ms):
        self.task_id = task_id
        self.title = title
        self.detail = detail
        self.risk = risk
        self.timeout_ms = timeout_ms
        self.opened = time.time()
        self.event = threading.Event()
        self.decision = None   # type: Optional[str]
        self.via = None        # type: Optional[str]
        self.user_input = 0    # the person's own input events seen while the card was open

    def resolve(self, decision: str, via: str) -> bool:
        if self.event.is_set():
            return False
        self.decision, self.via = decision, via
        self.event.set()
        return True

    def public(self):
        return {"task_id": self.task_id, "title": self.title, "detail": self.detail,
                "risk": self.risk, "opened": self.opened, "timeout_ms": self.timeout_ms}


class Pilot(object):
    def __init__(self, cfg, deskd, planner: Optional[ModelClient], vision: Optional[ModelClient] = None,
                 journal: Optional[Journal] = None):
        self.cfg = cfg
        self.deskd = deskd
        self.planner = planner
        self.vision = vision
        self.sight = None    # type: Optional[ModelClient]  # points at things the element list cannot show
        self.backup_sight = None    # type: Optional[ModelClient]  # answers a look when the main eyes are slow
        self.journal = journal or Journal(cfg.state_dir)
        self.session_id = uuid.uuid4().hex[:12]
        self._lock = threading.RLock()
        self._cv = threading.Condition(self._lock)
        self._listeners = []  # type: List[Callable[[Dict[str, Any]], None]]
        self.state = "idle"
        self.epoch = 0
        self._bump_reason = None
        self._bump_t = 0.0
        self._inbox = collections.deque()  # type: Deque[Dict[str, Any]]
        self.task = None  # type: Optional[Task]
        self._last_task = None  # type: Optional[Task]
        self._steer_lock = threading.Lock()
        self._talk = collections.deque(maxlen=TALK_KEPT)   # what was asked in this session and how each ended
        self._last_task_end = 0.0
        self.stopped = False
        self.stopped_by = None
        self._manual_pause = False
        self._user_paused = False
        self._pause_kind = None    # what the person last did that paused the task: move, mouse, key, scroll
        self._pause_kind_t = 0.0
        self._last_user_input = -1e9  # monotonic can start near 0 on macOS
        self._review = None  # type: Optional[Review]
        self._call = None    # type: Optional[ModelCall]
        self._plan_call = None    # type: Optional[ModelCall]  the plan being thought of beside the first steps
        self._speaking = False
        self._listening = False
        self.last_error = None
        self._shutdown = threading.Event()
        # This Mac's folder names, read in the background (see places.PlaceIndex).
        self.place_index = PlaceIndex(cfg.place_roots) if (cfg.place_index and cfg.place_search) else None
        self._turns = 0
        self._worker = None
        self.hello = {}
        self.guard_ms = 700
        self.display_frame = None  # type: Optional[Frame]
        self._planner_no_images = False
        self._tars_call = False
        self._owl_call = False
        self._batch_focus = None
        self._menu_names = {}  # type: Dict[Any, List[str]]   # pid -> menu names, read once
        self._commands = {}    # type: Dict[Any, Any]         # pid -> discover.Index of the app's menu commands
        # What earlier tasks on this Mac taught. It lives under the state
        # folder and must never break a task: any failure turns it off.
        self.memory = Memory(cfg.memory_file) if cfg.memory_file else None
        self.skills = skills_mod.load(cfg.skills_dirs) if cfg.skills_dirs else []
        self.notebook = None
        if cfg.notebook and cfg.state_dir:
            try:
                self.notebook = notes_mod.Notebook(os.path.join(cfg.state_dir, "notebook"))
            except (OSError, ValueError):
                self.notebook = None
        # This Mac's own help books (helpbook.py): how an app does a task, in
        # the words of its manual. An aid like the notebook: any failure
        # turns it off, and what it says never changes what needs review.
        self.help = None
        if cfg.help_lookup and cfg.state_dir:
            try:
                from . import helpbook
                self.help = helpbook.HelpBooks(os.path.join(cfg.state_dir, "help"), fetch=cfg.help_fetch)
            except Exception:
                self.help = None
        self._batch_moved = False
        self._batch_typed_into = None   # type: Optional[Candidate]
        self._batch_prev = None         # type: Optional[str]
        self._batch_clicked = None      # type: Optional[Candidate]
        self._all_selected = False
        self.overhead_ms = collections.deque(maxlen=OVERHEAD_KEEP)  # type: Deque[float]

    # ------------------------------------------------------------------
    # lifecycle
    # ------------------------------------------------------------------
    def start(self) -> "Pilot":
        self.deskd.add_listener(self._on_deskd_event)
        try:
            self.hello = self.deskd.call("hello", {}, timeout=5.0) or {}
        except DeskdError as e:
            self.hello = {}
            self._set_error("deskd hello failed: %s" % e)
        self.guard_ms = int(self.hello.get("guard_ms") or 700)
        for d in self.hello.get("displays") or []:
            if d.get("main") or self.display_frame is None:
                self.display_frame = Frame.from_display(d)
        try:
            st = self.deskd.call("state", {}, timeout=3.0) or {}
            if st.get("stopped"):
                self.stopped = True
                self.stopped_by = st.get("stop_source") or "hotkey"
                self.state = "stopped"
        except DeskdError:
            pass
        if self.planner is not None:
            try:
                self.planner.resolve_model()
            except Exception:
                pass
        if self.vision is not None:
            try:
                self.vision.resolve_model()
            except Exception:
                pass
        if self.place_index is not None:
            threading.Thread(target=self._keep_place_index, name="pilot-places", daemon=True).start()
        self._worker = threading.Thread(target=self._run, name="pilot-worker", daemon=True)
        self._worker.start()
        self._overlay("overlay.status", state=self.state)
        return self

    def _keep_place_index(self):
        """Read the home folder's folder names now and every half hour. Low
        priority work: it waits while a task is running."""
        while not self._shutdown.is_set():
            if self.task is None or not self.place_index.built:
                try:
                    self.place_index.build(should_stop=self._shutdown.is_set)
                except Exception as e:          # never let a walk take the pilot down
                    self._set_error("place index: %s" % one_line(e, 200))
                self._shutdown.wait(self.cfg.place_index_refresh_s)
            else:
                self._shutdown.wait(5.0)

    def shutdown(self):
        self._shutdown.set()
        with self._cv:
            self._bump("shutdown")
            self._cv.notify_all()
        if self._review:
            self._review.resolve("deny", "superseded")
        self._cancel_call()
        if self._worker is not None:
            self._worker.join(timeout=5)
        self._overlay("overlay.clear")

    # ------------------------------------------------------------------
    # events
    # ------------------------------------------------------------------
    def subscribe(self, fn):
        self._listeners.append(fn)

    def unsubscribe(self, fn):
        try:
            self._listeners.remove(fn)
        except ValueError:
            pass

    def emit(self, name: str, task: Optional[Task] = None, journal_only: bool = False, **fields):
        ev = {"event": name, "ts": round(time.time(), 3)}
        t = task if task is not None else self.task
        if t is not None and "task_id" not in fields:
            ev["task_id"] = t.id
        if name == "step" and t is not None:
            t.finished += 1
        ev.update(fields)
        if t is not None:
            try:
                self.journal.write(t.id, "event", ev)
            except OSError:
                pass
        if journal_only:
            return ev
        for fn in list(self._listeners):
            try:
                fn(ev)
            except Exception:
                pass
        return ev

    def _set_state(self, state: str, detail: Optional[str] = None):
        if state == "idle" and self._listening:
            shown = "listening"
        else:
            shown = state
        changed = shown != self.state
        self.state = shown
        if changed or detail:
            f = {"state": shown}
            if detail:
                f["detail"] = detail
            self.emit("state", **f)
            self._overlay("overlay.status", state=shown if shown != "listening" else "listening",
                          detail=detail)

    def _set_error(self, message: str):
        self.last_error = {"message": message, "ts": round(time.time(), 3)}
        if self.task is not None:
            self.last_error["task_id"] = self.task.id
        self.emit("error", message=message)

    def _overlay(self, method: str, **params):
        params = {k: v for k, v in params.items() if v is not None}
        self.deskd.notify(method, params)   # best effort, never blocks a step

    def _caption(self, text: str, role: str = "assistant", ttl_ms: int = 4000, task=None, must: bool = False):
        text = one_line(text, 300)
        if not text:
            return
        if self.cfg.captions or must:
            self._overlay("overlay.caption", text=text, role=role, ttl_ms=ttl_ms)
        self.emit("caption", task=task, text=text, role=role)

    def _speak(self, text: str, task=None):
        if not text:
            return
        self.deskd.notify("speak", {"text": text[:400]})
        self.emit("spoke", task=task, text=text[:400])

    # ------------------------------------------------------------------
    # epoch / interruption
    # ------------------------------------------------------------------
    def _bump(self, reason: str):
        # caller holds the lock
        self.epoch += 1
        self._bump_reason = reason
        self._bump_t = time.monotonic()
        self._cancel_call()

    def _cancel_call(self):
        for c in (self._call, self._plan_call):
            if c is not None:
                c.cancel()

    def _on_deskd_event(self, ev: Dict[str, Any]):
        """Runs on the helper reader thread: must not call deskd.call()."""
        name = ev.get("event")
        if name == "user_input":
            kind = ev.get("kind")
            if kind not in ("move", "scroll"):
                # a click or a key may have changed the selection; the
                # pointer drifting or the page scrolling has not
                self._all_selected = False
            with self._cv:
                self._last_user_input = time.monotonic()
                if kind != "move" or not self._user_paused:
                    self._pause_kind = kind
                    self._pause_kind_t = time.monotonic()
                rv = self._review
                if rv is not None:
                    # Either the person answering the card or the person busy
                    # with something else; a medium card that then times out
                    # is denied (see _review_action).
                    if not rv.event.is_set():
                        rv.user_input += 1
                    return
                if self.task is not None and self.state in ("thinking", "acting", "paused"):
                    self._user_paused = True
                    self._bump("user_input")
                    self._cv.notify_all()
        elif name == "stopped":
            self._latch_stop(ev.get("source") or "hotkey", from_helper=True)
        elif name == "speak_started":
            self._speaking = True
        elif name == "speak_done":
            self._speaking = False
        elif name == "_deskd_gone":
            self._set_error("the device helper exited")
            with self._cv:
                self._bump("gone")
                self._cv.notify_all()
        elif name in ("speech_start", "partial", "final", "utterance", "speech_end"):
            pass  # voice.VoiceGlue handles these

    # ------------------------------------------------------------------
    # public API
    # ------------------------------------------------------------------
    def say(self, text: str, source: str = "text", fresh: bool = False) -> Dict[str, Any]:
        """`fresh` starts a new conversation: no context from the previous
        task, and a task that is still open ends first ("Replaced by a
        follow-up.") instead of taking the text as its answer or correction."""
        t_heard = time.monotonic()
        if not isinstance(text, str) or not text.strip():
            raise PilotError("bad_request", "text is required")
        if source not in ("text", "voice", "agent"):
            raise PilotError("bad_request", "source must be text, voice or agent")
        text = text.strip()
        words = _norm_words(text)
        with self._cv:
            if self.stopped:
                raise PilotError("stopped", "the pilot is stopped; only resume clears it")
            rv = self._review
            if source == "agent" and rv is not None and not rv.event.is_set():
                # refused before anything is shown or counted
                raise PilotError("review_open", "a review is open; only the person can answer it")
            if source == "agent" and words not in STOP_WORDS:
                # The person's pause and the person's answer belong to the
                # person. An agent may still stop everything.
                if self._manual_pause:
                    raise PilotError("paused", "the person paused this task; only they can continue it")
                if self.task is not None and self.task.waiting_answer:
                    raise PilotError("waiting_for_person",
                                     "the task is waiting for the person's answer")
            self._turns += 1
            turn_id = "t%d" % self._turns
            # visible sign of life first
            if self.cfg.captions:
                self._overlay("overlay.caption", text=text[:200], role="user", ttl_ms=3000)
            self.emit("heard", text=text, source=source, final=True)

            # a review is open: only a spoken yes/no answers it
            rv = self._review
            if rv is not None and not rv.event.is_set():
                if source == "agent":
                    raise PilotError("review_open", "a review is open; only the person can answer it")
                if source == "voice" and (words in YES_WORDS or words in NO_WORDS):
                    dec = "allow" if words in YES_WORDS else "deny"
                    if dec == "allow" and rv.risk == "high":
                        # a high card needs a yes on the screen; the card stays open
                        self._caption("This one needs your yes on the screen: click Allow on the card.",
                                      "status", 6000)
                        return {"turn_id": turn_id, "task_id": rv.task_id}
                    self._resolve_review(dec, "voice")
                    return {"turn_id": turn_id, "task_id": rv.task_id}
                self._resolve_review("deny", "superseded")

            if words in STOP_WORDS:
                self._latch_stop(source if source in ("voice",) else "api")
                return {"turn_id": turn_id, "task_id": self.task.id if self.task else None}
            if words in PAUSE_WORDS and self.task is not None:
                self._manual_pause = True
                self._bump(source)
                self._cv.notify_all()
                return {"turn_id": turn_id, "task_id": self.task.id}
            if words in CONTINUE_WORDS and self._manual_pause:
                self._manual_pause = False
                self._cv.notify_all()
                return {"turn_id": turn_id, "task_id": self.task.id if self.task else None}
            if words in CANCEL_WORDS and self.task is not None:
                tid = self.task.id
                self._inbox.append({"kind": "cancel", "text": text, "source": source,
                                    "turn_id": turn_id, "t": t_heard})
                self._bump(source)
                self._cv.notify_all()
                return {"turn_id": turn_id, "task_id": tid}

            if self.task is not None and fresh:
                # A new conversation while a task is still open (running, or
                # waiting on a question nobody answered): that task ends and
                # nothing of it carries over. Without this the new instruction
                # was taken as the old task's answer or correction.
                if self._speaking:
                    self.deskd.notify("speak_stop", {})
                task = self._make_task(text, source, turn_id, t_heard, None, "")
                self._inbox.append({"kind": "start_task", "task": task, "turn_id": turn_id,
                                    "text": text, "source": source, "t": t_heard})
                self._bump(source)
                self._cv.notify_all()
                return {"turn_id": turn_id, "task_id": task.id}
            if self.task is not None:
                task_id = self.task.id
                kind = "answer" if self.task.waiting_answer else "correction"
                if self._speaking:
                    self.deskd.notify("speak_stop", {})
                if kind == "correction" and source == "voice" and self.cfg.steer and self.planner is not None and \
                        not HOLD_IT.match(text):
                    # It keeps working while the words are understood; most of what is said does not call for a halt.
                    self.task.steering += 1
                    threading.Thread(target=self._steer, args=(self.task, text, turn_id, t_heard), name="steer",
                                     daemon=True).start()
                    return {"turn_id": turn_id, "task_id": task_id}
                self._bump(source)
            else:
                task = self._new_task(text, source, turn_id, t_heard, context="" if fresh else None)
                task_id = task.id
                kind = "start"
                task.ack_ms = round((time.monotonic() - t_heard) * 1000, 2)
            self._inbox.append({"kind": kind, "text": text, "source": source, "turn_id": turn_id,
                                "t": t_heard})
            self._cv.notify_all()
            return {"turn_id": turn_id, "task_id": task_id}

    def continue_task(self, task_id: str, text: str, source: str = "text") -> Dict[str, Any]:
        if not text or not text.strip():
            raise PilotError("bad_request", "text is required")
        ctx = self.journal.context_for(task_id)
        if ctx is None:
            raise PilotError("not_found", "no such task: %s" % task_id)
        if source not in ("text", "voice", "agent"):
            raise PilotError("bad_request", "source must be text, voice or agent")
        with self._cv:
            if self.stopped:
                raise PilotError("stopped", "the pilot is stopped; only resume clears it")
            if self._review is not None and not self._review.event.is_set():
                raise PilotError("review_open", "a review is open")
            if self.task is not None or any(i["kind"] == "start_task" for i in self._inbox):
                raise PilotError("busy", "another task is running")
            self._turns += 1
            turn_id = "t%d" % self._turns
            t_heard = time.monotonic()
            self.emit("heard", text=text, source=source, final=True)
            task = self._make_task(text.strip(), source, turn_id, t_heard, parent=task_id,
                                   context=Journal.context_text(ctx))
            self._inbox.append({"kind": "start_task", "task": task, "turn_id": turn_id,
                                "text": text.strip(), "source": source, "t": t_heard})
            self._cv.notify_all()
            return {"turn_id": turn_id, "task_id": task.id, "parent": task_id}

    def stop(self, by: str = "api") -> Dict[str, Any]:
        already = self.stopped
        self._latch_stop(by)
        return {"state": "stopped", "already": already}

    def resume(self) -> Dict[str, Any]:
        with self._cv:
            was = self.stopped
        if was:
            try:
                self.deskd.call("resume", {}, timeout=3.0)
            except DeskdError as e:
                self._set_error("helper resume failed: %s" % e)
        with self._cv:
            self.stopped = False
            self.stopped_by = None
            self._manual_pause = False
            if was:
                self._set_state("thinking" if self.task is not None else "idle",
                                "resumed")
            self._cv.notify_all()
            return {"state": self.state}

    def decide(self, decision: str, via: str = "api") -> Dict[str, Any]:
        if decision not in ("allow", "deny"):
            raise PilotError("bad_request", "decision must be allow or deny")
        with self._cv:
            if self._review is None or self._review.event.is_set():
                raise PilotError("no_review", "no review is open")
            self._resolve_review(decision, via)
        return {"decision": decision}

    def status(self) -> Dict[str, Any]:
        with self._cv:
            t = self.task
            return {
                "state": self.state,
                "stopped_by": self.stopped_by if self.stopped else None,
                "task": ({"id": t.id, "goal": t.goal, "step": t.finished, "state": self.state,
                          "parent": t.parent} if t else None),
                "review": self._review.public() if self._review and not self._review.event.is_set() else None,
                "last_error": self.last_error,
                "session_id": self.session_id,
                "models": {"planner": self.planner.model if self.planner else None,
                           "vision": (self.vision.model if self.vision else
                                      (self.planner.model if self.planner else None))},
                "deskd": {"version": self.hello.get("version"),
                          "permissions": self.hello.get("permissions")},
                "epoch": self.epoch,
            }

    def tasks(self, limit: int = 20) -> Dict[str, Any]:
        limit = max(1, min(200, int(limit or 20)))
        out = []
        for e in self.journal.tasks(limit):
            d = {"id": e.get("id"), "goal": e.get("goal"), "state": e.get("state"),
                 "ok": e.get("ok"), "steps": e.get("steps", 0), "started": e.get("started"),
                 "ended": e.get("ended"), "ms": e.get("ms"), "session_id": e.get("session_id")}
            if e.get("parent"):
                d["parent"] = e["parent"]
            out.append(d)
        return {"tasks": out}

    def history(self, task_id: Optional[str] = None, limit: int = 200) -> Dict[str, Any]:
        if not task_id:
            if self.task is not None:
                task_id = self.task.id
            else:
                ts = self.journal.tasks(1)
                task_id = ts[0]["id"] if ts else None
        if not task_id:
            return {"task_id": None, "entries": []}
        entries = []
        for r in self.journal.history(task_id):
            if r.get("kind") == "event":
                e = {k: v for k, v in r.items() if k != "kind"}
            else:
                e = dict(r)
                e["record"] = e.pop("kind")
            entries.append(e)
        limit = max(1, min(1000, int(limit or 200)))
        return {"task_id": task_id, "entries": entries[-limit:]}

    # ------------------------------------------------------------------
    # stop / review internals
    # ------------------------------------------------------------------
    def _latch_stop(self, by: str, from_helper: bool = False):
        with self._cv:
            already = self.stopped
            self.stopped = True
            if not already:
                self.stopped_by = by
            self._bump("stop")
            if self._review is not None:
                self._resolve_review("deny", "superseded")
            self._cv.notify_all()
        if not from_helper:
            self.deskd.notify("stop", {"reason": by})
        self.deskd.notify("speak_stop", {})
        if not already:
            self.state = "stopped"
            self.emit("state", state="stopped", detail="stopped by %s" % by)
            self._overlay("overlay.status", state="stopped")

    def _resolve_review(self, decision: str, via: str):
        rv = self._review
        if rv is None:
            return
        if rv.resolve(decision, via):
            # tell the helper's card, best effort
            self.deskd.notify("overlay.decide", {"decision": decision})

    # ------------------------------------------------------------------
    # tasks
    # ------------------------------------------------------------------
    def _make_task(self, text, source, turn_id, t_heard, parent=None, context=None) -> Task:
        if context is None and self._last_task is not None and \
                time.monotonic() - self._last_task_end < self.cfg.auto_context_s:
            ctx = self.journal.context_for(self._last_task.id)
            if ctx:
                context = Journal.context_text(ctx)
                # "Put them in the spreadsheet" meant the one made four requests before, and only the last
                # request was known: another app was opened to make a new one.
                now = time.monotonic()
                before = [line for ended, tid, line in self._talk
                          if tid != self._last_task.id and now - ended < self.cfg.auto_context_s]
                if before:
                    context = "Earlier requests, oldest first:\n%s\nThe last request, in full:\n%s" % (
                        "\n".join(before), context)
        return Task(text, source, turn_id, t_heard, parent=parent, context=context)

    def _new_task(self, text, source, turn_id, t_heard, parent=None, context=None) -> Task:
        task = self._make_task(text, source, turn_id, t_heard, parent, context)
        self._begin(task)
        return task

    def _begin(self, task: Task):
        self.task = task
        self._start_skills(task)
        if task.source == "voice" and self.cfg.steer and self.planner is not None:
            task.for_me = threading.Event()
            threading.Thread(target=self._meant_for_me, args=(task,), name="for-me", daemon=True).start()
        self.journal.write(task.id, "task_start", {"goal": task.goal, "source": task.source,
                                                   "turn_id": task.turn_id, "parent": task.parent,
                                                   "session_id": self.session_id,
                                                   "context": task.context})
        self.journal.index({"id": task.id, "goal": task.goal, "state": "running", "ok": None,
                            "steps": 0, "started": round(task.started, 3), "ended": None,
                            "ms": None, "session_id": self.session_id, "parent": task.parent})
        self._set_state("thinking")

    def _finish(self, task: Task, ok: bool, summary: str, state: str):
        ms = round((time.monotonic() - task.t0) * 1000, 1)
        task.state = state
        if ok and task.declined_what:
            # finished another way: what was refused on the way is still said
            summary = "%s (Declined and not done: %s.)" % (summary.rstrip() or "Done.",
                                                          "; ".join(one_line(d, 80) for d in task.declined_what[:3]))
        with self._cv:
            if self._plan_call is not None:
                self._plan_call.cancel()        # a plan for a task that is over
            # detach first so an utterance arriving right after task_done starts a new task
            if self.task is task:
                self.task = None
            if task.aside:
                self._user_paused = False       # talk in the room is no part of the conversation
                return self._ended_aside(task)
            self._last_task = task
            self._last_task_end = time.monotonic()
            seen = task.last_obs_summary or {}
            where = " (in %s, %s)" % (one_line(seen.get("app"), 60), one_line(seen.get("window"), 120)) \
                if seen.get("app") else ""
            self._talk.append((self._last_task_end, task.id, '- "%s" -> %s: %s%s' % (
                one_line(task.goal, 200), "done" if ok else "not finished", one_line(summary, 400), where)))
        self.emit("task_done", task=task, ok=ok, summary=summary, steps=task.steps, ms=ms,
                  first_action_ms=task.first_action_ms, ack_ms=task.ack_ms,
                  overhead_ms_per_cycle=_median(task.overhead_ms), declined=list(task.declined_what))
        self.journal.index({"id": task.id, "state": state, "ok": ok, "steps": task.steps,
                            "ended": round(time.time(), 3), "ms": ms, "summary": summary})
        replaced = summary.startswith(("Replaced by", "Cancelled", ASIDE)) if summary else False
        self._caption(summary or ("Done." if ok else "Stopped."), "assistant", 6000, task=task,
                      must=not ok and not replaced)
        if self.cfg.speak_done and task.source == "voice" and summary:
            self._speak(summary, task=task)
        if self.memory is not None and task.source in ("voice", "text") and not task.instant:
            threading.Thread(target=self._learn_facts, args=(task,), name="learn", daemon=True).start()
        if self.cfg.show_answers and ok and summary and not task.instant:
            threading.Thread(target=self._show_answer, args=(task, summary), name="answer", daemon=True).start()
        with self._cv:
            self._user_paused = False
            self._manual_pause = False
            if not self.stopped and self.task is None:
                self._set_state("idle")
        if self.notebook is not None:
            threading.Thread(target=self._learn, args=(task.id, list(task.recalled)), name="pilot-learn",
                             daemon=True).start()

    # ------------------------------------------------------------------
    # worker
    # ------------------------------------------------------------------
    def _run(self):
        while not self._shutdown.is_set():
            with self._cv:
                while not self._shutdown.is_set() and (not self._inbox or self.stopped) and \
                        not (self.task is not None and not self.task.waiting_answer and not self.stopped
                             and not self._manual_pause):
                    self._cv.wait(0.5)
                if self._shutdown.is_set():
                    return
                items = []
                while self._inbox:
                    items.append(self._inbox.popleft())
            try:
                for it in items:
                    self._handle_input(it)
                task = self.task
                if task is not None and not task.waiting_answer:
                    self._drive(task)
            except Exception as e:  # never let the worker die
                import traceback
                self._set_error("internal error: %s" % e)
                tb = traceback.format_exc()
                if self.task is not None:
                    try:
                        self.journal.write(self.task.id, "crash", {"traceback": tb[-2000:]})
                    except OSError:
                        pass
                    t = self.task
                    self._finish(t, False, "Internal error: %s" % e, "failed")

    def _handle_input(self, it: Dict[str, Any]):
        kind = it["kind"]
        task = self.task
        if kind == "start":
            return  # task already created in say()
        if kind == "start_task":
            if self.task is not None and self.task is not it["task"]:
                self._finish(self.task, False, "Replaced by a follow-up.", "interrupted")
            self._begin(it["task"])
            return
        if kind == "steered":
            if task is not it["task"]:
                task = None         # it ended meanwhile: what they said stands as a new request
            else:
                self._emit_interrupted(task, "voice")
                self._new_goal(task, it["mode"], it["goal"], it)
                return
        if kind == "cancel":
            if task is not None:
                self._emit_interrupted(task, it["source"])
                self._finish(task, False, "Cancelled.", "interrupted")
            return
        if task is None:
            # the task ended before we got here: start a new one
            t = self._new_task(it["text"], it["source"], it["turn_id"], it["t"])
            t.ack_ms = None
            return
        if kind == "answer":
            task.waiting_answer = False
            task.corrections.append("Answer to your question: " + it["text"])
            self.journal.write(task.id, "goal_update", {"goal": task.goal, "mode": "answer",
                                                        "words": it["text"]})
            self._set_state("thinking")
            return
        # correction while running
        self._emit_interrupted(task, it["source"])
        mode, goal = self._merge_goal(task, it["text"])
        self._new_goal(task, mode, goal, it)

    def _steer(self, task: Task, words: str, turn_id: str, t_heard: float) -> None:
        """Words said while it works. Talk that is not for it is let go, an addition joins the goal without a pause,
        and only a change of course halts what it is doing."""
        mode, goal = "change", None
        try:
            with self._steer_lock:          # one at a time, each against the goal as the last one left it
                reply = self._side_ask(prompts.STEER_SYSTEM, prompts.merge_message(
                    task.goal, "\n".join(task.recent[-6:]), words), 200)
                m = re.search(r"\{.*\}", reply, re.S)
                obj = json.loads(m.group(0)) if m else {}
                if obj.get("mode") in ("aside", "add", "change", "replace"):
                    mode = obj["mode"]
                goal = obj.get("goal") if isinstance(obj.get("goal"), str) and obj["goal"].strip() else None
                ms = round((time.monotonic() - t_heard) * 1000)
                with self._cv:
                    self.journal.write(task.id, "steer", {"words": words, "mode": mode, "goal": goal, "ms": ms})
                    if mode == "aside":
                        return
                    if self.task is not task:
                        # it finished while this was being understood
                        self._inbox.append({"kind": "steered", "task": task, "mode": "replace", "goal": goal or words,
                                            "text": words, "source": "voice", "turn_id": turn_id, "t": t_heard})
                    elif mode == "add" and goal:
                        self._take_in(task, goal, words)
                        self.journal.write(task.id, "goal_update", {"goal": goal, "mode": "add", "words": words})
                    else:
                        self._bump("voice")
                        self._inbox.append({"kind": "steered", "task": task, "text": words, "source": "voice", "goal": goal or
                                            (words if mode == "replace" else "%s (%s)" % (task.goal, words)),
                                            "mode": "replace" if mode == "replace" else "merge", "turn_id": turn_id, "t": t_heard})
        except (ModelError, ModelTimeout, ModelUnavailable, ModelCancelled, OSError, ValueError):
            with self._cv:
                self._bump("voice")
                self._inbox.append({"kind": "correction", "text": words, "source": "voice", "turn_id": turn_id, "t": t_heard})
        finally:
            with self._cv:
                task.steering -= 1
                self._cv.notify_all()

    @staticmethod
    def _take_in(task: Task, goal: str, words: str) -> None:
        task.goal = goal
        task.corrections.append(words)
        task.outline = None        # the plan was for the goal as it stood
        task.prefix_hash = None
        task.goal_rev += 1

    def _new_goal(self, task: Task, mode: str, goal: str, it: Dict[str, Any]) -> None:
        self.journal.write(task.id, "goal_update", {"goal": goal, "mode": mode, "words": it["text"]})
        if mode == "replace":
            self._finish(task, False, "Replaced by a new instruction.", "interrupted")
            t = self._new_task(goal, it["source"], it["turn_id"], it["t"])
            t.ack_ms = None
        else:
            self._take_in(task, goal, it["text"] if it["source"] != "agent"
                          else "(from an Ocean agent, not the person) " + it["text"])
            task.same = 0
            task.last_key = None
            self._caption("Got it: " + it["text"], "status", 3000)
            self._set_state("thinking")

    def _emit_interrupted(self, task: Task, by: str):
        trig = self._bump_t or time.monotonic()
        last = self.deskd.last_input_sent
        ms = round(max(0.0, (last - trig) * 1000), 1) if last > trig else 0.0
        self.emit("interrupted", task=task, by=by, ms=ms,
                  abandon_ms=round((time.monotonic() - trig) * 1000, 1))

    def _merge_goal(self, task: Task, words: str):
        progress = "\n".join(task.recent[-6:])
        if self.planner is not None:
            msgs = [{"role": "system", "content": prompts.MERGE_SYSTEM},
                    {"role": "user", "content": prompts.merge_message(task.goal, progress, words)}]
            call = ModelCall()
            try:
                text, call = self.planner.complete_text(msgs, max_tokens=160, call=call)
                self.journal.write(task.id, "model_call", {"purpose": "merge", **call.stats(),
                                                           "reply": text[:400]})
                m = re.search(r"\{.*\}", text, re.S)
                if m:
                    obj = json.loads(m.group(0))
                    mode = obj.get("mode")
                    goal = obj.get("goal")
                    if mode in ("merge", "replace") and isinstance(goal, str) and goal.strip():
                        return mode, goal.strip()
            except (ModelError, ValueError, OSError) as e:
                self.journal.write(task.id, "model_call", {"purpose": "merge", "error": str(e)})
        # deterministic fallback: corrections merge, anything else replaces
        if re.match(r"^(actually|instead|no[ ,]|rather|also|and |but |make it|sort|use|not )", words.lower()):
            return "merge", task.goal
        return "replace", words

    # ------------------------------------------------------------------
    # driving a task
    # ------------------------------------------------------------------
    def _drive(self, task: Task):
        while not self._shutdown.is_set():
            with self._cv:
                if self.task is not task or task.waiting_answer:
                    return
                if self._inbox:
                    return  # the worker handles new input first
                if self.stopped:
                    self._emit_interrupted(task, "stop")
                    return
                if self._manual_pause:
                    self._set_state("paused", "paused by you; say continue")
                    return
                epoch0 = self.epoch
                user_paused = self._user_paused
            if user_paused:
                self._emit_interrupted(task, "user_input")
                if self._pause_kind not in ("move", "scroll"):
                    self._all_selected = False      # the selection is the person's now
                if task.instant:
                    # A one-command request, and the person took the mouse or
                    # keyboard as it ran: more likely "no" than "wait". Do not
                    # hand the same command to the planner to try again.
                    with self._cv:
                        self._user_paused = False
                    self._finish(task, False, "Left that alone because you were using the mouse or keyboard.",
                                 "interrupted")
                    return
                if not self._wait_quiet():
                    return
                with self._cv:
                    self._user_paused = False
                if self._pause_kind == "move":
                    # the pointer drifted and nothing was clicked or typed: the screen is as it was
                    continue
                task.force_vision = True if self.cfg.mode != "ax" else False
                task.notes.append("The user used the mouse or keyboard; look again before acting.")
                continue
            if task.steps >= self.cfg.max_steps:
                self._finish(task, False, "Stopped after %d steps without finishing." % task.steps, "failed")
                return
            # One move chosen over and over is caught where it is chosen; this
            # is the same few moves in a ring (select, select, select ...).
            times = _repeats(task.acted)
            if times >= 5:
                self._ask(task, "I keep repeating the same steps without getting further. What should I do?")
                return
            if times >= 3 and task.repeat_warned != len(task.acted):
                task.repeat_warned = len(task.acted)
                task.notes.append("You have sent the same commands %d times in a row and they ran every time. "
                                  "Sending them again changes nothing. Send the NEXT step toward the goal "
                                  "(the change itself, then save), or done, or ask." % times)
            # Live, on a server busy with other people's work, 20 tasks each sat for six minutes and
            # then said this. A model that has not answered once is not worth more than two tries.
            if task.model_failures >= (3 if task.model_answered else 1):
                self._finish(task, False, "The model is not answering (%s)." %
                             ((self.last_error or {}).get("message") or "timeout"), "failed")
                return
            result = self._cycle(task, epoch0)
            if result == "end":
                return

    def _recent_kind(self) -> Optional[str]:
        """What the person was last seen doing, if that was a moment ago: the
        helper refusing input ("user_active") does not say which it was."""
        return self._pause_kind if time.monotonic() - self._pause_kind_t < 2.0 else None

    def _wait_quiet(self) -> bool:
        # The pointer only moved: carry on as soon as it rests. A click, a
        # key or a scroll is the person working: give them longer.
        moved_only = self._pause_kind == "move"
        # no sooner than the helper's own guard, or the next action is refused and this starts over
        need_ms = max(self.cfg.resume_after_move_ms, self.guard_ms + 50) if moved_only \
            else self.cfg.resume_after_idle_ms
        self._set_state("paused", "paused while the pointer moves; carries on when it rests" if moved_only
                        else "paused while you use the computer; carries on when you stop")
        need = need_ms / 1000.0
        while not self._shutdown.is_set():
            with self._cv:
                if self.stopped or self._inbox or self.task is None:
                    return False
                quiet = time.monotonic() - self._last_user_input
                if quiet < need:
                    self._cv.wait(min(0.1, need - quiet))
                    continue
            try:
                st = self.deskd.call("state", {}, timeout=2.0) or {}
                idle = st.get("idle_ms")
                if isinstance(idle, (int, float)) and idle < need_ms:
                    with self._cv:
                        self._last_user_input = time.monotonic() - idle / 1000.0
                    continue
                if st.get("stopped"):
                    self._latch_stop(st.get("stop_source") or "hotkey", from_helper=True)
                    return False
            except DeskdError:
                pass
            return True
        return False

    def _guard_factory(self, task: Task, epoch0_box: List[int]):
        def guard():
            if self.stopped:
                raise Abandon("stop")
            if self.epoch != epoch0_box[0]:
                raise Abandon(self._bump_reason or "epoch")
            if task.first_action_ms is None:
                task.first_action_ms = round((time.monotonic() - task.t0) * 1000, 1)
        return guard

    def _seed_places(self, task: Task) -> None:
        """Once per task, before the first look: note where the front window of
        every other running app is, so a folder or file named in the goal has a
        known path even if its window is never brought forward. Reads only
        each window's title and location; a slow or silent app is skipped."""
        task.seeded = True
        if self.cfg.seed_places_ms <= 0:
            return
        t0 = time.monotonic()
        deadline = t0 + self.cfg.seed_places_ms / 1000.0
        found = 0
        try:
            apps = self.deskd.call("apps", {}, timeout=1.0)
            for a in apps if isinstance(apps, list) else []:
                if found >= self.cfg.seed_places_max or time.monotonic() >= deadline:
                    break
                if a.get("frontmost") or not a.get("windows") or not a.get("pid"):
                    continue
                try:
                    r = self.deskd.call("ax_snapshot", {"pid": a["pid"], "scope": "focused_window",
                                                        "max_nodes": 1, "max_depth": 1, "budget_ms": 200},
                                        timeout=0.6)
                except (Stopped, DeskdGone):
                    raise
                except (DeskdTimeout, DeskdError):
                    continue
                w = r.get("window") if isinstance(r, dict) else None
                if isinstance(w, dict) and w.get("document"):
                    task.places['%s window "%s"' % (one_line(a.get("name"), 100) or "?",
                                                    one_line(w.get("title"), 200))] = one_line(w["document"], 1000)
                    found += 1
        except (Stopped, DeskdGone, DeskdTimeout, DeskdError):
            pass                   # the observe that follows reports a stop or a dead helper
        self.journal.write(task.id, "places_seeded", {"n": found,
                                                      "ms": round((time.monotonic() - t0) * 1000, 1)})

    def _cycle(self, task: Task, epoch0: int) -> str:
        """Observe, plan, act on up to max_batch actions. Returns "end" if the
        task is over (or handed to the user), otherwise "again"."""
        t_cycle = time.monotonic()
        helper_s0 = self.deskd.call_seconds
        model_wait = 0.0
        self._set_state("thinking")
        if task.cycles == 0 and task.steps == 0:
            self._all_selected = False          # a selection made in an earlier task is not this one's
        if task.cycles == 0 and not task.seeded:
            self._seed_places(task)
        # ---- observe
        want_image = task.force_vision or self.cfg.mode == "vision"
        try:
            ob = observe(self.deskd, self.cfg.mode, self.cfg.max_candidates, self.cfg.sparse_threshold,
                         want_image, want_apps=(task.cycles == 0), prev_signature=task.prev_signature,
                         had_capture=task.captured,
                         display_frame=self.display_frame, capture_max_width=self.cfg.capture_max_width)
        except Stopped:
            self._latch_stop("hotkey", from_helper=True)
            return "again"
        except DeskdGone:
            self._finish(task, False, "The device helper is not running.", "failed")
            return "end"
        except (DeskdTimeout, DeskdError) as e:
            self._set_error("observe failed: %s" % e)
            task.model_failures += 1
            time.sleep(0.2)
            return "again"
        task.force_vision = False
        where = ob.window.get("document") if isinstance(ob.window, dict) else None
        if where:
            name = '%s window "%s"' % (ob.app.get("name") or "?", ob.window.get("title") or "")
            task.places.pop(name, None)
            task.places[name] = where
            # A document saved during this task: say so plainly, from the disk,
            # so the planner can finish instead of clicking around to check.
            try:
                if where not in task.saved_seen and os.path.isfile(where) and \
                        os.path.getmtime(where) >= task.started - 1:
                    task.saved_seen.add(where)
                    task.notes.append("The document in front is saved at %s (the file is on disk, written "
                                      "during this task)." % where)
            except OSError:
                pass
        if ob.image_b64:
            task.captured = True
        if self.cfg.keep_frames:
            self._keep_frame(task, ob)
        task.last_obs_summary = ob.summary()
        self.journal.write(task.id, "observation", {"summary": task.last_obs_summary, "ms": round(ob.ms, 1),
                                                    "signature": ob.signature})
        if self.epoch != epoch0:
            return "again"
        # ---- plan
        if task.plan_ready is not None:
            self._take_plan(task)              # thought of while the first steps were taken
        messages, client = self._messages(task, ob)
        if client is None:
            self._finish(task, False, "No model is configured (see --model-url).", "failed")
            return "end"
        instant = None
        if self.cfg.instant and task.cycles == 0 and not task.corrections and not task.instant:
            instant = instant_command(task.goal, ob, installed_apps() + list(ob.apps))
            if instant:
                task.instant = instant[0]
                self.journal.write(task.id, "instant", {"rule": instant[0], "line": instant[1]})
        if not instant and not task.planned and task.cycles == 0 and self.cfg.plan_first and client is self.planner \
                and len(task.goal.split()) >= self.cfg.plan_min_words and isinstance(messages[-1].get("content"), str):
            task.planned = True
            if self._plan_first(task, messages, epoch0) == "again":
                return "again"
        note = task.notes[:]
        task.notes = []
        call = ModelCall()
        with self._cv:
            if self.epoch != epoch0:
                return "again"
            self._call = call
        t_plan0 = time.monotonic()
        executed = 0
        batch = 0
        stop_batch = False
        end = False
        say = None
        raw_seen = []  # type: List[Dict[str, Any]]
        top_obj = None
        streamed = 0
        epoch_box = [epoch0]
        cur_box = [ob]      # the latest look at the screen in this batch
        guard = self._guard_factory(task, epoch_box)
        self._batch_focus = None
        self._batch_moved = False
        self._batch_typed_into = None   # the field the last action of this reply typed into
        self._batch_prev = None         # the kind of the last action of this reply that ran
        self._batch_clicked = None      # the empty one-line field the last action of this reply clicked
        t_last = t_plan0
        retried = False
        owl_call = self._owl_call and not instant
        tars_call = (self._tars_call or owl_call) and not instant   # any model that acts from the picture in its own format
        # reasoning is for the text planner; a screen model taking the stuck
        # step is itself the escalation
        think = (task.think_next or self.cfg.think_always) and bool(self.cfg.stuck_reasoning) and client is self.planner \
            and not instant and not task.skip_think
        task.think_next = False
        task.skip_think = max(0, task.skip_think - 1)
        think_extra = {"reasoning_effort": self.cfg.stuck_reasoning} if think else None
        call_tokens = self.cfg.stuck_max_tokens if think else None
        if tars_call:
            think_extra = {"reasoning_effort": None}
            call_tokens = self.cfg.tars_reply_tokens
        if owl_call:
            ex = owl.request_extras()
            call_tokens = int(ex.pop("max_tokens", 0)) or self.cfg.tars_reply_tokens
            think_extra = dict(ex, reasoning_effort=None)
        if think:
            task.thought += 1
            self.journal.write(task.id, "thinking", {"effort": self.cfg.stuck_reasoning})
            self._caption("Thinking this one through.", "status", 8000)
        while True:
            try:
                gen = _one_reply(instant[1]) if instant else \
                    client.stream_reply(messages, call, call_tokens, think_extra,
                                        None if (tars_call or think) else (self.cfg.prose_lines_max or None))
                pending = []  # actions to run
                allowance = 0  # extra batch room for commands the pilot expanded
                while True:
                    tw = time.monotonic()
                    try:
                        ev = next(gen)
                    except StopIteration:
                        break
                    finally:
                        model_wait += time.monotonic() - tw
                    kind, val = ev
                    if self.epoch != epoch_box[0]:
                        self.journal.write(task.id, "dropped", {"reason": self._bump_reason,
                                                                "what": kind})
                        break
                    if kind == "say":
                        if tars_call:
                            continue   # shown once the whole reply is in (see "end")
                        say = val
                        self._caption(val, "assistant", 4000)
                        continue
                    if tars_call and kind in ("action", "top"):
                        continue       # only the model's own format counts for these calls
                    if kind == "action":
                        streamed += 1
                        raw_seen.append(val)
                        pending.append(val)
                    elif kind == "top":
                        top_obj = val
                        s2, acts = split_reply(val)
                        if s2 and not say:
                            say = s2
                            self._caption(s2, "assistant", 4000)
                        if isinstance(val.get("plan"), list) and task.plan is None:
                            task.plan = [str(p)[:80] for p in val["plan"][:8]]
                            steps = [{"text": p, "state": "todo"} for p in task.plan]
                            self.emit("plan", steps=steps)
                            self._overlay("overlay.plan", steps=steps)
                        extra = acts[streamed:] if "actions" in val else acts
                        raw_seen.extend(extra)
                        pending.extend(extra)
                    elif kind == "end":
                        if not (owl_call or tars_call):
                            task.working = working_of(val) or task.working
                        if not raw_seen:
                            try:
                                if owl_call:
                                    s2, calls = owl.parse(val)     # InvalidAction when there is no call in it
                                    fr = ob.frame
                                    fw, fh = (int(fr.w), int(fr.h)) if fr else (0, 0)
                                    acts = owl.convert(calls[:1], fw, fh, task.owl_pointer, s2)
                                    task.owl_turns.append({"reply": val, "action": s2 or "", "image": ob.image_b64})
                                    for t in task.owl_turns[:-(self.cfg.owl_image_turns + 1)]:
                                        t.pop("image", None)       # older steps are replayed as one line each
                                    task.owl_pointer = owl.pointer_after(calls[:1], task.owl_pointer, fw, fh)
                                    if s2:
                                        self._caption(s2, "assistant", 4000)
                                elif tars_call:
                                    acts = parse_uitars(val)
                                    if not acts:
                                        raise InvalidAction("no action in reply: %r" % val.strip()[:160])
                                    fr = ob.frame
                                    acts = tars.convert_actions(
                                        acts[:1], int(fr.w) if fr else 1, int(fr.h) if fr else 1,
                                        self.cfg.tars_min_image_tokens, self.cfg.tars_max_image_tokens)
                                    s2 = tars.thought_of(val)
                                    if s2:
                                        self._caption(s2, "assistant", 4000)
                                else:
                                    try:
                                        s2, acts = parse_reply(val)
                                    except InvalidAction:
                                        # it said what it would do and gave no command: one short
                                        # second call writes the command for what it said
                                        s2, acts = self._restate(task, val)
                                        if not acts:
                                            raise
                                if s2 and not say:
                                    say = s2
                                raw_seen.extend(acts)
                                pending.extend(acts)
                            except InvalidAction as e:
                                if think and not val.strip():
                                    # Asked again the same way it thinks itself out of room again: 24 of 430
                                    # replies were blank live, and three in a row ended the task.
                                    task.skip_think = 2
                                else:       # a blank is no wrong turn of its own
                                    task.invalid += 1
                                why = why_not_a_command(val)
                                again = task.last_invalid == val.strip()
                                task.last_invalid = val.strip()
                                # Asked again from scratch it writes the same words. Shown its
                                # own reply, it can turn what it meant into a command.
                                task.unread_reply = val.strip()[:900]
                                if again:
                                    task.think_next = True   # the same words at temperature 0: change the question
                                task.notes.append(
                                    ("Your last reply had no command I can run: %s. " % why if why else
                                     "Your last reply had no command. ") +
                                    ("You sent exactly that before. It will never run: use a different command "
                                     "from the list in your instructions. " if again else "") +
                                    "Reply with the command line only. If everything asked for is finished, "
                                    'that line is: done "one sentence on what you did".')
                                self.journal.write(task.id, "model_reply", {
                                    **call.stats(), "invalid": str(e), "raw": val[:500]})
                    while pending and not stop_batch and not end:
                        raw = pending.pop(0)
                        if raw.get("do") == "find":
                            # a question about the app, answered from its menus: nothing is touched,
                            # and the planner reads the answer before it does anything else
                            self._find_commands(task, cur_box[0], raw)
                            stop_batch = True
                            break
                        if raw.get("do") == "search":
                            # which files have these words, answered from the disk: nothing is touched
                            self._search_files(task, cur_box[0], raw)
                            stop_batch = True
                            break
                        if raw.get("do") == "help":
                            # a question about how the app does something, answered from its manual
                            self._help_lookup(task, cur_box[0], raw)
                            stop_batch = True
                            break
                        if raw.get("do") == "look":
                            # what a picture shows, answered by the local screen model: nothing is touched
                            self._look(task, cur_box[0], raw, epoch_box)
                            stop_batch = True
                            break
                        if raw.get("do") in ("show", "point"):
                            self._on_screen(task, cur_box[0], raw)
                            continue
                        if raw.get("do") == "goto":
                            # a folder by name: the pilot finds it and writes the keys
                            steps = self._expand_goto(task, ob, raw, batch, cur_box)
                            if isinstance(steps, str):
                                end = steps == "end"
                                stop_batch = True
                                break
                            pending[0:0] = steps
                            allowance += max(0, len(steps) - 1)   # a goto counts as one command
                            continue
                        if raw.get("do") in ("open", "activate") and not raw.get("_of"):
                            meant = self._open_what_is_meant(task, cur_box[0], raw)
                            if meant is not None:
                                raw = meant
                        copying = self._copy_first(task, cur_box[0], raw)
                        if copying is not None:
                            raw = copying
                        plan_ms = (time.monotonic() - t_last) * 1000
                        r = self._act(task, ob, raw, batch, guard, epoch_box, plan_ms,
                                      ob.ms if batch == 0 else 0.0, cur_box)
                        t_last = time.monotonic()
                        batch += 1
                        if r in ("ran", "ran_last"):
                            executed += 1
                        if copying is not None and r != "end":
                            # the window in front is the copy now: what was asked for was meant for the
                            # other one, so the planner looks again before anything is changed
                            stop_batch = True
                            if r in ("ran", "ran_last"):
                                task.notes.append(copying["_note"])
                        if r == "end":
                            end = True
                        elif r in ("stop", "ran_last", "abandon") or batch >= self.cfg.max_batch + allowance:
                            stop_batch = True
                    if stop_batch or end:
                        break
                gen.close()
                break
            except ModelCancelled:
                break
            except ModelTimeout as e:
                if executed == 0 and not retried and self.epoch == epoch_box[0]:
                    retried = True
                    self._caption("The model is slow to answer. Still trying.", "status", 8000)
                    self.journal.write(task.id, "model_call", {**call.stats(), "error": "timeout: %s" % e,
                                                               "retry": True})
                    if think:
                        # Thinking is what ran out of time: live, on a busy machine, the same again took
                        # another minute and gave nothing. The second try answers straight away.
                        think, think_extra, call_tokens = False, None, None
                    call = ModelCall()
                    with self._cv:
                        self._call = call
                    continue
                task.model_failures += 1
                self._set_error("model timed out: %s" % e)
                break
            except ModelUnavailable as e:
                task.model_failures += 1
                self._set_error("model unreachable: %s" % e)
                time.sleep(0.5)
                break
            except ModelError as e:
                if (ob.image_b64 or task.pic_sent) and client is self.planner and not self._planner_no_images and \
                        "HTTP 4" in str(e):
                    self._planner_no_images = True
                    task.notes.append("(screenshot unavailable to this model)")
                else:
                    task.model_failures += 1
                    self._set_error("model error: %s" % e)
                break
        with self._cv:
            self._call = None
        if (raw_seen or top_obj is not None) and not instant:
            task.model_failures = 0
            task.model_answered = True
            self.journal.write(task.id, "model_reply", {
                **call.stats(), "say": say, "actions": len(raw_seen),
                "cmds": [json.dumps({k: v for k, v in r.items() if k != "text"}, sort_keys=True)[:160]
                         for r in raw_seen[:12] if isinstance(r, dict)]})
            if isinstance(say, str) and say.strip():
                # What it read or decided is gone once the window changes,
                # unless its own words come back to it.
                s1 = one_line(say, 200)
                if s1 in task.said:
                    task.said.remove(s1)     # said again: once, at the end
                task.said.append(s1)
                del task.said[:-SAID_KEPT]
        if task.invalid >= 3 and not end:
            if task.think_next and not task.last_chance:
                # it was just given a turn to reason in: let it have that before the person is asked
                task.last_chance = True
                task.invalid = 2
            else:
                self._ask(task, "I could not work out the next step. What should I do?")
                end = True
        if task.stuck_on and not end and len(raw_seen) <= 1:
            end = self._dead_end(task, task.stuck_key, task.stuck_on,
                                 "I'm stuck: %s does not change anything. What should I do?" % task.stuck_on) == "end"
        task.stuck_on = None
        if task.just_selected and not end:
            # the reply ended on it, and the element list cannot show a selection
            task.notes.append("key cmd+a selected everything where the cursor is, even if the list below does not "
                              "show it. It is still selected: send what comes next now (type, a key, a menu "
                              "command), not key cmd+a on its own again.")
        task.just_selected = False
        task.cycles += 1
        task.prev_signature = ob.signature
        wall = (time.monotonic() - t_cycle) * 1000
        helper = (self.deskd.call_seconds - helper_s0) * 1000
        overhead = max(0.0, wall - helper - model_wait * 1000)
        task.overhead_ms.append(overhead)
        self.overhead_ms.append(overhead)
        self.journal.write(task.id, "cycle", {"wall_ms": round(wall, 2), "helper_ms": round(helper, 2),
                                              "model_ms": round(model_wait * 1000, 2),
                                              "overhead_ms": round(overhead, 2), "executed": executed})
        return "end" if end else "again"

    def _keep_frame(self, task: Task, ob: Observation):
        """--keep-frames: save what the screen looked like at this step, next to
        the journal, so a run can be replayed against screen models later. Takes
        its own screenshot when the step did not need one. Never raises."""
        try:
            b64, sent = ob.image_b64, bool(ob.image_b64)
            w = int(ob.frame.w) if (sent and ob.frame) else None
            h = int(ob.frame.h) if (sent and ob.frame) else None
            if not b64:
                cap = self.deskd.call("capture", {"max_width": self.cfg.capture_max_width,
                                                  "format": "jpeg", "quality": 0.6,
                                                  "out": "b64"}) or {}
                b64, w, h = cap.get("b64"), cap.get("w"), cap.get("h")
            if not b64:
                return
            d = os.path.join(self.cfg.state_dir, "frames", task.id)
            os.makedirs(d, mode=0o700, exist_ok=True)
            name = "%03d.jpg" % task.cycles
            fd = os.open(os.path.join(d, name),
                         os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_NOFOLLOW", 0), 0o600)
            with os.fdopen(fd, "wb") as fh:
                fh.write(base64.b64decode(b64))
            self.journal.write(task.id, "frame", {"file": "frames/%s/%s" % (task.id, name),
                                                  "w": w, "h": h, "sent_to_model": sent})
        except Exception as e:   # a record-keeping failure must not stop a task
            self.journal.write(task.id, "frame", {"error": str(e)[:200]})

    def _messages(self, task: Task, ob: Observation):
        self._guide(task, ob)
        self._finder_search_seen(task, ob)
        items_now = items_of(ob)
        prev_items = task.prev_items
        # the element list itself shows what the last steps did when its named things changed
        listed = bool(prev_items) and (prev_items.get("app") != items_now.get("app") or
                                       prev_items.get("window") != items_now.get("window") or
                                       set(prev_items.get("names") or {}) != set(items_now.get("names") or {}))
        task.pic_moved = None
        _wrote(task, [v for c in ob.by_idx.values() for v in (c.label, c.value)])
        self._picture_since(task, ob, listed)
        pic = self._planner_picture(task, ob)
        task.pic_sent = pic is not None
        if task.pic_watch > 0:
            task.pic_watch -= 1
        self._looked_again(task)
        if self.skills and task.skills_ready is None:
            self._start_skills(task)        # a task that did not begin through _begin
        if task.skills_ready is not None and task.cycles == 0 and not task.skills_ready.is_set() and \
                not (self.cfg.instant and instant_command(task.goal, ob, installed_apps() + list(ob.apps))):
            task.skills_ready.wait(self.cfg.skills_wait_s)      # late, they join from the next look on
        task.sent_rev = task.goal_rev
        goal_text = prompts.goal_message(task.goal, task.corrections, task.context,
                                         guides=list(task.guides.values()), manual=self.help is not None,
                                         plan=task.outline, sight=self._can_look(),
                                         facts=[t for _, t in self.memory.facts()] if self.memory is not None else None,
                                         skills=task.skills)
        if task.prefix_hash is None:
            task.prefix_hash = hashlib.sha256((prompts.SYSTEM + goal_text).encode()).hexdigest()[:16]
            self.journal.write(task.id, "prompt_prefix", {"hash": task.prefix_hash,
                                                          "system": prompts.SYSTEM, "goal": goal_text})
        notes = list(task.notes)
        hint = self._recall(task, ob)
        if hint:
            notes.append(hint)
        if self.cfg.nudge_after_steps and task.steps >= self.cfg.nudge_after_steps:
            notes.append("You have taken %d steps on this goal. If the last few got no closer, stop now: "
                         "done with what you found, or ask." % task.steps)
        dc, task.drag_check = task.drag_check, None
        told = _drag_outcome(dc, ob) if dc else None
        if told:
            notes.append(told)
        wc, task.win_check = task.win_check, None
        told = _window_moved(wc, ob) if wc else None
        if told:
            notes.append(told)
        notes.extend(self._panel_notes(task, ob))
        self._ask_keep(task, ob)
        here = ob.window.get("document") if isinstance(ob.window, dict) else None
        places = [("%s (seen earlier in this task; it may be closed now): its file is %s" if ' window "' in n
                   else "%s is at %s") % (n, p) for n, p in task.places.items() if p != here]
        # what this look shows that the look the planner last saw did not
        obs_text = ob.to_text(task.recent, show_apps=True, note=" ".join(notes) if notes else None,
                              places=places, menus=self._menu_tops(ob), said=task.said,
                              changes=self._menu_changes(task, ob, changes_between(task.prev_items, items_now)),
                              kept=_keep_text(task.seen_text, ob),
                              saw=[] if self._sees() else ["%s: %s" % kv for kv in task.saw.items()],
                              working=None if task.unread_reply else task.working,
                              earlier=self.cfg.earlier_steps)
        task.prev_items = items_now
        task.last_look = obs_text
        use_vision = ob.image_b64 is not None and self.vision is not None
        client = self.vision if use_vision else self.planner
        self._owl_call = bool(use_vision and owl.is_owl(self.vision.model, self.cfg.vision_style))
        self._tars_call = bool(use_vision and not self._owl_call and
                               tars.is_tars(self.vision.model, self.cfg.vision_style))
        if self._owl_call:
            # a model trained to operate a computer from the picture: the goal, its own earlier
            # steps and pictures, and what the pilot has to tell it, in the layout it was trained on
            goal = one_line(task.goal, 2000)
            if task.corrections:
                goal += " (Corrections, latest wins: %s)" % "; ".join(one_line(c, 400) for c in task.corrections)
            msgs = owl.messages(goal, task.owl_turns, ob.image_b64, " ".join(notes) if notes else None,
                                list(task.guides.values()) or None, self.cfg.owl_image_turns)
            self.journal.write(task.id, "model_request", {
                "prefix": task.prefix_hash, "style": "owl", "model": client.model, "turns": len(task.owl_turns),
                "image": ob.image_hash, "observation": obs_text[:6000]})
            return msgs, client
        if self._tars_call:
            # this kind of model decides from the picture alone, in its own format
            msgs = tars.messages(goal_text, task.recent, ob.image_b64,
                                 " ".join(notes) if notes else None)
            self.journal.write(task.id, "model_request", {
                "prefix": task.prefix_hash, "style": "tars", "model": client.model,
                "image": ob.image_hash, "observation": obs_text[:6000]})
            return msgs, client
        if ob.image_b64 and (use_vision or not self._planner_no_images):
            content = [{"type": "text", "text": obs_text},
                       {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64," + ob.image_b64}}]
        elif pic is not None:
            content = [{"type": "text", "text": obs_text + "\n" + prompts.PICTURE},
                       {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64," + pic[0]}}]
        else:
            content = obs_text
        msgs = [{"role": "system", "content": prompts.SYSTEM},
                {"role": "user", "content": goal_text}]
        unread, task.unread_reply = task.unread_reply, None
        if unread:
            # its own last reply, the one the note in this look calls "your last reply"
            msgs.append({"role": "assistant", "content": unread})
        msgs.append({"role": "user", "content": content})
        self.journal.write(task.id, "model_request", {"prefix": task.prefix_hash,
                                                      "observation": obs_text[:6000],
                                                      "image": ob.image_hash or (pic[1] if pic else None),
                                                      "model": client.model if client else None})
        return msgs, client

    def _ask_keep(self, task: Task, ob: Observation) -> None:
        """A document app writes changes into the file it has open, by itself. When a file from
        before the task is open in front, ask once, off the loop's thread, whether the request
        changes that file, makes a new one out of it, or only reads it. The planner knew the rule
        and was reminded of it at the right moment, and still cropped the original (0 of 3 made
        a copy); asked this one question it answers right."""
        path = _front_file(ob)
        if not self.cfg.keep_originals or not path or path in task.keep or len(task.keep) >= 6:
            return
        try:
            born = getattr(os.stat(path), "st_birthtime", None)
        except OSError:
            return
        if born is None or born > time.time() - (time.monotonic() - task.t0) - 1.0:
            return                      # made during this task: it is ours to change
        k = task.keep[path] = {"ready": threading.Event(), "word": None, "done": False}

        def work():
            t0 = time.monotonic()
            word = ""
            try:
                word = self._side_ask(prompts.KEEP_SYSTEM, prompts.keep_ask(task.goal, os.path.basename(path)), 4)
            except Exception as e:      # an aid: without an answer the task goes on as before
                word = "(%s)" % type(e).__name__
            m = re.search(r"\b(change|copy|read)\b", word.lower())     # it may dress the word up: **copy**.
            k["word"] = m.group(1) if m else word.strip().lower()
            k["ready"].set()
            self.journal.write(task.id, "keep", {"file": os.path.basename(path), "word": one_line(k["word"], 40),
                                                 "ms": round((time.monotonic() - t0) * 1000, 1)})
        threading.Thread(target=work, daemon=True, name="pilot-keep").start()

    def _copy_first(self, task: Task, ob: Observation, raw: Dict[str, Any]) -> Optional[Dict[str, Any]]:
        """The menu command that makes a copy, when `raw` is about to change a file that has to
        end up as it was; None when it is not, or when that has been seen to."""
        path = _front_file(ob)
        k = task.keep.get(path) if path else None
        if k is None or k["done"]:
            return None
        do = raw.get("do")
        names = [str(p).strip().lower() for p in raw.get("path") or []] if do == "menu" else []
        if "duplicate" in names or (do == "key" and str(raw.get("combo")).lower() in ("cmd+shift+s", "shift+cmd+s")):
            k["done"] = True            # the planner is making one itself
            return None
        if do not in CHANGES_A_FILE or names[:1] == ["file"] or _only_picks(ob, raw) or \
                (do == "key" and not _edits(ob, raw)):
            return None
        k["ready"].wait(self.cfg.keep_wait_s)
        # A file the request only reads has to stay as it is just as much. Looking around in it is
        # fine; live, the planner built the new document inside one, and the original was changed.
        if k["word"] != "copy" and not (k["word"] == "read" and _edits(ob, raw)):
            return None
        k["done"] = True
        name = one_line(os.path.basename(path), 80)
        self.journal.write(task.id, "copy_first", {"file": name, "before": do})
        return {"do": "menu", "path": ["File", "Duplicate"], "_of": "copy_first",
                "_note": 'Made a copy of "%s" with File > Duplicate, because that file has to stay as it is. The window in '
                         'front is the copy: do the work there, and do not go back to the original.' % name}

    def _panel_notes(self, task: Task, ob: Observation) -> List[str]:
        """Ground truth about a Save or Open panel, from the screen and the disk: that it is
        in another folder with the same name as the one this task works in (before the save),
        and where the file went or did not go (after it)."""
        out = []  # type: List[str]
        in_panel = file_panel(ob)
        if in_panel and task.panel_told < 3:
            mm = panels.mismatch(ob, task.places)
            if mm:
                where, known, odd = mm
                task.panel_told += 1
                out.append('This panel is in a folder called "%s", but NOT the one this task works in (%s): %s. '
                           'Two folders have that name. Send goto "%s" to take the panel to the task\'s one, then save.'
                           % (where, known, ('it lists "%s", which is not there' % one_line(odd, 60)) if odd
                              else "it lists nothing and that folder has files", where))
                self.journal.write(task.id, "panel_mismatch", {"where": where, "odd": one_line(odd, 60)})
            else:
                other = panels.elsewhere(ob, task.places)
                if other and other[0] not in task.panel_places:
                    task.panel_places.add(other[0])
                    out.append('This panel is in the folder "%s", which this task has not used so far (it has used: %s). '
                               'If the file belongs in one of those, send goto "%s" before pressing the panel\'s button.'
                               % (other[0], ", ".join('"%s"' % k for k in other[1]), other[1][0]))
                    self.journal.write(task.id, "panel_elsewhere", {"where": other[0], "used": other[1]})
        pc = task.panel_commit
        if pc and not in_panel:
            asking = any(c.role == "AXButton" and (c.label or "").strip().lower() in ("replace", "cancel")
                         for c in ob.candidates)
            pc["looks"] = pc.get("looks", 0) + 1
            if asking and pc["looks"] < 4:
                return out          # an alert is still asking: nothing is written yet
            task.panel_commit = None
            dirs = panels.known_dirs(task.places)
            got = panels.written(dirs, pc["name"], pc["t"]) if pc.get("name") and dirs else None
            self.journal.write(task.id, "panel_commit", {"name": one_line(pc.get("name"), 80), "where": pc.get("where"),
                                                         "found": bool(got)})
            if got:
                out.append("Saved: %s is on the disk (written just now)." % got)
            elif pc.get("name") and dirs:
                same = [d for d in dirs if pc.get("where") and os.path.basename(d.rstrip("/")) == pc["where"]]
                out.append('No file called "%s" was written in %s. The panel was in a folder called "%s"%s. '
                           'Do the save again and send goto "<folder name>" in the panel before pressing %s.'
                           % (one_line(pc["name"], 80), same[0] if same else "any folder this task has seen",
                              pc.get("where") or "?", ", a different folder with the same name" if same else "",
                              pc.get("button") or "Save"))
        return out

    def _ask(self, task: Task, question: str):
        question = one_line(question, 300)
        task.waiting_answer = True
        self.emit("caption", text=question, role="assistant")
        self._overlay("overlay.caption", text=question, role="assistant", ttl_ms=15000)
        if task.source == "voice" and self.cfg.speak_done:
            self._speak(question)
        self.journal.write(task.id, "ask", {"question": question})
        self._set_state("idle", "waiting for your answer")

    # ------------------------------------------------------------------
    # goto: a folder by name
    # ------------------------------------------------------------------
    def _menu_changes(self, task: Task, ob: Observation, changes: List[str]) -> List[str]:
        """`changes` with what the front app's closed menus show the last
        steps did: a new name on the undo command, commands that became
        available. A read through accessibility; nothing opens. It tells the
        planner its step took effect where the element list cannot (a
        selection in a picture, a crop, a paste)."""
        pid = (ob.app or {}).get("pid")
        prev, task.menu_state = task.menu_state, None
        if not self.cfg.menu_changes or not self.cfg.menu_commands or pid is None:
            return changes
        try:
            listing = self.deskd.call("menus", {"pid": pid, "max_items": 2000,
                                                "max_ms": self.cfg.menu_changes_ms}, timeout=2.0) or {}
        except DeskdError:
            return changes
        cur = menu_names.state(listing)
        cur["pid"] = pid
        task.menu_state = cur
        if not prev or prev.get("pid") != pid:
            return changes
        lines = menu_names.state_changes(prev, cur)
        if not lines:
            return changes
        self.journal.write(task.id, "menu_changes", {"ms": listing.get("ms"), "lines": lines,
                                                     "items": len(cur["on"]), "cut": cur["cut"]})
        return [c for c in changes if c != NOTHING_CHANGED] + lines

    def _menu_called(self, ob: Observation, name: str) -> Optional[str]:
        """The menu of the app in front that has exactly this name ("Window", "the window menu"), or None."""
        t = re.sub(r"^the\s+|\s+menu$", "", (name or "").strip().lower())
        return None if ob.behind else next((m for m in self._menu_tops(ob) or [] if m.strip().lower() == t), None)

    def _menu_tops(self, ob: Observation) -> Optional[List[str]]:
        """The frontmost app's menu names for the planner's view, read once
        per app (a closed-menu walk through accessibility; nothing opens)."""
        pid = (ob.app or {}).get("pid")
        if not self.cfg.menu_commands or pid is None:
            return None
        if pid not in self._menu_names:
            try:
                r = self.deskd.call("menus", {"pid": pid, "titles_only": True}, timeout=3.0) or {}
                self._menu_names[pid] = menu_names.top_titles(r.get("menus") or [])
            except DeskdError:
                self._menu_names[pid] = []
            if len(self._menu_names) > 40:
                self._menu_names.pop(next(iter(self._menu_names)))
        return self._menu_names[pid] or None

    def _resolve_name(self, task: Task, ob: Observation, raw: Dict[str, Any], batch: int,
                      epoch_box: List[int], cur_box: List[Observation]):
        """`press "Save"` as the same command with that element's number, and
        the look it was found in; or the outcome for _act when nothing, or
        more than one thing, has that name. The first command of a reply is
        looked up in what the planner saw. A later one gets a fresh look, and
        a moment for a sheet or dialog to finish appearing."""
        name = one_line(raw.get("name"), 120)
        role = raw.get("role") if isinstance(raw.get("role"), str) else None
        cur = cur_box[0]
        deadline = time.monotonic() + (self.cfg.name_wait_ms / 1000.0 if batch > 0 else 0.0)
        while True:
            if batch > 0:
                fresh = self._fresh_look(task, ob)
                if isinstance(fresh, str):
                    return fresh
                cur = cur_box[0] = fresh
            c, same = find_named(cur, name, role)
            num = raw.get("num")
            if isinstance(num, int) and c is None:
                # the planner also wrote a number: it settles which of several
                # same-named things was meant, and in the look the planner
                # itself read it stands when the name alone finds nothing
                # (a name it shortened, or the text of a row's first column)
                if same:
                    c = next((x for x in same if x.idx == num), None)
                    if c is not None:
                        same = []
                elif batch == 0 and num in cur.by_idx:
                    c = cur.by_idx[num]
            if c is not None or same or time.monotonic() >= deadline:
                break
            with self._cv:
                if self.epoch != epoch_box[0] or self.stopped:
                    return "abandon"
                self._cv.wait(0.15)
        if c is None and not same and raw.get("do") in _SIGHT_VERBS and self.sight is not None:
            at = self._by_sight(task, cur, name if not role else "%s %s" % (name, role), epoch_box)
            if at == "abandon":
                return "abandon"
            if at is not None:
                out = {k: v for k, v in raw.items() if k not in ("name", "role", "num")}
                out["do"] = _SIGHT_VERBS[raw["do"]]
                out["target"] = {"x": at[0], "y": at[1]}
                task.notes.append('"%s" is not in the element list; it was found by looking at the screen and clicked '
                                  "there. Check what changed before relying on it." % name)
                return out, cur
        menu = self._menu_called(cur, name) if c is None and not role and raw.get("do") in ("press", "click") else None
        if menu:
            # Live: `press "Window"` three times for the Window menu, answered each time with the three
            # controls that have the word in their name, until the task was given up.
            self._resolve_menu(task, cur, {"do": "menu", "path": [menu]})
            if same:
                task.notes.append('On the screen itself, these are named "%s": %s. For one of them, use its number.'
                                  % (name, ", ".join('%d %s "%s"' % (x.idx, short_role(x.role), one_line(x.label, 60))
                                                     for x in same[:6])))
            return "stop"
        if c is None:
            task.invalid += 1
            what = '%s "%s"' % (raw.get("do"), name)
            if same:
                task.notes.append('%s was not run: %d elements are named "%s": %s. Use the number of the one you mean.'
                                  % (what, len(same), name,
                                     ", ".join('%d %s "%s"' % (x.idx, short_role(x.role), one_line(x.label, 60))
                                               for x in same[:6])))
            else:
                task.notes.append('%s was not run: nothing on the screen is named "%s". Use a name or a number '
                                  "from the element list; for something not shown, find or key cmd+space." % (what, name))
            self.journal.write(task.id, "dropped", {"action": what, "reason": "ambiguous name" if same else "no such name"})
            self.emit("step", n=task.steps + 1, action={"do": str(raw.get("do"))[:20], "desc": what[:120]},
                      risk="low", ok=False, error="ambiguous name" if same else "no such name",
                      ms=_ms(0, 0, 0, 0, 0), via="key")
            return "stop"
        out = {k: v for k, v in raw.items() if k not in ("name", "role", "num")}
        out["target"] = c.idx
        return out, cur

    def _open_what_is_meant(self, task: Task, cur: Observation, raw: Dict[str, Any]):
        """`open "report.pdf"` and `activate "report.pdf"`: the planner named
        a file or a window where the command takes an app. The same command
        for what it meant, or None when the name is an app, an address or a
        path (the command already handles those) or cannot be found. A file
        on screen is opened the way a person would, by a double click on its
        row; one in the folder the window shows is opened by its path; an
        open window is brought forward through the app's Window menu."""
        name = raw.get("app")
        if not isinstance(name, str) or not name.strip():
            return None
        name = name.strip()
        low = name.casefold()
        if name.startswith(("/", "~")) or "://" in name or web_host(name) or bare_site(name):
            return None
        apps = {x.casefold() for x in installed_apps()}
        if low in apps or low + ".app" in apps or (low.endswith(".app") and low[:-4] in apps):
            return None
        try:
            running = self.deskd.call("apps", {}, timeout=1.0) or []
        except DeskdError:
            running = []
        if isinstance(running, dict):
            running = running.get("apps") or []
        if any(isinstance(x, dict) and low in ((x.get("name") or "").casefold(), (x.get("bundle_id") or "").casefold())
               for x in running):
            return None
        if raw.get("do") == "open":
            c, _ = find_named(cur, name)
            if c is not None and c.role in ROW_ROLES:
                return {"do": "double_click", "target": c.idx, "_of": "open"}
            here = one_line((cur.window or {}).get("document"), 1000)
            if here.startswith("file://"):
                here = urllib.parse.unquote(here[7:])
            here = os.path.expanduser(here)
            path = os.path.join(here, name) if here.startswith("/") and os.path.isdir(here) else ""
            if path and os.path.exists(path) and os.path.dirname(os.path.normpath(path)) == os.path.normpath(here):
                return {"do": "open", "app": path, "_of": "open"}
        pid = (cur.app or {}).get("pid")
        if pid:
            try:
                listing = self.deskd.call("menus", {"pid": pid, "max_items": 2000, "max_ms": 800}, timeout=3.0) or {}
            except DeskdError:
                listing = {}
            want = _norm_title(name)
            hits = [p for p, _ in menu_names._leaves(listing.get("menus") or [])
                    if len(p) == 2 and p[0] == "Window" and
                    (_norm_title(p[1]) == want or _norm_title(p[1]).startswith(want + " "))]
            if len(hits) == 1:
                return {"do": "menu", "path": list(hits[0]), "_of": raw["do"]}
        return None

    def _by_sight(self, task: Task, cur: Observation, name: str, epoch_box: List[int]):
        """Where the thing called `name` is, by asking the local screen model
        to point at it in a fresh screenshot: (x, y) in the look's own 0..1000
        coordinates, None when it cannot say, "abandon" when the person took
        over meanwhile. For what the element list cannot show: a drawn canvas,
        a picture, a control with no accessible name. The click that follows
        is checked and reviewed like any other click at a point."""
        fam = self.cfg.sight_family
        t0 = time.monotonic()
        call = ModelCall()
        try:
            cap = self.deskd.call("capture", {"max_width": self.cfg.capture_max_width, "format": "jpeg",
                                              "quality": 0.6, "out": "b64"}) or {}
            b64 = cap.get("b64")
            if not b64:
                raise ValueError("no screenshot")
            frame = Frame.from_capture(cap)
            with self._cv:
                if self.epoch != epoch_box[0] or self.stopped:
                    return "abandon"
                self._call = call
            ex = grounders.request_extras(fam)
            limit = int(ex.pop("max_tokens", 96) or 96)
            ex.pop("temperature", None)     # the client already sends 0
            for _ in self.sight.stream(grounders.build_messages(fam, name, b64), call, limit, ex or None):
                pass
            text = call.text
            pt = grounders.parse(fam, text or "", int(frame.w), int(frame.h))
        except ModelCancelled:
            return "abandon"
        except (DeskdError, ModelError, ValueError, OSError) as e:
            self.journal.write(task.id, "sight", {"name": name, "found": False, "error": one_line(e, 200),
                                                  "ms": round((time.monotonic() - t0) * 1000)})
            return None
        finally:
            with self._cv:
                if self._call is call:
                    self._call = None
        ms = round((time.monotonic() - t0) * 1000)
        if pt is None:
            self.journal.write(task.id, "sight", {"name": name, "found": False, "ms": ms, "model": self.sight.model})
            return None
        x, y = frame.to_screen(pt.nx, pt.ny)
        if cur.frame is None:
            cur.frame = frame
        nx, ny = cur.frame.to_norm(x, y)
        self.journal.write(task.id, "sight", {"name": name, "found": True, "x": round(x), "y": round(y), "ms": ms,
                                              "model": self.sight.model})
        return nx, ny

    def _can_look(self) -> bool:   # see LOOK_TURNS
        return self.sight is not None and self.cfg.sight_family == "qwen"

    def _looked_again(self, task: Task) -> None:
        """What the last look saw stays in front of the planner for a few turns: it has to
        pick a tool and then use the places, and it does not carry numbers in its head.
        Not for longer, because the picture it describes will have changed."""
        if task.looked and task.looked_ttl > 0:
            task.looked_ttl -= 1
            if not any(n.startswith(task.looked[:60]) for n in task.notes):
                task.notes.append(task.looked)
        elif task.looked:
            task.looked = None

    def _sees(self) -> bool:
        """The planner reads pictures itself (one model does both jobs)."""
        return self.cfg.planner_sees and self._can_look() and not self._planner_no_images

    def _planner_picture(self, task: Task, ob: Observation) -> Optional[Tuple[str, str]]:
        """The screen with only the front window on it, for the planner's own request, and a
        digest of it; None when there is nothing to show. Only while a picture is being
        worked on (a look opens it, a step that changes it keeps it open): most steps are
        decided from the element list, and a picture makes a reply slower. The helper paints
        the rest of the screen out, so the person's other windows are not sent and a place in
        the picture is the place `click` and `drag` take."""
        if not self._sees() or task.pic_watch <= 0 or ob.image_b64 or self.stopped:
            return None
        if task.look_shot is None or (ob.app or {}).get("pid") != task.look_shot[2]:
            return None
        wf = ob.window.get("frame") if isinstance(ob.window, dict) else None
        if not (isinstance(wf, (list, tuple)) and len(wf) == 4 and wf[2] >= 80 and wf[3] >= 80):
            return None
        try:
            cap = self.deskd.call("capture", {"max_width": self.cfg.capture_max_width, "format": "jpeg", "quality": 0.7,
                                              "out": "b64", "keep": [round(float(v)) for v in wf]}) or {}
        except (DeskdError, ValueError, OSError):
            return None
        # a helper that does not know `keep` answers with the whole screen: that is not sent
        if not cap.get("b64") or cap.get("kept") is not True:
            return None
        return cap["b64"], hashlib.sha256(cap["b64"].encode()).hexdigest()[:12]

    def _cut(self, rect: Any, params: Dict[str, Any]) -> Dict[str, Any]:
        """A picture of one part of the screen, for the screen model. A long thin part is sent inside a
        better-shaped picture, the rest of it painted out: a model that finds things to within 4 in 1000 in an
        ordinary picture was 30 to 700 off in a strip, so every drag on a trim bar landed on the title bar."""
        rect = [round(float(v)) for v in rect]
        region = _well_shaped(rect, self.display_frame)
        if region != rect:
            cap = self.deskd.call("capture", dict(params, region=region, keep=rect)) or {}
            # a helper that does not know `keep` shows what is around it: that is not sent
            if cap.get("b64") and cap.get("kept") is True:
                return cap
        return self.deskd.call("capture", dict(params, region=rect)) or {}

    def _window_shot(self, cur: Observation, max_width: Optional[int] = None) -> Tuple[str, Frame, str]:
        """The front window as a small jpeg for the screen model, where it is on the screen,
        and a digest of it. The window alone: less for the model to read, and nothing of the
        person's other windows; the whole screen only when the window is partly off it."""
        params = {"max_width": min(self.cfg.capture_max_width, max_width or self.cfg.look_max_width), "format": "jpeg",
                  "quality": 0.7, "out": "b64"}
        wf = cur.window.get("frame") if isinstance(cur.window, dict) else None
        cap = None
        if isinstance(wf, (list, tuple)) and len(wf) == 4 and wf[2] >= 80 and wf[3] >= 80:
            try:
                cap = self._cut(wf, params)
            except (BadRequest, NotFound):
                cap = None
        if not cap:
            cap = self.deskd.call("capture", params) or {}
        b64 = cap.get("b64")
        if not b64:
            raise ValueError("no screenshot")
        return b64, Frame.from_capture(cap), hashlib.sha256(b64.encode()).hexdigest()[:12]

    def _picture_since(self, task: Task, ob: Observation, listed: bool = False) -> None:
        """After steps taken on a picture the planner has just looked at: what they did to
        it, from the screen model shown the window before and after. The element list
        does not change when a picture is cropped, drawn on or selected in, so live the
        planner cropped a picture, could not tell, and cropped it again four times. An
        unchanged picture costs one capture and no model call. When the element list
        did change (`listed`: files moved, a row renamed) it already says what happened,
        and the model is not asked: in a file list it took 5 s a step and once reported
        a deletion that was a scroll."""
        shot = task.look_shot
        if (shot is None or not self._can_look() or task.steps <= task.look_steps or task.pic_watch <= 0
                or task.pic_diffs >= PIC_DIFFS_MAX or (ob.app or {}).get("pid") != shot[2] or self.stopped):
            return
        task.look_steps = task.steps
        t0 = time.monotonic()
        try:
            b64, _, digest = self._window_shot(ob, self.cfg.diff_max_width)
        except (DeskdError, ValueError, OSError):
            return
        said, err = "", None
        if self._sees():
            # it is about to see the picture itself: only whether it changed is worked out here
            same = digest == shot[1]
            task.pic_moved = not same
            task.look_shot = (b64, digest, shot[2])
            self.journal.write(task.id, "picture_diff", {"ms": round((time.monotonic() - t0) * 1000), "same": same,
                                                         "said": None, "error": None, "skipped": "seen"})
            if same and not listed:
                task.notes.append("Seen in the front window: the picture is as it was at your last look. The steps "
                                  "since then did not change it.")
            elif not same:
                task.pic_watch = LOOK_TURNS
                task.looked, task.looked_ttl = None, 0
            return
        if listed:
            task.look_shot = (b64, digest, shot[2])     # the new starting point, nothing asked
            self.journal.write(task.id, "picture_diff", {"ms": round((time.monotonic() - t0) * 1000), "same": None,
                                                         "said": None, "error": None, "skipped": "listed"})
            return
        if digest != shot[1]:
            task.pic_diffs += 1
            call = ModelCall()
            prev = None
            try:
                with self._cv:
                    if self.stopped:
                        return
                    prev, self._call = self._call, call
                self._caption("Checking what that did to the picture.", "status", 6000)
                for _ in self.sight.stream(grounders.diff_messages(shot[0], b64), call, 80, {"reasoning_effort": "none"}):
                    pass
                said = one_line(grounders.strip_thinking(call.text or ""), 300)
            except ModelCancelled:
                return
            except (ModelError, ModelTimeout, ModelUnavailable, ValueError, OSError) as e:
                err = one_line(e, 160) or type(e).__name__
            finally:
                with self._cv:
                    if self._call is call:
                        self._call = prev
        same = digest == shot[1] or said.strip(" .").lower() == "nothing changed"
        task.pic_moved = None if err else not same
        self.journal.write(task.id, "picture_diff", {"ms": round((time.monotonic() - t0) * 1000), "same": same,
                                                     "said": said or None, "error": err})
        task.look_shot = (b64, digest, shot[2])
        if err or (not same and not said):
            return
        if same:
            task.notes.append("Seen in the front window: the picture is as it was at your last look. The steps "
                              "since then did not change it.")
            return
        task.pic_watch = LOOK_TURNS       # the picture is being worked on: keep watching what each step does
        task.looked, task.looked_ttl = None, 0
        task.notes.append("Seen in the front window, compared with your last look: %s Places from that look may "
                          "have moved; look again before you click or drag by place." % (said if said[-1:] in ".!?" else said + "."))
        task.recent.append("(the picture changed: %s)" % one_line(said, 90))

    def _sight_stream(self, messages: List[Dict[str, Any]], call: ModelCall, max_tokens: int,
                      extra: Optional[Dict[str, Any]] = None) -> Tuple[str, str]:
        """One request to the eyes, as (the model that answered, its text). With backup eyes, a request
        the main eyes have not begun to answer within cfg.backup_after_s, or that they failed, is asked
        of the backup as well, and the first whole answer is kept; the other request is closed. On a busy
        shared server the planner's own looks took up to 42 s; a small model on this Mac answered the same
        looks in 2 to 7 s, in the same place a little more than half the time. `call` is the handle a stop
        cancels, and a stop ends both requests."""
        spare_client = self.backup_sight
        if spare_client is None:
            for _ in self.sight.stream(messages, call, max_tokens, extra):
                pass
            return self.sight.model, call.text
        done = queue.Queue()  # type: queue.Queue

        def run(client: ModelClient, c: ModelCall) -> None:
            try:
                for _ in client.stream(messages, c, max_tokens, extra):
                    pass
                done.put((c, None))
            except Exception as e:      # handed to the waiting thread
                done.put((c, e))

        threading.Thread(target=run, args=(self.sight, call), name="eyes", daemon=True).start()
        try:
            got = done.get(timeout=max(0.0, self.cfg.backup_after_s))
        except queue.Empty:
            got = done.get() if call.text else None     # already answering: theirs is the better answer
        main_err = None  # type: Optional[Exception]
        if got is not None:
            if got[1] is None:
                return self.sight.model, call.text
            if call.cancelled or isinstance(got[1], ModelCancelled):
                raise got[1]
            main_err = got[1]
        spare = ModelCall()
        threading.Thread(target=run, args=(spare_client, spare), name="backup-eyes", daemon=True).start()
        pending = 1 if got is not None else 2
        spare_err = None  # type: Optional[Exception]
        while pending:
            try:
                c, e = done.get(timeout=0.25)
            except queue.Empty:
                c, e = None, None
            if call.cancelled:          # a stop: nothing of either is wanted
                spare.cancel()
                raise ModelCancelled("cancelled")
            if c is None:
                continue
            pending -= 1
            if c is spare and e is None and not spare.text.strip():
                e = ModelError("the backup eyes gave an empty answer")
            if e is None:
                (spare if c is call else call).cancel()
                return (self.sight.model, call.text) if c is call else (spare_client.model, spare.text)
            if c is call:
                main_err = e
            else:
                spare_err = e
        raise main_err or spare_err or ModelError("no answer")

    def _look(self, task: Task, cur: Observation, raw: Dict[str, Any], epoch_box: List[int]) -> Optional[str]:
        """`look`, `look "a thing"`, `look "a question?"`: what the front window's picture,
        page or canvas shows, from the local screen model, as a note for the planner's next
        turn. Alone it lists what is drawn and where; with words it finds that thing; with
        a question it answers it. Places are given in the look's own 0..1000 coordinates,
        the ones `click X Y` and `drag X1 Y1 to X2 Y2` take, so a described part of a
        picture can be clicked or dragged across. Only the front window is sent to the
        model, and only to the model this session was started with. Nothing on the screen
        is touched. Returns "abandon" when the person took over meanwhile."""
        q = one_line(raw.get("query"), 160)
        if not self._can_look():
            task.invalid += 1
            task.notes.append("look was not run: this session has no way to look at pictures. Work from the "
                              "element list and the app's menus.")
            return None
        kind = "list" if not q else ("ask" if q.endswith("?") else "find")
        t0 = time.monotonic()
        call = ModelCall()
        prev = None
        boxes, answer, err, frame, digest, cached = [], "", None, None, "", None
        shown = cut = False
        eyes = self.sight.model if self.sight is not None else ""     # the model that answered this look
        inner, closer_ms = None, None   # what a close-up of the one thing found shows inside it, as screen points
        try:
            b64, frame, digest = self._window_shot(cur)
            # a smaller copy to compare later ones with: two of these cost the screen model half the time
            small = self._window_shot(cur, self.cfg.diff_max_width)
            task.look_shot = (small[0], small[2], (cur.app or {}).get("pid"))
            task.look_steps, task.pic_watch = task.steps, LOOK_TURNS
            cached = task.look_cache.get((digest, kind, q.lower()))
            if kind == "list" and self._sees():
                shown = True        # the picture itself goes into the planner's next request: nothing to ask
            elif cached is not None:
                boxes, answer, inner = list(cached[0]), cached[1], cached[2]     # the same picture, the same question
            else:
                with self._cv:
                    if self.epoch != epoch_box[0] or self.stopped:
                        return "abandon"
                    prev, self._call = self._call, call
                self._caption("Looking at the picture.", "status", 6000)
                said = ""
                try:
                    eyes, said = self._sight_stream(grounders.look_messages(kind, q, b64), call,
                                                    {"ask": 160, "find": 1100}.get(kind, 500), {"reasoning_effort": "none"})
                except ModelTimeout:
                    # On a busy machine a list of 13 pictures ran out of time twice, everything it had
                    # named was thrown away, and the planner went on by guessing: keep what is there.
                    said = call.text or ""
                    cut = kind != "ask" and bool(grounders.parse_boxes(said))
                    if not cut:
                        raise
                text = grounders.strip_thinking(said or "")
                if kind == "ask":
                    answer = one_line(text, 400)
                else:
                    boxes = grounders.parse_boxes(text, grounders.LOOK_MANY if kind == "find" else 12)
            if kind == "find" and boxes and inner is None and self.cfg.look_closer:
                # The whole window told a screen model a trim bar was all sound; a close-up of the bar showed
                # where the sound began and ended. So a small thing, or one the planner looks for a second
                # time on the same picture, is looked at again close up, and what is inside it is listed.
                rect = _close_rect(frame, boxes[0], cur.window.get("frame") if isinstance(cur.window, dict) else None)
                if rect is not None and (cached is not None or (len(boxes) == 1 and
                                                                 min(rect[4], rect[5]) <= self.cfg.look_closer_px)):
                    t1 = time.monotonic()
                    try:
                        cap = self._cut(rect[:4], {"max_width": self.cfg.look_max_width, "format": "jpeg",
                                                   "quality": 0.8, "out": "b64"})
                        if cap.get("b64"):
                            with self._cv:
                                if self.epoch != epoch_box[0] or self.stopped:
                                    return "abandon"
                                if cached is not None:
                                    prev = self._call      # no call of this look is registered yet
                                call = ModelCall()
                                self._call = call
                            self._caption("Looking closer.", "status", 6000)
                            _, close_said = self._sight_stream(
                                grounders.look_messages("close", boxes[0][0] or q, cap["b64"]), call, 400,
                                {"reasoning_effort": "none"})
                            cf = Frame.from_capture(cap)
                            inner = []
                            for label, x1, y1, x2, y2 in grounders.parse_boxes(grounders.strip_thinking(close_said or ""), 8):
                                if (x2 - x1) * (y2 - y1) >= 850000:
                                    continue      # the thing itself, not something inside it
                                inner.append((label,) + cf.to_screen(x1, y1) + cf.to_screen(x2, y2))
                            closer_ms = round((time.monotonic() - t1) * 1000)
                    except (DeskdError, ModelError, ModelTimeout, ModelUnavailable, ValueError, OSError):
                        inner = None       # the look itself stands; the close-up can be tried again
            if not shown and not cut:
                task.look_cache[(digest, kind, q.lower())] = (list(boxes), answer, inner)
        except ModelCancelled:
            return "abandon"
        except (DeskdError, ModelError, ModelTimeout, ModelUnavailable, ValueError, OSError) as e:
            err = one_line(e, 200) or type(e).__name__
        finally:
            with self._cv:
                if self._call is call:
                    self._call = prev
        ms = round((time.monotonic() - t0) * 1000)
        to_norm = (cur.frame or self.display_frame or frame)
        places = []  # type: List[Tuple[str, int, int, int, int]]
        for label, x1, y1, x2, y2 in boxes:
            ax, ay = to_norm.to_norm(*frame.to_screen(x1, y1))
            bx, by = to_norm.to_norm(*frame.to_screen(x2, y2))
            places.append((one_line(label, 60).replace(";", ",") or "(no name)", ax, ay, bx, by))
        inside = []  # type: List[Tuple[str, int, int, int, int]]
        for label, sx1, sy1, sx2, sy2 in (inner or []):
            inside.append((one_line(label, 60).replace(";", ",") or "(no name)",) + to_norm.to_norm(sx1, sy1)
                          + to_norm.to_norm(sx2, sy2))
        row = {"mode": kind, "query": q, "ms": ms, "model": eyes, "error": err,
               "things": [list(p) for p in places], "answer": answer or None, "image": digest,
               "cached": cached is not None}
        if cut:
            row["cut"] = True
        if inner is not None:
            row["inside"] = [list(p) for p in inside]
        if closer_ms is not None:
            row["closer_ms"] = closer_ms
        self.journal.write(task.id, "look", row)
        key = "look %s %s" % (q.lower(), digest)
        again = key in task.found
        task.found.add(key)
        what = ('look "%s"' % q) if q else "look"
        if err:
            task.invalid += 1
            task.looked, task.looked_ttl = None, 0
            task.notes.append("%s could not be answered (%s). Work from the element list and the app's menus."
                              % (what, err))
            return None
        if shown:
            note = "Looked at the front window: its picture is with this message."
        elif kind == "ask":
            note = "Looked at the front window. %s -> %s" % (q, answer or "(no answer)")
        elif not places:
            note = ("Looked at the front window: %s." % ('"%s" was not seen in it' % q if q else
                                                         "nothing drawn in it could be told apart"))
        else:
            first = places[0]
            note = ("Looked at the front window%s. Each thing with its top-left and bottom-right corner, as x y on "
                    "the screen (0-1000), as it was at that moment: %s. To select the area of one, drag from its "
                    "first corner to its second, like drag %d %d to %d %d; to click one, click X Y in its middle. "
                    "Look again once the picture has changed, moved or zoomed."
                    % (' for "%s"' % q if q else "",
                       "; ".join("%s: %d %d to %d %d" % p for p in places),
                       first[1], first[2], first[3], first[4]))
            if cut or (kind == "find" and len(places) >= grounders.LOOK_MANY):
                note += " The list stops at %d: there may be more. Scroll or ask for a part of them." % len(places)
            if inside:
                note += (" A closer look at %s shows, inside it: %s. To move one of these (a handle to an edge, a knob "
                         "to a mark), drag from its middle to where it should end up."
                         % (first[0], "; ".join("%s: %d %d to %d %d" % p for p in inside)))
        # a close-up made on this call is new to the planner, even when the look itself was a repeat
        again = again and closer_ms is None
        task.looked, task.looked_ttl = note, (LOOK_TURNS if places else 0)
        task.notes.append(note + (" You looked at this same picture before and it has not changed, so looking again "
                                 "cannot tell you more than this. Your next command must change something (press, "
                                 "drag, menu, type, key) or finish: act on what the look showed. Only if it did not "
                                 "tell you what you need, ask a different thing as a question, like look \"which of "
                                 "these is empty?\"." if again else ""))
        if places or (kind == "ask" and answer):
            # The places go stale, what was seen does not. Live, the first look at 13 pictures told which three were
            # the same; two steps later that was gone, and it looked at them for five minutes without getting further.
            title = one_line((cur.window or {}).get("title") or "", 60) if isinstance(cur.window, dict) else ""
            where = "%s%s, %s" % (one_line((cur.app or {}).get("name") or "", 40), ' "%s"' % title if title else "", q or "what is drawn")
            task.saw.pop(where, None)
            task.saw[where] = one_line(answer if kind == "ask" else "; ".join(p[0] for p in places), SAW_CHARS)
            while len(task.saw) > SAW_KEPT:
                task.saw.popitem(last=False)
        task.recent.append("%s -> %s" % (what, ("answered" if kind == "ask" else
                                                "%d things%s" % (len(places), ", %d inside it" % len(inside) if inside else ""))))
        if again:
            task.invalid += 1
            # Told this in a note, the planner sent the same look three more times and the task ended
            # with a question to the user. The same words at temperature 0 get the same reply: let it
            # reason once about what to do with what it already has.
            task.think_next = True
        return None

    def _recall(self, task: Task, ob: Observation) -> Optional[str]:
        """What the notebook holds for this app and goal, once per app per
        task. Hints only: a recalled command is parsed, checked and reviewed
        like any other."""
        nb = self.notebook
        name = (ob.behind or ob.app or {}).get("name")
        if nb is None or not name or name in task.recalled_for:
            return None
        task.recalled_for.add(name)
        try:
            text = nb.recall(name, task.goal, "")
            ids = list(nb.last_recalled)
        except Exception as e:   # the notebook is an aid; a bad file must not stop the task
            self.journal.write(task.id, "recall", {"error": one_line(e, 200)})
            return None
        if not text:
            return None
        task.recalled.extend(ids)
        self.journal.write(task.id, "recall", {"app": one_line(name, 60), "ids": ids})
        return text

    def _learn(self, task_id: str, recalled: List[str], outcome: Any = None) -> Dict[str, Any]:
        """Write down what a finished task taught, and count the notes it used
        as having helped or not. Without a verdict only a save the pilot saw
        on disk counts as success; a bare "done" teaches no recipe."""
        nb = self.notebook
        if nb is None:
            return {"notes": 0, "off": True}
        try:
            rows = self.journal.history(task_id)
            learnt, why = notes_mod.learn_explained(rows, outcome)
            added = nb.add(learnt) if learnt else 0
            oc = notes_mod.outcome_of(rows, outcome)
            if recalled and oc.get("verified") and oc.get("success") is not None:
                nb.record(recalled, bool(oc["success"]))
            out = {"notes": added, "learnt": len(learnt), "verified": bool(oc.get("verified")),
                   "by": oc.get("by"), "why_not": [one_line(w, 160) for w in why[:4]]}
        except Exception as e:
            out = {"notes": 0, "error": one_line(e, 200)}
        self.journal.write(task_id, "learned", out)
        return out

    def verdict(self, task_id: str, ok: bool) -> Dict[str, Any]:
        """A checked outcome for a finished task, from whoever verified it
        (the benchmark's checkers, or the person): the notebook learns from
        it as a verified run."""
        if not isinstance(ok, bool) or not isinstance(task_id, str) or not task_id:
            raise PilotError("bad_request", "task_id and ok (true or false) are required")
        rows = self.journal.history(task_id)
        if not rows:
            raise PilotError("not_found", "no such task")
        if self.task is not None and self.task.id == task_id:
            raise PilotError("busy", "that task is still running")
        ids = []
        for r in rows:
            if r.get("kind") == "recall":
                ids.extend(x for x in (r.get("ids") or []) if isinstance(x, str))
        return self._learn(task_id, ids, ok)

    def _discover_dir(self) -> Optional[str]:
        return os.path.join(self.cfg.state_dir, "discover") if self.cfg.state_dir else None

    def _keep_commands(self, app: Dict[str, Any], listing: Dict[str, Any]):
        """The app's menu commands as a searchable index, remembered for this
        run and (when the whole menu bar was read) on disk for later ones."""
        try:
            ix = discover.get_index(listing, app, None if listing.get("truncated") else self._discover_dir())
        except (OSError, ValueError, TypeError, KeyError):
            try:
                ix = discover.build_index(listing, app)
            except (ValueError, TypeError, KeyError):
                return None
        self._commands[app.get("pid")] = ix
        if len(self._commands) > 20:
            self._commands.pop(next(iter(self._commands)))
        return ix

    def _command_index(self, app: Dict[str, Any], read: bool = True):
        """The index for this app: from this run, else from disk, else (when
        `read`) by reading its menu bar now. None when it cannot be had."""
        pid = app.get("pid")
        if pid is None:
            return None
        ix = self._commands.get(pid)
        if ix is not None:
            return ix
        d = self._discover_dir()
        tops = self._menu_names.get(pid)
        if d and tops:
            try:
                ix = discover.cached_index(d, app, tops)
            except (OSError, ValueError, TypeError, KeyError):
                ix = None
            if ix is not None:
                self._commands[pid] = ix
                return ix
        if not read:
            return None
        try:
            listing = self.deskd.call("menus", {"pid": pid, "max_items": 2000, "max_ms": 2000}, timeout=5.0) or {}
        except DeskdError:
            return None
        return self._keep_commands(app, listing)

    def _plan_first(self, task: Task, messages: List[Dict[str, Any]], epoch0: int) -> str:
        """A goal of several parts is thought through once, with the first look in hand: what is
        already there, the steps, and what done means. Taking one step at a time without thought,
        the planner opened a blank document beside the file it was asked to fill in, and reached
        for a shell to compare pictures; asked for a plan first it did neither. The plan joins the
        goal text for every later look. It is waited for `plan_wait_s`; on a busy shared model it
        took 12 s in the middle and in one task of five it never came, so after that the first
        steps are taken and the plan joins them when it lands (`_take_plan`). The person's Stop or
        input cancels it like any reply. Returns "again" when the task moved on while it thought,
        else "ok"."""
        call = ModelCall()
        with self._cv:
            if self.epoch != epoch0:
                return "again"
            self._plan_call = call
        self._caption("Thinking it through.", "status", 8000)
        t0 = time.monotonic()
        ready = threading.Event()
        ask = messages[:-1] + [{"role": "user", "content": messages[-1]["content"] + "\n\n" + prompts.PLAN_ASK}]

        def work():
            timers = []     # type: List[threading.Timer]

            def deadline():
                # A plan that is being written is let finish, within reason: on a busy shared model
                # every plan was cut at the deadline and the long tasks then ran without one.
                if (call.ttft_ms is not None or call.text) and self.cfg.plan_grace_s > 0 and len(timers) < 2:
                    more = threading.Timer(self.cfg.plan_grace_s, call.cancel)
                    more.daemon = True
                    timers.append(more)
                    more.start()
                else:
                    call.cancel()
            timer = threading.Timer(self.cfg.plan_timeout_s, deadline)
            timer.daemon = True
            timers.append(timer)
            timer.start()
            text, err = "", None
            try:
                for _ in self.planner.stream(ask, call, self.cfg.plan_max_tokens,
                                             {"reasoning_effort": self.cfg.plan_reasoning}):
                    pass
                text = call.text or ""
            except (ModelError, ModelCancelled, ModelTimeout, ModelUnavailable, OSError) as e:
                err = one_line(e, 160) or type(e).__name__
            finally:
                for t in list(timers):
                    t.cancel()
                lines = prompts.plan_lines(text) if not err else []
                ms = round((time.monotonic() - t0) * 1000, 1)
                with self._cv:
                    if self._plan_call is call:
                        self._plan_call = None
                    task.plan_ready = {"lines": lines, "ms": ms, "error": err, "text": text[:2000]}
                    self._cv.notify_all()
                ready.set()
        task.plan_said = len(task.corrections)
        threading.Thread(target=work, name="plan", daemon=True).start()
        until = t0 + max(0.0, self.cfg.plan_wait_s)
        while not ready.wait(0.05):
            if self.epoch != epoch0:
                call.cancel()
                return "again"
            if time.monotonic() >= until:
                self.journal.write(task.id, "plan_later", {"ms": round((time.monotonic() - t0) * 1000, 1)})
                return "ok"
        self._take_plan(task, messages)
        return "again" if self.epoch != epoch0 else "ok"

    def _take_plan(self, task: Task, messages: Optional[List[Dict[str, Any]]] = None) -> None:
        """Put a plan that has landed into the goal text. One thought of before the person changed
        the request is dropped."""
        with self._cv:
            got, task.plan_ready = task.plan_ready, None
        if got is None:
            return
        lines, stale = got["lines"], task.plan_said != len(task.corrections)
        self.journal.write(task.id, "plan", {"ok": bool(lines), "ms": got["ms"], "error": got["error"], "lines": len(lines),
                                             "text": got["text"], "after_steps": task.steps, "stale": stale})
        if len(lines) < 2 or stale:
            return
        task.outline = lines
        task.prefix_hash = None        # the goal text has changed: journal the new prefix
        if messages is not None:
            messages[1]["content"] = prompts.goal_message(
                task.goal, task.corrections, task.context, guides=list(task.guides.values()),
                manual=self.help is not None, plan=task.outline, sight=self._can_look())
        self.emit("outline", lines=[l.strip() for l in lines], ms=got["ms"])
        numbered = [l.strip()[:80] for l in lines if l.strip()[:1].isdigit()][:8]
        if numbered and task.plan is None:
            # the person sees what it means to do, as they do for a plan a reply carries
            task.plan = numbered
            steps = [{"text": t, "state": "todo"} for t in numbered]
            self.emit("plan", steps=steps)
            self._overlay("overlay.plan", steps=steps)

    def _dead_end(self, task: Task, key: str, desc: str, question: str) -> str:
        """A move that got nowhere is closed off and the planner told to find another way. Asking the person at
        once ended tasks that had other ways left: a fast planner gets to its third try in seconds. The person
        is asked when several moves are closed, or a closed one keeps coming back."""
        if key not in task.dead:
            task.dead[key] = desc
        else:
            task.dead_hits += 1
        if len(task.dead) > self.cfg.dead_ends or task.dead_hits > 2:
            self._ask(task, question)
            return "end"
        task.think_next, task.same, task.last_key = True, 0, None
        task.keys = [k for k in task.keys if k != key]
        task.notes.append("%s is a dead end: it was tried several times here and got you nowhere, and it will not be run "
                          "again. Say what else could reach the goal (another control, a menu command, a shortcut, typing a "
                          "value, another view or window) and do that. Leave out what cannot be done." % desc)
        self.journal.write(task.id, "dead_end", {"action": desc})
        return "stop"

    def _on_screen(self, task: Task, ob: Observation, raw: Dict[str, Any]) -> None:
        """`show "text"` and `point N "words"`: the assistant writes on the screen or points at a control there with its cursor.
        Nothing is pressed, and neither is in the pictures the planner gets."""
        if raw["do"] == "show":
            text = str(raw.get("text") or "")
            self._overlay("overlay.note", text=text)
            self.journal.write(task.id, "shown", {"chars": len(text)})
            task.recent.append("show -> %s" % ("written on their screen" if text else "taken away"))
            task.steps += 1
            return
        c = ob.by_idx.get(raw.get("target"))
        if c is None:
            task.notes.append("point was not run: there is no element %s in the list." % raw.get("target"))
            return
        fx, fy, fw, fh = c.frame
        # The cursor goes there and stays, with the words beside it. No boxes: the owner found them ugly.
        self._overlay("overlay.pointer", x=fx + min(fw, 60) / 2.0, y=fy + fh / 2.0,
                      label=one_line(raw.get("text") or c.label or "", 48), ttl_ms=20000)
        self.journal.write(task.id, "pointed", {"label": one_line(c.label or "", 80)})
        task.recent.append('point %s -> pointed out on their screen' % raw.get("target"))
        task.steps += 1

    def _learn_facts(self, task: Task) -> None:
        """After a request: whether the person's own words hold something worth keeping. Nothing that was on the
        screen is shown to the one who decides, so a page or a message cannot plant a memory."""
        try:
            known = self.memory.facts()
            said = "The list:\n%s\n\nThey asked:\n- %s" % ("\n".join("[%d] %s" % f for f in known) or "(empty)",
                                                            one_line(task.said_first, 400))
            if task.corrections:
                said += "\nThen they corrected how it was being done:\n" + "\n".join(
                    "- " + one_line(w, 400) for w in task.corrections)
            reply = self._side_ask(prompts.MEMORY_SYSTEM, said, 120)
            did = self.memory.apply(reply)
        except (ModelError, ModelTimeout, ModelUnavailable, ModelCancelled, OSError, ValueError):
            return
        if did:
            self.journal.write(task.id, "remembered", {"changes": did})

    def _ended_aside(self, task: Task) -> None:
        self.emit("task_done", task=task, ok=False, summary=ASIDE, steps=task.steps, ms=None, first_action_ms=None,
                  ack_ms=task.ack_ms, overhead_ms_per_cycle=None, declined=[])
        self.journal.index({"id": task.id, "state": task.state, "ok": False, "steps": task.steps,
                            "ended": round(time.time(), 3), "ms": None, "summary": ASIDE})
        self._set_state("idle")

    def _meant_for_me(self, task: Task) -> None:
        """The microphone hears the whole room. Asked while the first look is taken, so it costs no time."""
        try:
            last = self._last_task
            before = 'Last thing it did: "%s"\n' % one_line(last.goal, 200) if last is not None else ""
            word = self._side_ask(prompts.FOR_ME_SYSTEM, '%sHeard: "%s"\nOne word:' % (before, one_line(task.goal, 400)), 4)
            task.aside = "other" in word.lower()
            if task.aside:
                self.journal.write(task.id, "aside", {"words": task.goal})
        except (ModelError, ModelTimeout, ModelUnavailable, ModelCancelled, OSError):
            pass
        finally:
            task.for_me.set()

    def _start_skills(self, task: Task) -> None:
        """Picked while the first look at the screen is taken, so it costs the first step next to nothing."""
        if not self.skills or task.skills_ready is not None:
            return
        task.skills_ready = threading.Event()
        front = ((self._last_task.last_obs_summary or {}).get("app") if self._last_task is not None else None) or ""
        threading.Thread(target=self._pick_skills, args=(task, front), name="skills", daemon=True).start()

    def _pick_skills(self, task: Task, front: str) -> None:
        try:
            task.skills = [(k.name, k.body) for k in skills_mod.choose(self.skills, task.goal, front, self._side_ask)]
            self.journal.write(task.id, "skills", {"names": [n for n, _ in task.skills]})
        except (ModelError, ModelTimeout, ModelUnavailable, ModelCancelled, OSError, ValueError):
            pass
        finally:
            task.skills_ready.set()

    def _show_answer(self, task: Task, answer: str) -> None:
        """With captions off, a request that asked to be told something ended with its answer nowhere on the
        screen, and looked stuck. It is written there, until the person closes it."""
        try:
            word = self._side_ask(prompts.TELL_SYSTEM, "Request: %s\nOne word, tell or do:" % one_line(task.goal, 600), 4)
        except (ModelError, ModelTimeout, ModelUnavailable, ModelCancelled, OSError):
            word = "tell" if len(answer) > ANSWER_SHORT else "do"
        if "tell" not in word.lower():
            return
        self._overlay("overlay.note", text=answer.strip())
        self.journal.write(task.id, "answer_shown", {"chars": len(answer)})

    def _side_ask(self, system: str, user: str, max_tokens: int) -> str:
        """One short question to the planner outside the task's own exchange."""
        text, _ = self.planner.complete_text([{"role": "system", "content": system},
                                              {"role": "user", "content": user}], max_tokens=max_tokens)
        return text or ""

    def _restate(self, task: Task, reply: str) -> Tuple[Optional[str], List[Dict[str, Any]]]:
        """A reply that describes the next step in words and stops. Asked
        again from scratch the planner writes the same words; asked only to
        put the passage's first step as a command, against the elements it
        was shown, it does (8 of 10 real ones, 0.5 to 1.2 s). What comes back
        is parsed and checked like any reply. (None, []) when that fails."""
        passage = (reply or "").strip()
        at = task.last_look.find("Elements (")
        if not self.cfg.restate or len(passage) < 40 or at < 0 or task.restated >= RESTATE_MAX or self.planner is None:
            return None, []
        task.restated += 1
        t0 = time.monotonic()
        try:
            line = self._side_ask(prompts.restate_system(self._can_look()),
                                  task.last_look[at:at + 6000] + "\n\nThe passage:\n" + passage[:700], 120)
            _, acts = parse_reply(line.strip())
            if any(a.get("do") in ("done", "ask") for a in acts):
                # "let me look at the picture" came back as done: only the planner's own reply ends a task
                raise InvalidAction("the second pass may not end the task")
        except (InvalidAction, ModelError, OSError) as e:
            self.journal.write(task.id, "restate", {"ok": False, "error": one_line(e, 160)})
            return None, []
        self.journal.write(task.id, "restate", {"ok": True, "line": one_line(line, 200),
                                                "ms": round((time.monotonic() - t0) * 1000, 1)})
        first = re.split(r"(?<=[.!?])\s", passage, 1)[0]
        return one_line(first, 200), acts

    def _check_done(self, task: Task, a: Action) -> bool:
        """A long task that says it is finished is asked once, with time to
        think, to match each part of the goal to what the screen shows.
        Replayed on real endings, the planner then confirms a finished task
        and goes to look at an unfinished one; asked without time to think
        it does neither. True when the check was started: the done waits."""
        if self.cfg.done_untouched_check and task.steps == 0 and not task.instant and not task.done_untouched:
            # Asked to work out a sum in the calculator, a planner did it in its head and reported it
            # "as shown in the Calculator", which nothing had been typed into.
            task.done_untouched = True
            task.unread_reply = "done \"%s\"" % one_line(a.summary or "", 400).replace('"', "'")
            task.notes.append(prompts.DONE_UNTOUCHED)
            self.journal.write(task.id, "done_check", {"summary": one_line(a.summary, 200), "steps": 0,
                                                       "why": "untouched", "missing": []})
            return True
        n = self.cfg.done_check_after
        if not n:
            return False
        # `done` with nothing said is not a report: one such reply ended a task whose own sentence
        # said what it still had to do. It is checked against the goal like a long task's done.
        # So is a done that comes before half the plan was run, and one whose report names a file
        # that no folder of this task holds: live, a task ended after three steps with the plan's
        # last line as its report, naming an export that was never made.
        why, missing = _done_doubt(a.summary, task.places, task.plan, task.steps, task.cycles, n)
        unwritten = [w for w, there in (task.to_write or {}).items() if not there] if why != "missing" else []
        if unwritten and not task.done_unwritten and (a.summary or "").strip():
            why, missing, task.done_unwritten = "unwritten", unwritten[:4], True
        elif why == "missing":
            if task.done_missing >= 2:
                return False
            task.done_missing += 1
        elif why is None or task.done_checked:
            return False
        task.done_checked = True
        task.think_next = True
        task.unread_reply = "done \"%s\"" % one_line(a.summary or "", 400).replace('"', "'")
        if why == "missing":
            task.notes.append("You said this is done and named %s, but no folder seen in this task holds a file called "
                              "that (looked in %s). It has not been made. Do the steps that make it, and send done only "
                              "after the screen shows it." % (", ".join(missing), ", ".join(
                                  '"%s"' % os.path.basename(d) for d in panels.known_dirs(task.places)[:4])))
        elif why == "unwritten":
            task.notes.append("You said this is done, but %s has not been typed in this task and no text on the screen "
                              "has shown it: it is not written anywhere yet. A tool that adds a text box puts in a "
                              "placeholder; the words still have to be typed over it. Do that, then repeat any step that "
                              "saved or exported the result." % " and ".join('"%s"' % w for w in missing))
        else:
            task.notes.append(prompts.DONE_CHECK)
        if task.look_shot is not None and task.pic_watch < 2:
            task.pic_watch = 2          # what it says is on a picture is checked with the picture in front of it
        self.journal.write(task.id, "done_check", {"summary": one_line(a.summary, 200), "steps": task.steps,
                                                   "why": why, "missing": missing})
        return True

    def _guide(self, task: Task, ob: Observation) -> None:
        """Ask the help book of the app in front about this goal, once per
        app per task, off the loop's thread: the first reply never waits for
        it, and what it finds joins the goal text from the next look on."""
        hb = self.help
        app = ob.behind or ob.app or {}
        name = app.get("name")
        if hb is None or not name or name in task.guided_for or len(task.guided_for) >= 4:
            return
        task.guided_for.add(name)
        goal, bundle, key = task.goal, app.get("bundle_id"), one_line(name, 60)

        def work():
            t0 = time.monotonic()
            asked, read = [], []   # type: List[str], List[str]
            try:
                text = None
                if self.planner is not None and hasattr(hb, "search"):
                    text, asked, read = guide.build(hb, self._side_ask, goal, bundle, name)
                if not text:
                    text = hb.brief(goal, bundle_id=bundle, app_name=name, max_chars=1400, k=2)
            except Exception as e:   # an aid: a bad index or a dead network must not stop the task
                self.journal.write(task.id, "guide", {"app": key, "error": one_line(e, 200)})
                return
            lines = _guide_lines(text, 2200)
            self.journal.write(task.id, "guide", {"app": key, "chars": len(lines), "asked": asked, "read": read,
                                                  "ms": round((time.monotonic() - t0) * 1000, 1)})
            if lines:
                _keep_guide(task.guides, key, lines)
        threading.Thread(target=work, name="pilot-guide", daemon=True).start()

    def _help_lookup(self, task: Task, cur: Observation, raw: Dict[str, Any]) -> None:
        """`help "combine pdfs"`: what the app's own manual says about that,
        kept with the goal for the rest of the task. Nothing on the screen is
        touched; the answer is a guide, and every command still goes through
        the same checks and review."""
        q = one_line(raw.get("query"), 120)
        app = cur.behind or cur.app or {}
        name = one_line(app.get("name"), 60) or "this app"
        hb = self.help
        key = "help %s|%s" % (name, q.lower())
        again = key in task.found
        task.found.add(key)
        lines, t0 = "", time.monotonic()
        if hb is not None:
            try:
                lines = _guide_lines(hb.lookup(q, bundle_id=app.get("bundle_id"), app_name=app.get("name"),
                                               max_chars=1800), 1900)
            except Exception as e:
                self.journal.write(task.id, "help", {"query": q, "app": name, "error": one_line(e, 200)})
        self.journal.write(task.id, "help", {"query": q, "app": name, "chars": len(lines), "manual": hb is not None,
                                             "ms": round((time.monotonic() - t0) * 1000, 1)})
        if hb is None or not lines:
            task.notes.append("%s \"%s\". find \"%s\" lists the menu commands of %s like that; key cmd+space searches the Mac."
                              % ("There is no manual to ask here about" if hb is None else "The manual has nothing on",
                                 q, q, name))
        else:
            _keep_guide(task.guides, "help \"%s\"" % q, lines)
            task.notes.append("The manual's answer on \"%s\" is now with the goal, under \"From this Mac's own manual\".%s"
                              % (q, " You asked this before: act on it now." if again else ""))
        task.recent.append("help \"%s\" -> %s" % (q[:60], "answered" if lines else "nothing"))
        if again:
            task.invalid += 1
            task.think_next = True      # replayed on 13 real repeats: 4 went on repeating as before, none with this

    def _find_commands(self, task: Task, cur: Observation, raw: Dict[str, Any]) -> None:
        """`find "export as pdf"`: the app's menu commands that match, with
        their shortcuts, as a note for the planner's next look. Nothing on the
        screen is touched. `menu` still resolves against a fresh listing, so
        what this index says never decides what gets pressed."""
        q = one_line(raw.get("query"), 120)
        menu = self._menu_called(cur, q)
        if menu:
            self._resolve_menu(task, cur, {"do": "menu", "path": [menu]})     # a menu's name: what is in it
            return
        app = cur.behind or cur.app or {}
        name = one_line(app.get("name"), 60) or "this app"
        t0 = time.monotonic()
        ix = self._command_index(app)
        hits = discover.search(ix, q, 6) if ix is not None else []
        self.journal.write(task.id, "find", {"query": q, "app": name, "hits": len(hits),
                                             "commands": len(ix) if ix is not None else None,
                                             "ms": round((time.monotonic() - t0) * 1000, 1)})
        key = "find %s|%s" % (name, q.lower())
        again = key in task.found
        task.found.add(key)
        if ix is None:
            task.notes.append("I could not read %s's menus. Look at the window, or search with key cmd+space." % name)
        elif not hits:
            task.notes.append('%s has no menu command like "%s". Try other words, look in the window itself '
                              "(buttons, a right-click), or search the Mac with key cmd+space." % (name, q))
        else:
            task.notes.append('%s menu commands like "%s": %s. Run one with menu "Path > To > Command" or its keys.%s'
                              % (name, q, " | ".join(discover.render_hits(hits, 700).split("\n")),
                                 " You asked this before: act on it now." if again else ""))
        task.recent.append('find "%s" -> %d commands' % (q[:60], len(hits)))
        if again:
            task.invalid += 1
            task.think_next = True      # replayed on 13 real repeats: 4 went on repeating as before, none with this

    def _finder_search_seen(self, task: Task, ob: Observation) -> None:
        """Finder is showing a search for some words: say what the disk has for them. Finder
        answers from the Spotlight index, and with that off it lists nothing; a planner that
        believes the empty list goes looking folder by folder, or for a shell."""
        if (ob.app or {}).get("bundle_id") != "com.apple.finder":
            return
        for c in ob.candidates:
            if c.role in ("AXSearchField", "AXTextField") and (c.label or "").strip().lower() == "search" \
                    and isinstance(c.value, str) and len(c.value.strip()) >= 3 and not c.secure:
                q = one_line(c.value.strip(), 120)
                if "search %s" % q.lower() not in task.found:
                    self._search_files(task, ob, {"query": q}, seen_in_finder=True)
                return

    def _search_files(self, task: Task, cur: Observation, raw: Dict[str, Any], seen_in_finder: bool = False) -> None:
        """`search "words"`: the files with those words in their name or text, read from
        the disk, as a note for the planner's next look. Finder and the search panel answer
        from the Spotlight index and find nothing by content where it is off. Looks under
        the folder in front and the folders this task has been in; the home folder when
        there is none. Nothing on the screen is touched and nothing is changed."""
        q = one_line(raw.get("query"), 600)      # a folder's whole path may be in it
        doc = cur.window.get("document") if isinstance(cur.window, dict) else None
        roots = []  # type: List[str]
        if isinstance(doc, str) and doc.startswith("/"):
            roots.append(doc if os.path.isdir(doc) else os.path.dirname(doc))
        for d in panels.known_dirs(task.places):
            if not any(d == r or d.startswith(r.rstrip("/") + "/") for r in roots):
                roots.append(d)
        home = os.path.expanduser("~")
        # The home folder holds every other folder: once it was one of the places, it took their
        # place here, and a file saved a moment ago was not reached in the time a search has.
        roots = [r for r in roots if os.path.realpath(r) != os.path.realpath(home)]
        q, inside = _search_place(q, roots)
        q = q[:120]
        if inside:
            roots = [inside]
        roots = [r for r in roots if not any(r != o and r.startswith(o.rstrip("/") + "/") for o in roots)]
        wide = not roots
        if wide:
            roots = list(self.cfg.place_roots or [home]) if self.cfg.place_search else []
        res = file_search.search(q, roots[:6], budget_ms=self.cfg.file_search_ms)
        if res.stopped:
            # Live: a search had found all three files; the same words again, cut short in a big folder,
            # found one, and that shorter list took the place of the whole one.
            have = set(h[0] for h in res.hits)
            res.hits += [h for h in task.search_hits.get(q.lower(), []) if h[0] not in have and os.path.exists(h[0])]
        task.search_hits[q.lower()] = list(res.hits)
        self.journal.write(task.id, "search", {"query": q, "roots": len(res.roots), "hits": len(res.hits),
                                               "read": res.read, "unread": sum(res.unread.values()),
                                               "stopped": res.stopped, "wide": wide, "ms": round(res.ms, 1)})
        key = "search %s" % q.lower()
        again = key in task.found
        task.found.add(key)
        for path, _, _ in res.hits[:12]:
            d = os.path.dirname(path)
            task.places.setdefault('folder "%s"' % os.path.basename(d), d)
        kept = file_search.listing(res, home)
        if kept:
            # stays with every later look, like the text of a window it has read
            name = 'Disk search for "%s"' % q[:60]
            task.seen_text.pop(name, None)
            task.seen_text[name] = kept[:KEPT_CHARS]
        if seen_in_finder:
            if res.roots:
                task.notes.append("Finder's own search answers from an index that can be off, so an empty or short "
                                  "list there proves nothing. Read from the disk instead: " +
                                  file_search.render(res, q, home))
            return
        task.notes.append(file_search.render(res, q, home) +
                          (" You asked this before: act on it now." if again else ""))
        task.recent.append('search "%s" -> %d files' % (q[:60], len(res.hits)))
        self._caption('Searching files for "%s"' % q[:60], "status", 2500)
        if again:
            task.invalid += 1
            task.think_next = True      # replayed on 13 real repeats: 4 went on repeating as before, none with this

    def _resolve_menu(self, task: Task, cur: Observation, raw: Dict[str, Any]):
        """`menu "File > Compress"` as the same command with the item's real
        path, or "stop" with a note that says what the menu holds.

        The planner names the command; the titles come from the app's menu
        bar. The gate then rates the real title and the helper presses that
        exact title, so what is rated is what runs."""
        p = raw.get("path")
        path = menu_names.split_path(p) if isinstance(p, str) else \
            [one_line(x, 200) for x in (p if isinstance(p, list) else []) if isinstance(x, str)]
        app = one_line((cur.app or {}).get("name"), 60) or "this app"
        t0 = time.monotonic()
        try:
            listing = self.deskd.call("menus", {"pid": (cur.app or {}).get("pid"), "max_items": 2000,
                                                "max_ms": 1500}, timeout=4.0) or {}
        except DeskdError as e:
            task.notes.append("I could not read %s's menus (%s). Use a shortcut or press an element."
                              % (app, one_line(e, 120)))
            return "stop"
        r = menu_names.resolve(listing.get("menus") or [], path[:3])
        asked = " > ".join(path)[:120]
        holds = menu_names.contents(listing.get("menus") or [], path) if r.get("error") == "not_found" else None
        ix = self._keep_commands(cur.app or {}, listing) if isinstance(listing.get("menus"), list) else None
        self.journal.write(task.id, "menu", {"asked": path, "found": r.get("path"), "error": r.get("error"),
                                             "enabled": r.get("enabled"),
                                             "ms": round((time.monotonic() - t0) * 1000, 1)})
        if r.get("error") and listing.get("truncated"):
            # part of the menu bar was not read: say so, never "no such command"
            task.notes.append("%s's menus took too long to read. Use a shortcut or press an element "
                              "for this step." % app)
            return "stop"
        if r.get("error") == "ambiguous":
            task.invalid += 1
            task.notes.append('"%s" could be several menu commands in %s: %s. Name one exactly.'
                              % (asked, app, one_line("; ".join(r.get("candidates") or []), 600)))
            return "stop"
        if holds:
            # a whole menu was named ("Window"): that is asking what is in it
            key = "menu %s|%s" % (app, holds[0].lower())
            again = key in task.found
            task.found.add(key)
            task.notes.append('The %s menu of %s has: %s. Run one with menu "%s > Name".%s'
                              % (holds[0], app, one_line("; ".join(holds[1]), 900), holds[0],
                                 " You asked this before: act on it now." if again else ""))
            task.recent.append('menu "%s" -> listed %d commands' % (holds[0], len(holds[1])))
            if again:
                task.invalid += 1
                task.think_next = True      # replayed on 13 real repeats: 4 went on repeating as before, none with this
            return "stop"
        if r.get("error"):
            task.invalid += 1
            near = discover.search(ix, " ".join(path), 4) if ix is not None else []
            task.notes.append('%s has no menu command "%s". Where it looked there is: %s.%s'
                              % (app, asked, one_line(", ".join(r.get("candidates") or []) or "nothing", 700),
                                 (" Closest by meaning: %s." % " | ".join(discover.render_hits(near, 500).split("\n")))
                                 if near else ""))
            return "stop"
        if not r.get("enabled"):
            task.notes.append('"%s" is greyed out in %s right now. Select what it should act on first, '
                              "or bring the right window forward." % (" > ".join(r["path"])[:120], app))
            task.recent.append("menu %s -> greyed out" % " > ".join(r["path"])[:120])
            return "stop"
        out = {k: v for k, v in raw.items() if k in ("risk", "summary")}
        out.update({"do": "menu", "path": r["path"]})
        return out

    def _expand_goto(self, task: Task, ob: Observation, raw: Dict[str, Any], batch: int,
                     cur_box: List[Observation]):
        """`goto "Reports"` as the actions that get there, or an outcome
        string for the batch ("stop" to plan again, "abandon", "end").

        The planner names the folder; the path comes from places.resolve_place
        (a window seen in this task, an item on screen, then the disk), never
        from the planner. In a Save or Open panel and in Finder that is the
        go-to-folder field; anywhere else the folder is opened in Finder."""
        name = one_line(raw.get("place"), 400)
        cur = cur_box[0]
        if batch > 0:
            # The panel this follows (cmd+s, cmd+o) may still be sliding in.
            deadline = time.monotonic() + self.cfg.goto_panel_wait_ms / 1000.0
            while True:
                fresh = self._fresh_look(task, ob)
                if isinstance(fresh, str):
                    return fresh
                cur = cur_box[0] = fresh
                if file_panel(cur) or time.monotonic() >= deadline or self.stopped:
                    break
                time.sleep(0.12)
        here = cur.window.get("document") if isinstance(cur.window, dict) else None
        t0 = time.monotonic()
        path, source, others = resolve_place(
            name, task.places, here=here if (cur.app or {}).get("bundle_id") == "com.apple.finder" else None,
            on_screen=[c.path for c in cur.candidates if c.path],
            search=self.cfg.place_search, roots=self.cfg.place_roots, budget_ms=self.cfg.place_search_ms,
            index=self.place_index)
        find_ms = (time.monotonic() - t0) * 1000
        in_panel = file_panel(cur)
        in_finder = (cur.app or {}).get("bundle_id") == "com.apple.finder"
        # This reply asked for a Save or Open panel a moment ago (cmd+s, cmd+o).
        asked = batch > 0 and any(_ASKED_PANEL.match(x) for x in task.recent[-batch:])
        unseen = False
        if asked and not in_panel and not in_finder:
            if cur.candidates:
                # the screen can be read and no panel is there (the document already had a name)
                task.notes.append("No Save or Open panel is open, so there was nowhere to go to a folder. "
                                  "Look at the window title: the document may already be saved.")
                self.journal.write(task.id, "goto", {"name": name, "found": path is not None,
                                                     "where": "no_panel", "ms": round(find_ms, 1)})
                return "stop"
            # the panel cannot be read just now (some apps go quiet while one opens): its keys still work
            in_panel = unseen = True
        self.journal.write(task.id, "goto", {
            "name": name, "found": path is not None, "source": source, "others": len(others),
            "ms": round(find_ms, 1),
            "where": "panel_unseen" if unseen else "panel" if in_panel else "finder" if in_finder else "other",
            "index": bool(self.place_index is not None and self.place_index.built)})
        if path is None:
            task.goto_misses += 1
            if task.goto_misses >= 2:
                self._ask(task, 'I could not find a folder called "%s". Where is it?' % name)
                return "end"
            task.notes.append('No folder called "%s" was found in the open windows or on the disk. '
                              "Use the exact name from the goal, or ask the user where it is." % name)
            self.emit("step", n=task.steps + 1, action={"do": "goto", "desc": 'goto "%s"' % name},
                      risk="low", ok=False, error="not found", ms=_ms(0, 0, find_ms, 0, 0), via="key")
            return "stop"
        task.goto_misses = 0
        task.places['folder "%s"' % os.path.basename(path.rstrip("/"))] = path
        shown = path.replace(os.path.expanduser("~"), "~", 1)
        task.recent.append('goto "%s" = %s%s' % (
            name, path, " (newest of %d with that name)" % (len(others) + 1) if others else ""))
        self._caption("Going to %s" % shown, "status", 3000)
        if in_finder and not in_panel and here and os.path.normpath(here) == os.path.normpath(path):
            task.notes.append("Finder is already showing %s." % path)
            return []
        if not (in_panel or in_finder):
            return [{"do": "open", "app": path, "_of": "goto"}]
        steps = [{"do": "key", "combo": "cmd+shift+g"}, {"do": "wait", "ms": self.cfg.goto_field_wait_ms}]
        if task.recent[-2:-1] and task.recent[-2].startswith("key cmd+shift+g ->"):
            steps = []          # the planner already opened the field
        # The field opens holding the last place gone to; select that so the path replaces it.
        steps += [{"do": "key", "combo": "cmd+a"},
                  {"do": "type", "text": path}, {"do": "wait", "ms": self.cfg.goto_field_wait_ms // 2},
                  {"do": "key", "combo": "return"}, {"do": "wait", "ms": self.cfg.goto_field_wait_ms}]
        for s in steps:
            s["_of"] = "goto"
        return steps

    # ------------------------------------------------------------------
    # one action
    # ------------------------------------------------------------------
    def _act(self, task: Task, ob: Observation, raw: Dict[str, Any], batch: int, guard,
             epoch_box: List[int], plan_ms: float, observe_ms: float,
             cur_box: Optional[List[Observation]] = None) -> str:
        """Returns ran | ran_last | stop | abandon | end.

        `ob` is what the planner saw (its element numbers); `cur_box[0]` is the
        latest look at the screen in this batch. Every action after the first
        except a bare `type` without a line break, `wait` and a navigation key
        is classified against a fresh look, and an element it names is found
        again in that look by identity."""
        t0 = time.monotonic()
        if cur_box is None:
            cur_box = [ob]
        if str(raw.get("do", raw.get("action", ""))).strip().lower() == "menu":
            # Every menu command, however it was written, is resolved here
            # against the app's real menu bar before it is validated or rated.
            out = self._resolve_menu(task, cur_box[0], raw)
            if isinstance(out, str):
                return out
            raw = out
        named = isinstance(raw.get("name"), str) and "target" not in raw
        if named:
            # An element given by name is found on the screen as it is now,
            # which for a later command of a reply is after the earlier ones.
            out = self._resolve_name(task, ob, raw, batch, epoch_box, cur_box)
            if isinstance(out, str):
                return out
            raw, ob = out
        if task.for_me is not None and task.steps == 0 and not task.instant:
            task.for_me.wait(0.5)
            if task.aside:
                self._finish(task, False, ASIDE, "interrupted")
                return "end"
        field = self._batch_clicked
        if batch > 0 and field is not None and raw.get("do") == "type" and raw.get("target") is None \
                and not raw.get("point") and "x" not in raw and "\n" not in str(raw.get("text") or "") \
                and field.idx in ob.by_idx and ob.by_idx[field.idx].role == field.role:
            # "click 3 ; type ..." is typing into 3, which makes sure the field has the keyboard first. As two
            # blind steps, every second box of a PDF form stayed empty: in Preview the click only ended the
            # edit in the box before it.
            raw = dict(raw, target=field.idx)
        try:
            a = validate(raw, ob)
        except InvalidAction as e:
            task.invalid += 1
            if raw.get("do") == "_rejected":
                task.notes.append("I ran your commands up to `%s`, which I cannot run: %s. "
                                  "Look at the screen and send what is left." %
                                  (str(raw.get("text"))[:80], raw.get("why")))
            else:
                task.notes.append("Your action %s was rejected: %s." % (json.dumps(raw)[:120], e))
            self.emit("step", n=task.steps + 1, action={"do": str(raw.get("do"))[:20], "desc": "invalid"},
                      risk="low", ok=False, error="invalid: %s" % one_line(e, 200),
                      ms=_ms(observe_ms, plan_ms, 0, 0, 0), via="key")
            same = json.dumps(raw, sort_keys=True, default=str)
            times = task.rejected.get(same, 0) + 1
            if raw.get("do") != "_rejected":
                task.rejected[same] = times
                if times == 2:
                    task.think_next, task.skip_think = True, 0
                    task.notes.append("You have now sent that twice and it cannot run here: the number is not in the list "
                                      "below, or the command does not fit. Read the list again and choose something in it.")
                elif times >= 3:
                    # Told twice why it cannot run, the model sent it again: live, a small model did that four
                    # times over 20 s, then asked for help. One more look is worth it, a third is not.
                    self._finish(task, False, "I couldn't do that. I kept trying a step that isn't possible here.", "failed")
                    return "end"
            return "stop"
        task.invalid = 0
        task.last_chance = False
        if a.do == "open":
            there = _file_named(task.places, a.app or "")
            if there:
                # `open "details.txt"`: a file named as a person names it, in a folder this task
                # has seen. Opened by its path, which is also what the gate rates below.
                self.journal.write(task.id, "open_file", {"name": one_line(a.app, 120)})
                a.app = there
        if a.do == "done":
            if task.steering:
                with self._cv:          # something was just said: hear it out before ending
                    self._cv.wait_for(lambda: not task.steering or self.epoch != epoch_box[0], timeout=1.5)
                if self.epoch != epoch_box[0]:
                    return "abandon"
            if task.goal_rev != task.sent_rev:
                task.notes.append("They asked for more while you worked: the goal above is the whole of it now. Do what is "
                                  "not done yet.")
                return "stop"
            if self._check_done(task, a):
                return "stop"
            if task.plan:
                self._overlay("overlay.plan", steps=[{"text": p, "state": "done"} for p in task.plan])
            if task.done_checked and not (a.summary or "").strip():
                # Asked to match its work to the goal, it ended without a word. Live, that was told to
                # the person as "Done." while its own last sentence was that a part was still missing.
                self._finish(task, False, "I stopped without being sure this is finished.%s"
                             % (" The last thing I was on: %s" % task.said[-1] if task.said else ""), "done")
            else:
                self._finish(task, True, a.summary or "Done.", "done")
            return "end"
        if a.do == "ask":
            self._ask(task, a.question)
            return "end"
        if a.do == "wait":
            deadline = time.monotonic() + a.ms / 1000.0
            with self._cv:
                while self.epoch == epoch_box[0] and not self.stopped and time.monotonic() < deadline:
                    self._cv.wait(deadline - time.monotonic())
            if not raw.get("_of"):          # a pause the pilot put in is not history
                task.recent.append("wait %dms" % a.ms)
            return "ran" if self.epoch == epoch_box[0] else "abandon"
        desc = a.describe(ob)
        # ---- a fresh look for follow-ups
        cur = cur_box[0]
        bare_type = a.do == "type" and a.target is None and a.point is None
        if batch > 0 and not named and (self._needs_fresh_look(a) or (bare_type and self._batch_moved)):
            fresh = self._fresh_look(task, ob)
            if isinstance(fresh, str):
                return fresh
            cur = cur_box[0] = fresh
            self._batch_moved = False
            if bare_type and fresh.focused() is not None:
                self._batch_focus = None   # the fresh look says where focus is now
            # A command that opens a field (a menu, a shortcut, a press) takes a
            # moment to hand it the keyboard: Finder names a new folder a second
            # or two after the menu. Typing before that goes nowhere useful, and
            # Return then confirms the wrong thing. Wait for a text field.
            if bare_type and self._batch_prev in OPENS_A_FIELD and self.cfg.type_focus_wait_ms > 0:
                t_w = time.monotonic()
                deadline = t_w + self.cfg.type_focus_wait_ms / 1000.0
                while True:
                    f = cur.focused()
                    if (f is not None and f.is_text) or cur.keyboard_in_table():
                        break       # a text field has the keyboard, or a table whose chosen cell takes what is typed
                    if time.monotonic() >= deadline:
                        self.journal.write(task.id, "type_wait", {"ok": False,
                                                                  "ms": round((time.monotonic() - t_w) * 1000)})
                        task.notes.append("Nothing was typed: after %s no text field took the keyboard. "
                                          "Look at the screen and click the field first." % self._batch_prev)
                        return "stop"
                    with self._cv:
                        if self.epoch != epoch_box[0] or self.stopped:
                            return "abandon"
                        self._cv.wait(0.12)
                    fresh = self._fresh_look(task, ob)
                    if isinstance(fresh, str):
                        return fresh
                    cur = cur_box[0] = fresh
                waited = round((time.monotonic() - t_w) * 1000)
                if waited > 50:
                    self.journal.write(task.id, "type_wait", {"ok": True, "ms": waited})
            # The reply typed into a field and now sends keys: they must land in
            # that field. If the keyboard is demonstrably somewhere else, the
            # keys would act on what is selected there.
            if self._batch_typed_into is not None and (bare_type or a.do == "key"):
                want = match_candidate(self._batch_typed_into, cur)
                f = cur.focused()
                if want is not None and f is not None and f.is_text and not _same_spot(f, want):
                    self.journal.write(task.id, "dropped", {"action": desc, "reason": "keyboard elsewhere"})
                    task.notes.append("%s was not sent: the keyboard is not in the field you typed into, it is in "
                                      "another one. Click the field first." % desc)
                    return "stop"
        if a.do not in ("type", "wait"):
            self._batch_moved = True       # a key, a click or an open may move focus
        a_run = a
        if cur is not ob:
            a_run = _reground(a, ob, cur)
            if a_run is None:
                task.notes.append("The screen changed while your reply ran: the element for %s is not "
                                  "where it was. Here is a fresh view." % desc)
                self.journal.write(task.id, "dropped", {"action": desc, "reason": "not found again"})
                return "stop"
        try:
            g = ground(a_run, cur)
        except InvalidAction as e:
            task.notes.append("Could not place %s: %s." % (desc, e))
            return "stop"
        t_ground = (time.monotonic() - t0) * 1000
        if a_run.point is not None and a_run.do in POINTER_KINDS and g.x is not None:
            # A place the planner names by its coordinates is a place in the app it is looking at.
            # Live, coordinates it made up sent two drags into another app's window, which then
            # came to the front. Such a step is not run, whatever is under it.
            pts = [(g.x, g.y)]
            if a_run.do == "drag" and a_run.to is not None and not isinstance(a_run.to, int) and cur.frame is not None:
                pts.append(cur.frame.to_screen(a_run.to[0], a_run.to[1]))
            other = self._outside_app(cur, pts)
            if other is not None:
                task.invalid += 1
                task.notes.append("%s was not run: that place is not in %s's window, it is in another app's. Use "
                                  "the places a look gave you for this window (they move when the window moves), "
                                  "or press an element by its number." % (desc, (cur.app or {}).get("name") or "this app"))
                self.journal.write(task.id, "dropped", {"action": desc, "reason": "outside the app's windows",
                                                        "pid": other})
                return "stop"
        at_failed = False
        risk_cand = g.cand
        # a place inside a picture or other large area, not its middle (actions._exact_point):
        # the area is only what holds the place, so the step is rated by what is really there
        inside = (g.cand is not None and a_run.point is not None and g.x is not None and
                  (abs(g.x - g.cand.center[0]) > 0.5 or abs(g.y - g.cand.center[1]) > 0.5))
        if (risk_cand is None or inside) and a_run.point is not None and a_run.do in POINTER_KINDS and g.x is not None:
            self._at_failed = False
            real = self._element_at(g.x, g.y)   # what is really under the point
            at_failed = self._at_failed
            if real is not None or not inside:
                risk_cand = real
        if g.cand is not None and g.cand.grid and a_run.do in POINTER_KINDS and g.x is not None:
            # A cell is chosen with a real click, which lands on whatever is on top at that
            # point while the rating is for the cell. A button or a dialog over the cell is
            # not what was rated: do not click it.
            over = _covering(self._element_at(g.x, g.y))
            if over is not None:
                task.notes.append("Something is on top of %s (%s): close it or move it out of the way first."
                                  % (desc, over))
                self.journal.write(task.id, "dropped", {"action": desc, "reason": "covered: " + over})
                return "stop"
        if a.do == "type" and risk_cand is None and self._batch_focus is not None:
            risk_cand = self._batch_focus   # focus moved earlier in this batch
        v = classify(a_run, risk_cand, cur)
        if at_failed:
            v.raise_to("medium", "cannot tell what is under the pointer")
        if a.do == "open":
            host = web_host(a.app or "")
            if host and not host_was_asked_for(host, self._asked_text(task)) and not bare_site(a.app or ""):
                v.raise_to("medium", "opens a web address nobody asked for")
        if terminal_unasked(a, cur, self._asked_text(task)):
            v.raise_to("high", "types into a terminal nobody asked for")
        if self._all_selected and (bare_type or (a.do == "key" and canon_combo(a.combo or "") in REPLACE_KEYS)):
            v.raise_to("medium", "replaces everything that is selected")
        cf = cur.focused()
        # a bare `type` goes to whatever holds focus now
        secure = bool(risk_cand is not None and risk_cand.secure) or \
            bool(a.do == "type" and a.target is None and a.point is None and cf is not None and cf.secure)
        pub = a.public(ob, secure=secure or (a.do == "type" and cf is not None and cf.secure))
        pub["desc"] = desc if not secure else "type into a secure field [refused]"
        target = None
        if g.cand is not None:
            target = {"role": g.cand.role, "label": one_line(g.cand.label, 80),
                      "idx": a.target if a.target is not None else g.cand.idx}
        if v.refuse:
            task.refusals += 1
            pub["text"] = "[secure]" if "text" in pub else None
            pub = {k: val for k, val in pub.items() if val is not None}
            self.emit("step", n=task.steps + 1, action=pub, target=target, risk=v.tier, ok=False,
                      error="refused: %s" % v.refuse, ms=_ms(observe_ms, plan_ms, t_ground, 0, 0),
                      via=g.via)
            self._caption("I won't do that: %s." % v.refuse, "status", 6000)
            task.notes.append("Refused: %s. Do not try that again; find another way or ask the user." % v.refuse)
            task.recent.append("%s -> refused (%s)" % (pub["desc"], v.refuse))
            if task.refusals >= 2:
                self._ask(task, "I can't do that part myself (%s). Can you do it, then tell me to continue?"
                          % v.refuse)
                return "end"
            return "stop"
        if not task.trash_told and trashes_open_file(a, cur):
            # Told before anyone is asked: the planner nearly always means the part it selected.
            task.trash_told = True
            task.notes.append("%s was not run: here it moves the whole open file to the Trash. To take out only what is "
                              "selected (a page, a shape, some text), send key delete." % desc)
            self.journal.write(task.id, "dropped", {"action": desc, "reason": "would trash the open file"})
            return "stop"
        if v.tier != "low" and batch > 0:
            # Consequential actions get a fresh look and their own review. One
            # that was held back in the last reply and is proposed again, even
            # behind the same harmless step, is reviewed now on this look:
            # holding it back every time would loop.
            held, task.held_back = task.held_back, None
            if not (held and held[0] == desc and task.cycles - held[1] <= 1):
                task.held_back = (desc, task.cycles)
                task.notes.append("%s was not run yet: it needs review. Send it again, on its own, if it is "
                                  "still right." % desc)
                return "stop"
        if a.key() in task.dead:
            return self._dead_end(task, a.key(), desc, "I'm stuck: %s does not get me anywhere. What should I do?" % desc)
        # no-progress detection
        # Counted from one look to the next: a reply that asks for undo three times means three,
        # and `ob` is the look from before all of them. A picture that did change (drawn on,
        # cropped, undone) is progress the element list cannot show.
        key = a.key()
        # Select-all changes nothing that can be seen and is only the first half of a move, so asked
        # for again it is not a step that failed. Live, "select all, then delete" was taken for being
        # stuck because the reply before it was select-all alone. The count below still ends a loop.
        selects_all = a.do == "key" and canon_combo(a.combo or "") == SELECT_ALL
        if batch == 0:
            task.same = task.same + 1 if key == task.last_key and ob.changed is False and not task.pic_moved \
                and not selects_all else 0
        if task.same >= 2 and batch == 0:
            # Replies run as they arrive, so whether more follows this repeat is not known yet. Live, a
            # task was ended as stuck on "press 1" while the rest of that reply was the way out. The
            # repeat itself is left out (it ran twice on this very screen), and the reply is judged
            # when it is complete. What follows is grounded, rated and reviewed as always.
            if v.tier != "low":
                return self._dead_end(task, key, desc, "I'm stuck: %s does not change anything. What should I do?" % desc)
            task.stuck_on, task.stuck_key = desc, key
            self.journal.write(task.id, "repeat_skipped", {"action": desc})
            return "ran"
        if (task.same == 1 and a.do in ("press", "click") and not a.mods and g.x is not None and g.cand is not None
                and not g.cand.grid and not g.cand.is_text and "AXPress" in g.cand.actions):
            # This element's own press action ran on this very screen and nothing came of it: some
            # apps take the action and do nothing. Asked again, press it as a person would, with a
            # click, and only when it is what is on top at that point: the rating was for it.
            if _is_on_top(g.cand, self._element_at(g.x, g.y)):
                g.by_hand = True
                self.journal.write(task.id, "by_hand", {"action": desc})
        # The same move over and over is a loop even when the screen keeps
        # changing (scrolling a list for something that is not there).
        # One reply that asks for a move several times (Previous, Previous, Previous through the
        # matches of a search) chose it once. Live, such a reply was ended as stuck partway through.
        again = 0
        if not (batch > 0 and task.keys and task.keys[-1] == key):
            task.keys.append(key)
            again = task.keys[-6:].count(key)
            if again > 1 and ob.changed and a.do == "key" and canon_combo(a.combo or "") in STEPS_THROUGH:
                # Going down a list, reading each row, is work: live, a task that was comparing pictures one
                # by one was ended on its fifth "down". It still ends if it never does.
                task.stepped += 1
                again = 0 if task.stepped < STEP_MAX else again
        if again >= 5:
            return self._dead_end(task, key, desc, "I keep trying the same thing (%s) without getting anywhere. "
                                                   "What should I do?" % desc)
        if again >= 3:
            task.think_next = True
            task.notes.append("You have chosen %s %d times recently and it is not getting you there. "
                              "Do not choose it again: use a keyboard shortcut, a menu, or type a "
                              "path instead." % (desc, again))
        # review
        if (v.tier in ("medium", "high") and desc in task.declined_what) or \
                _reaches_declined(task.declined_ctl, a_run, g, cur):
            # the person already said no to exactly this, or to pressing this very control (now
            # reached by its number in a new list, by a click, or by the key that presses it):
            # it is not put to them again, and it does not run
            self.emit("step", n=task.steps + 1, action=pub, target=target, risk=v.tier, ok=False,
                      error="declined (already)", ms=_ms(observe_ms, plan_ms, t_ground, 0, 0), via=g.via)
            task.declined_again += 1
            if task.declined_again >= 2:
                self._finish(task, False, "Not done: %s was declined." % (a.summary or desc), "interrupted")
                return "end"
            task.think_next = True
            task.notes.append("You sent %s again. The person said no to it and it will never run, by this command "
                              "or by any other that does the same thing (a key, a click, a menu item). Carry on with "
                              "whatever of the goal does not need it, in the apps' own windows and menus; if "
                              "nothing is left, say what could not be done with done." % desc)
            return "stop"
        if v.tier == "medium" and task.declined:
            # once the person has said no in a task, nothing risky in it runs on a countdown
            v.raise_to("high", "a step was declined earlier in this task")
        if v.tier in ("medium", "high"):
            allowed, via = self._review_action(task, a_run, g, v, cur, risk_cand)
            if not allowed:
                self.emit("step", n=task.steps + 1, action=pub, target=target, risk=v.tier, ok=False,
                          error="declined (%s)" % via, ms=_ms(observe_ms, plan_ms, t_ground, 0, 0),
                          via=g.via)
                if via == "user_active":
                    # the person was busy at the machine while the card waited:
                    # they have taken over; look again once they are done
                    with self._cv:
                        self._last_user_input = time.monotonic()
                        self._user_paused = True
                        self._pause_kind = self._recent_kind()
                        self._bump("user_input")
                        self._cv.notify_all()
                    task.notes.append("You were using the computer while %s waited for review, so it "
                                      "was not done." % desc)
                    return "abandon"
                with self._cv:
                    superseded = via == "superseded" and (self._inbox or self.stopped)
                if superseded:
                    return "abandon"
                task.declined += 1
                task.declined_what.append(desc)
                if g.cand is not None and (g.cand.label or "").strip():
                    task.declined_ctl.add(_ctl_key(g.cand))
                if task.declined >= max(1, self.cfg.max_declines):
                    self._finish(task, False, "Not done: %s was declined." % (a.summary or desc), "interrupted")
                    return "end"
                # "No, not that": the action is not done and must not be asked
                # for again; the goal may still be reachable another way.
                task.notes.append("%s %s and was not done. Do not propose it again, and do not get the same "
                                  "result by another command (a key, a click, a menu item): that will not run "
                                  "either. If the rest of the goal can be reached without it, do that; if not, say "
                                  "what could not be done with done."
                                  % (desc, "got no answer from the person" if via == "timeout" else
                                     "was declined by the person"))
                self.journal.write(task.id, "declined", {"action": desc, "n": task.declined})
                task.think_next = True     # another way has to be found: worth a moment's thought
                return "stop"
            # input during the review belonged to the person answering it
            with self._cv:
                epoch_box[0] = self.epoch
                self._user_paused = False
            self._wait_guard_quiet()
            # the approval was for the screen the person saw: check it is still that screen
            again_ok = self._recheck_after_review(task, a_run, g, v, cur, risk_cand, pub, target,
                                                  observe_ms, plan_ms, t_ground)
            if isinstance(again_ok, str):
                return again_ok
            a_run, g, cur = again_ok
            cur_box[0] = cur
        # act
        self._set_state("acting")
        if g.x is not None:
            self._overlay("overlay.pointer", x=g.x, y=g.y, label=_doing(a, g), ttl_ms=6000)
        t_act0 = time.monotonic()
        err = None
        outcome = "ran"
        res = {"via": g.via}
        task.steps += 1
        by_button = a.do in ("press", "click") and g.cand is not None and g.cand.role == "AXButton" \
            and FILE_PANEL_BUTTONS.match(g.cand.label or "")
        if (by_button or (a.do == "key" and is_return_combo(a.combo or ""))) and file_panel(cur):
            # a Save / Export in a file panel, by its button or by Return: the next look says, from
            # the disk, where the file went
            task.panel_commit = {"name": panels.panel_name(cur), "where": panels.panel_where(cur),
                                 "button": one_line(g.cand.label, 20) if by_button else "Save", "t": time.time()}
        try:
            res = execute(a_run, g, self.deskd, guard, cur)
            if a_run.do == "type":
                _wrote(task, [a_run.text])
        except Abandon as e:
            if not self._sent_since(t_act0):
                task.steps -= 1   # nothing reached the helper
            self.journal.write(task.id, "dropped", {"action": pub, "reason": e.reason})
            return "abandon"
        except UserActive:
            with self._cv:
                self._last_user_input = time.monotonic()
                self._user_paused = True
                self._pause_kind = self._recent_kind()
                self._bump("user_input")
            err, outcome = "user_active", "abandon"
        except Stopped:
            self._latch_stop("hotkey", from_helper=True)
            err, outcome = "stopped", "abandon"
        except SystemPrompt as e:
            # Every input method refuses while a macOS permission or password
            # prompt is up. Retrying cannot help: hand it to the person.
            err = "system_prompt"
            self.emit("step", n=task.steps, action=pub, target=target, risk=v.tier, ok=False, error=err,
                      ms=_ms(observe_ms, plan_ms, t_ground, (time.monotonic() - t_act0) * 1000, 0),
                      via=res.get("via", g.via))
            task.recent.append("%s -> system prompt on screen" % desc)
            self._caption("A macOS permission or password prompt is on screen. Only you can answer it.",
                          "status", 8000)
            self._ask(task, "A system prompt is on screen that only you can answer. Please deal with it, "
                            "then tell me to continue.")
            return "end"
        except SecureInput as e:
            err, outcome = "secure_input", "stop"
            task.notes.append("Typing was refused: a secure (password) field has focus. "
                              "Do not type there.")
        except NotFound:
            err, outcome = "not_found", "stop"
            if a.do in ("open", "activate") and a.app and "/" not in a.app and "." not in a.app:
                # Told that "the element no longer exists", it asked for the same missing app three times.
                have = sorted(set(installed_app_names()), key=str.lower)
                task.notes.append('There is no app called "%s" on this Mac. Opening it again or searching for it will not '
                                  "find it. Use a website instead, or one of the apps it has: %s." %
                                  (one_line(a.app, 60), one_line(", ".join(have[:90]), 1800)))
            else:
                task.notes.append("The element you chose no longer exists; here is a fresh view.")
        except NotPermitted as e:
            err = "not_permitted"
            if a.do in ("open", "activate"):
                # the helper refuses some targets (an app outside the standard
                # folders, an executable): a refusal, not a missing permission
                self.emit("step", n=task.steps, action=pub, target=target, risk=v.tier, ok=False,
                          error=err, ms=_ms(observe_ms, plan_ms, t_ground,
                                            (time.monotonic() - t_act0) * 1000, 0),
                          via=res.get("via", g.via))
                task.recent.append("%s -> refused by the helper" % desc)
                task.notes.append("The helper refused to open that (%s). Open apps from the "
                                  "Applications folders, or ask the user." % one_line(e, 200))
                return "stop"
            self._set_error("the helper lacks a permission: %s" % e)
            self.emit("step", n=task.steps, action=pub, target=target, risk=v.tier, ok=False, error=err,
                      ms=_ms(observe_ms, plan_ms, t_ground, (time.monotonic() - t_act0) * 1000, 0),
                      via=res.get("via", g.via))
            self._finish(task, False, "I can't act: the helper is missing a macOS permission (%s)." % e,
                         "failed")
            return "end"
        except (BadRequest, DeskdTimeout) as e:
            err, outcome = "%s: %s" % (e.code, e), "stop"
            task.notes.append(_fail_note(a, e, "failed"))
        except DeskdGone:
            self._finish(task, False, "The device helper exited.", "failed")
            return "end"
        except DeskdError as e:   # any other refusal (target_mismatch, ...): look again
            err, outcome = "%s: %s" % (e.code, one_line(e, 200)), "stop"
            task.notes.append(_fail_note(a, e, "was refused"))
        t_act = (time.monotonic() - t_act0) * 1000
        settle = 0.0
        if err is None:
            ts = time.monotonic()
            try:
                self.deskd.call("wait_settled", {"timeout_ms": self.cfg.settle_timeout_ms,
                                                 "settle_ms": self.cfg.settle_ms},
                                timeout=self.cfg.settle_timeout_ms / 1000.0 + 2)
            except DeskdError:
                pass
            settle = (time.monotonic() - ts) * 1000
        total = (time.monotonic() - t0) * 1000 + plan_ms + observe_ms
        self.emit("step", n=task.steps, action=pub, target=target, risk=v.tier, ok=err is None,
                  error=err, ms=_ms(observe_ms, plan_ms, t_ground, t_act, settle, total),
                  via=res.get("via", g.via), preempted=bool(res.get("preempted")))
        if err is None:
            task.acted.append((a.key(), ob.signature or ""))
            self._batch_prev = a.do
            self._batch_clicked = g.cand if (a.do in ("click", "press") and not a.mods and g.cand is not None and
                                             g.cand.role in ("AXTextField", "AXComboBox") and not g.cand.value
                                             and not g.cand.secure) else None
            self._batch_typed_into = g.cand if (a.do == "type" and g.cand is not None and g.cand.is_text) else None
        if err is not None or not raw.get("_of"):
            # the keys the pilot wrote for a goto are one line of history (the
            # goto itself), unless one of them failed
            task.recent.append("%s -> %s" % (desc, "ok" if err is None else err))
        if err is None:
            # select-all in a long text: what comes next may replace all of it
            if a.do == "key" and canon_combo(a.combo or "") == SELECT_ALL:
                f = cur.focused()
                self._all_selected = bool(f is not None and f.role == "AXTextArea" and not f.secure and
                                          len(f.value if isinstance(f.value, str) else "") > 200)
            else:
                self._all_selected = False
            if g.cand is not None and g.cand.is_text and a.do in ("press", "click", "double_click", "type"):
                self._batch_focus = g.cand
            task.drag_check = _drag_names(a, g.cand, cur) if err is None else None
            if a.do == "drag" and err is None and isinstance(cur.window, dict):
                task.win_check = (cur.window.get("title"), list(cur.window.get("frame") or []))
            self._await_drop(task)
            if err is None and a.do == "double_click" and g.cand is not None and g.cand.role in ROW_ROLES:
                self._await_window(cur)
            task.last_key = key
            task.just_selected = selects_all
            if task.same >= 1:
                task.force_vision = True
                task.think_next = True
                task.notes.append("Your last action did not change the screen; try something different.")
            if res.get("preempted"):
                return "abandon"
            return "ran" if v.tier == "low" else "ran_last"
        if err == "secure_input":
            task.refusals += 1
        return outcome

    # ------------------------------------------------------------------
    # fresh looks within a batch and after a review
    # ------------------------------------------------------------------
    @staticmethod
    def _asked_text(task: Task) -> str:
        """The person's own words in this task: the request and its
        corrections. Never what is on screen: a page can print any address."""
        parts = [task.goal or ""] + [str(c) for c in (getattr(task, "corrections", None) or [])]
        return " ".join(parts)[:20000]

    @staticmethod
    def _needs_fresh_look(a: Action) -> bool:
        """A follow-up in a batch is classified against a fresh look unless it
        is `wait`, a bare `type` with no line break in it, or a key that only
        moves (arrows, tab, escape, home/end/page keys). A bare `type` that
        follows a key, a click or an open in the same reply gets one too
        (see _act): focus may have moved."""
        if a.do == "wait":
            return False
        if a.do == "type" and a.target is None and a.point is None:
            t = a.text or ""
            return "\n" in t or "\r" in t
        if a.do == "key":
            return not is_nav_combo(a.combo or "")
        return True

    def _await_window(self, before: Observation) -> None:
        """A file opened from a list brings up its app, which can take
        seconds (Numbers took five). Wait, up to `open_wait_ms`, until the
        app or window in front is not the one the double-click was made in."""
        def front(ob):
            return ((ob.app or {}).get("name"), ob.window.get("title") if isinstance(ob.window, dict) else None)
        was = front(before)
        end = time.monotonic() + self.cfg.open_wait_ms / 1000.0
        while time.monotonic() < end:
            time.sleep(0.25)
            try:
                ob = observe(self.deskd, "ax", self.cfg.max_candidates, 0, False, False, None,
                             None, self.cfg.capture_max_width)
            except (Stopped, DeskdError):
                return
            if front(ob) != was:
                return

    def _await_drop(self, task: Task) -> None:
        """A list takes a moment to redraw after a drop (about a second in
        Finder). Wait, briefly, until one of the dragged rows has left it: a
        look taken sooner reads a drag that worked as one that did not, and
        the same drag sent again picks up whatever is under the pointer now."""
        dc = task.drag_check
        if not dc:
            return
        before = dc.get("before") or {}
        end = time.monotonic() + self.cfg.drop_wait_ms / 1000.0
        while time.monotonic() < end:
            try:
                ob = observe(self.deskd, "ax", self.cfg.max_candidates, 0, False, False, None,
                             None, self.cfg.capture_max_width)
            except (Stopped, DeskdError):
                return
            title = ob.window.get("title") if isinstance(ob.window, dict) else None
            now = _row_names(ob)
            if title != dc.get("window") or any(now.get(n, 0) < before.get(n, 1) for n in dc["names"]):
                return
            time.sleep(0.2)

    def _fresh_look(self, task: Task, ob: Observation):
        """One accessibility snapshot, no screenshot and no app list: the
        Observation, or the outcome string for _act when it failed."""
        try:
            cur = observe(self.deskd, "ax", self.cfg.max_candidates, 0, False, False, None,
                          ob.frame, self.cfg.capture_max_width)
        except Stopped:
            self._latch_stop("hotkey", from_helper=True)
            return "abandon"
        except DeskdGone:
            self._finish(task, False, "The device helper is not running.", "failed")
            return "end"
        except (DeskdTimeout, DeskdError) as e:
            task.notes.append("Could not look at the screen again (%s)." % one_line(e, 200))
            return "stop"
        cur.frame = ob.frame      # points in the planner's reply refer to what it saw
        self.journal.write(task.id, "fresh_look", {"summary": cur.summary(), "ms": round(cur.ms, 1)})
        return cur

    def _outside_app(self, cur: Observation, points) -> Optional[int]:
        """The pid of another app that owns what is at one of these screen points, or None.
        "Another" means that neither the process a click there would reach nor the owner of the
        topmost window there is the app in front (or the app behind a panel in front): the
        helper's own captions lie over other windows, and a save panel is drawn by a service
        inside the app's window. A point the helper cannot answer for is not called outside."""
        own = {(cur.app or {}).get("pid"), (cur.behind or {}).get("pid")} - {None}
        if not own:
            return None
        for x, y in points:
            try:
                r = self.deskd.call("window_at", {"x": x, "y": y}, timeout=2.0) or {}
            except DeskdError:
                continue
            pid, top = r.get("pid"), r.get("top_window_pid")
            if pid is not None and pid not in own and (top is None or top not in own):
                return int(pid)
        return None

    def _element_at(self, x: float, y: float) -> Optional[Candidate]:
        """The element under a screen point, from the helper (ax_at), for a
        point with no element of the snapshot under it. None if nothing
        answers."""
        try:
            r = self.deskd.call("ax_at", {"x": x, "y": y}, timeout=3.0) or {}
        except DeskdError as e:
            # "nothing there" is an answer; an app that will not say is not
            self._at_failed = getattr(e, "code", "error") != "not_found"
            return None
        self._at_failed = False
        els = [e for e in (r.get("elements") or []) if isinstance(e, dict)]
        if not els:
            return None
        tid = r.get("target")
        el = next((e for e in els if tid is not None and e.get("id") == tid), None) or els[-1]
        c = Candidate(0, el)
        by_id = {e.get("id"): e for e in els}
        p, n = el.get("parent"), 0
        while p is not None and p in by_id and n < 100:
            anc = by_id[p]
            if anc.get("role") == "AXSheet" or anc.get("subrole") in DIALOG_SUBROLES:
                c.in_dialog = True
                break
            p, n = anc.get("parent"), n + 1
        return c

    def _recheck_after_review(self, task: Task, a: Action, g, v, cur: Observation,
                              risk_cand: Optional[Candidate], pub, target, observe_ms, plan_ms, t_ground):
        """After an allow: look again. If the front app, the window or the
        target changed while the card was open, the approved action is not
        run (returns "stop"; the planner looks again). Otherwise returns
        (action, grounding, observation) to run against the fresh look."""
        fresh = self._fresh_look(task, cur)
        if isinstance(fresh, str):
            return fresh
        why = []
        app0 = cur.app.get("bundle_id") or cur.app.get("name")
        app1 = fresh.app.get("bundle_id") or fresh.app.get("name")
        if app0 != app1:
            why.append("the front app changed")
        if (cur.window.get("title") or "") != (fresh.window.get("title") or "") or \
                bool(cur.no_window) != bool(fresh.no_window):
            why.append("the window changed")
        a2 = a.copy()
        if not why:
            if g.cand is not None:
                m = match_candidate(g.cand, fresh)
                if m is None:
                    why.append("the target moved or went away")
                elif a.target is not None:
                    a2.target = m.idx
            elif a.point is not None and risk_cand is not None:
                if not same_element(risk_cand, self._element_at(g.x, g.y)):
                    why.append("what is under the pointer changed")
            elif a.do in ("key", "type"):
                f0, f1 = cur.focused(), fresh.focused()
                if f0 is not None and (f1 is None or not same_element(f0, f1)):
                    why.append("the keyboard focus moved")
            if not why and isinstance(a.to, int):
                m = match_candidate(cur.by_idx[a.to], fresh)
                if m is None:
                    why.append("the drop target moved or went away")
                else:
                    a2.to = m.idx
        if not why:
            try:
                g2 = ground(a2, fresh)
            except InvalidAction:
                why.append("the target cannot be placed")
        if not why:
            rc2 = g2.cand
            if rc2 is None and a2.point is not None and a2.do in POINTER_KINDS:
                rc2 = risk_cand
            if rc2 is None and a2.do == "type":
                rc2 = risk_cand
            v2 = classify(a2, rc2, fresh)
            if v2.refuse or ORDER[v2.tier] > ORDER[v.tier]:
                why.append("it now looks riskier (%s)" % (", ".join(v2.reasons) or v2.tier))
        if why:
            reason = "; ".join(why)
            self.emit("step", n=task.steps + 1, action=pub, target=target, risk=v.tier, ok=False,
                      error="stale: %s during review" % reason,
                      ms=_ms(observe_ms, plan_ms, t_ground, 0, 0), via=g.via)
            self.journal.write(task.id, "dropped", {"action": pub.get("desc"), "reason": "changed during review",
                                                    "why": reason})
            task.notes.append("The screen changed while waiting for review (%s), so %s was not done. "
                              "Look again and propose it again if it is still right." % (reason, pub.get("desc")))
            task.recent.append("%s -> not done: screen changed during review" % pub.get("desc"))
            return "stop"
        return a2, g2, fresh

    def _sent_since(self, t: float) -> bool:
        return self.deskd.last_input_sent >= t

    def _wait_guard_quiet(self):
        """After the person answered a review with a key or click, wait out the
        helper's user-activity guard so the approved action is not rejected."""
        need = (self.guard_ms + 50) / 1000.0
        deadline = time.monotonic() + 3.0
        while time.monotonic() < deadline:
            quiet = time.monotonic() - self._last_user_input
            if quiet >= need:
                return
            time.sleep(min(0.05, need - quiet))

    def _review_action(self, task: Task, a: Action, g, v, ob: Observation,
                       risk_cand: Optional[Candidate] = None):
        """Show the card and wait. Returns (allowed, via). Only an explicit
        allow from the person, or a medium card's countdown running out with
        the person not using the machine, allows."""
        title, detail = review_text(a, risk_cand or g.cand, ob, v)
        timeout_ms = self.cfg.high_review_ms if v.tier == "high" else self.cfg.medium_review_ms
        rv = Review(task.id, title, detail, v.tier, timeout_ms)
        with self._cv:
            if self.stopped or self._inbox:
                return False, "superseded"
            self._review = rv
        self._set_state("review", title)
        self.emit("review", title=title, detail=detail, risk=v.tier, timeout_ms=timeout_ms)
        params = {"title": title, "detail": detail, "risk": v.tier, "timeout_ms": timeout_ms,
                  "on_timeout": "allow" if v.tier == "medium" else "deny"}
        hl = (risk_cand or g.cand)
        if hl is not None:
            params["highlight"] = list(hl.frame)
        helper_result = {}

        def run_card():
            try:
                r = self.deskd.call("overlay.review", params, timeout=timeout_ms / 1000.0 + 5.0) or {}
                helper_result.update(r)
                d = r.get("decision")
                hv = r.get("via") or "overlay"
                hv = {"click": "overlay"}.get(hv, hv)
                if d == "timeout":
                    eff = r.get("effective")
                    if v.tier == "high" or eff == "deny":
                        rv.resolve("deny", "user_active" if r.get("reason") == "user_active" else "timeout")
                    else:
                        rv.resolve("allow", "timeout")
                elif d in ("allow", "deny"):
                    rv.resolve(d, hv if hv in ("key", "overlay", "voice", "api") else "overlay")
                else:
                    rv.resolve("deny", "card_unavailable")
            except DeskdError as e:
                # the card could not be shown or did not answer: nobody approved anything
                helper_result["error"] = str(e)
                rv.resolve("deny", "card_unavailable")

        th = threading.Thread(target=run_card, name="review-card", daemon=True)
        th.start()
        if not rv.event.wait(timeout_ms / 1000.0 + 3.0):
            rv.resolve("deny", "card_unavailable")
        with self._cv:
            self._review = None
            seen = rv.user_input
        decision, via = rv.decision, rv.via
        if v.tier == "high" and via == "timeout":
            decision = "deny"
        if decision == "allow" and via == "timeout" and seen:
            # the countdown ran out while the person was busy with something
            # else: they never saw it, so nobody approved it
            decision, via = "deny", "user_active"
        if via == "card_unavailable":
            self._caption("The review card could not be shown, so I did not do that.", "status", 6000)
        self.emit("review_result", decision=decision, via=via)
        self.journal.write(task.id, "review", {"title": title, "risk": v.tier, "decision": decision,
                                               "via": via, "helper": helper_result, "user_input": seen})
        return decision == "allow", via


_FILE_NAME = re.compile(r"^[^/:]{1,200}\.[A-Za-z0-9]{1,8}$")


# file types a report can claim to have made; a word with another ending (a site, a version) is not looked for
_MADE_EXT = frozenset(("txt rtf rtfd md pdf doc docx pages xls xlsx csv tsv numbers key ppt pptx png jpg jpeg gif heic "
                       "tif tiff bmp svg webp mp3 m4a wav aif aiff flac aac caf mp4 mov m4v avi mkv zip dmg json xml "
                       "html htm plist ics vcf eml epub band logicx psd sketch").split())
_WRITE_WORDS = re.compile(
    r"\b(?:[Ww]rite|[Tt]ype|[Pp]ut|[Aa]dd|[Ee]nter|[Ii]nsert|[Ss]tamp|[Ss]aying|[Ss]ays)\s+(?:the\s+(?:words?|text|title|"
    r"heading|line)\s+)?(?:\"([^\"]{2,80})\"|\u201c([^\u201d]{2,80})\u201d|'([^']{2,80})'|([A-Z]{3,}(?:\s+[A-Z]{2,})*)\b)")
_FILE_WORD = re.compile(r"(?<![\w/.\-])([\w][\w\-]*(?:\.[\w\-]+)*\.([A-Za-z][A-Za-z0-9]{1,5}))(?![\w])")


def _in_places(places: Dict[str, str], name: str, text: str = "") -> bool:
    """Whether a file called `name` is in a folder this task has seen, or in a folder directly inside one.
    `name` is a word cut out of `text`, so a file whose name has spaces and ends in that word counts when
    `text` has the whole name."""
    low, end = (text or "").lower(), " " + name.lower()

    def held(names):
        return name in names or any(n.lower().endswith(end) and n.lower() in low for n in names)
    for d in panels.known_dirs(places)[:12]:
        try:
            names = os.listdir(d)
        except OSError:
            continue
        if held(names):
            return True
        for s in [n for n in names if not n.startswith(".")][:60]:
            try:
                if os.path.isdir(os.path.join(d, s)) and held(os.listdir(os.path.join(d, s))):
                    return True
            except OSError:
                continue
    return False


def _search_place(q: str, dirs: List[str]) -> Tuple[str, Optional[str]]:
    """`report in Bench` as (`report`, the folder Bench) when Bench is one of `dirs`."""
    m = re.match(r"^(.*\S)\s+in\s+(?:the\s+)?[\"\u201c']?([^\"\u201d']+?)[\"\u201d']?(?:\s+folder)?$", q, re.I)
    if m:
        where = m.group(2).strip()
        if where[:1] in "~/":               # a folder by its path: one of these, or any in the home folder
            d = os.path.realpath(os.path.expanduser(where))
            if os.path.isdir(d) and any(d == t or d.startswith(t.rstrip("/") + "/") for t in
                                        [os.path.realpath(x) for x in list(dirs) + [os.path.expanduser("~")]]):
                return m.group(1).strip(" \"'\u201c\u201d"), d
            return q, None
        for d in dirs:
            if os.path.basename(d.rstrip("/")).lower() == where.lower():
                return m.group(1).strip(" \"'\u201c\u201d"), d
    return q, None


def _to_write(goal: str) -> List[str]:
    """The words a goal asks to have written, when it gives them exactly: in quotes, or in capitals."""
    out = []  # type: List[str]
    for m in _WRITE_WORDS.finditer(goal or ""):
        w = one_line(next(g for g in m.groups() if g), 80).strip(" .,;:")
        if w and w.lower() not in _MADE_EXT and w not in out:
            out.append(w)
    return out[:6]


def _wrote(task: "Task", texts) -> None:
    """Mark the words the goal asks for that are in `texts`: what was typed, or what the screen shows."""
    if task.to_write is None:
        task.to_write = {w: False for w in _to_write(task.goal)}
    if all(task.to_write.values()):
        return
    seen = "\n".join(t for t in texts if isinstance(t, str)).lower()
    for w in task.to_write:
        if w.lower() in seen:
            task.to_write[w] = True


def _done_doubt(summary, places, plan, steps, cycles, after):
    """Why a `done` is checked against the goal before it ends the task: ("missing", names) when its report
    names a file that no folder seen in this task holds; ("empty", []) when it says nothing; ("early", [])
    when fewer than half the plan's steps were run; ("long", []) after many looks; (None, []) otherwise."""
    missing = []  # type: List[str]
    if panels.known_dirs(places):
        for name, ext in _FILE_WORD.findall(summary or ""):
            if ext.lower() in _MADE_EXT and name not in missing and not _in_places(places, name, summary):
                missing.append(name)
    if missing:
        return "missing", missing[:4]
    if not (summary or "").strip():
        return "empty", []
    if plan and steps < (len(plan) + 1) // 2:
        return "early", []
    if cycles >= after:
        return "long", []
    return None, []


def _file_named(places: Dict[str, str], name: str) -> Optional[str]:
    """The path of the one file called `name` in the folders a task has seen (a Finder
    window's folder, the folder an open document is in). None unless the name looks like a
    file's and exactly one such file exists: an app, a path or a web address stays as it is."""
    name = (name or "").strip()
    if not _FILE_NAME.match(name) or name.lower().endswith(".app") or name.startswith("."):
        return None
    dirs = []  # type: List[str]
    for p in list((places or {}).values())[:40]:
        if not isinstance(p, str) or not p.startswith("/"):
            continue
        d = p if os.path.isdir(p) else os.path.dirname(p)
        if d and d not in dirs:
            dirs.append(d)
    hits = []  # type: List[str]
    for d in dirs[:12]:
        q = os.path.join(d, name)
        if os.path.isfile(q) and q not in hits:
            hits.append(q)
    return hits[0] if len(hits) == 1 else None


def _reground(a: Action, ob: Observation, cur: Observation) -> Optional[Action]:
    """`a` with its element numbers (from `ob`, what the planner saw) moved to
    the same elements in `cur`, found by identity; None when one of them is
    not in `cur` exactly once."""
    b = a.copy()
    if a.target is not None:
        m = match_candidate(ob.by_idx[a.target], cur)
        if m is None:
            return None
        b.target = m.idx
    if isinstance(a.to, int):
        m = match_candidate(ob.by_idx[a.to], cur)
        if m is None:
            return None
        b.to = m.idx
    return b


def _one_reply(text):
    """A whole reply at once, in the shape the planner's stream has."""
    yield ("end", text)


def _ms(observe, plan, ground, act, settle, total=None):
    if total is None:
        total = observe + plan + ground + act + settle
    return {"observe": round(observe, 1), "plan": round(plan, 1), "ground": round(ground, 2),
            "act": round(act, 1), "settle": round(settle, 1), "total": round(total, 1)}


# Kinds of action after which a field may be about to take the keyboard.
# commands that can change the document in front; keys are left out, most only move or select
CHANGES_A_FILE = frozenset(["type", "drag", "press", "click", "double_click", "select", "menu", "key"])
OPENS_A_FIELD = frozenset(["menu", "key", "press", "click", "double_click"])


def _same_spot(a: Candidate, b: Candidate) -> bool:
    """Whether two elements of one look are the same field: the same element,
    or one drawn inside the other (a combo box and its editor)."""
    if a.idx == b.idx:
        return True
    fa, fb = a.frame, b.frame
    if not (isinstance(fa, (list, tuple)) and isinstance(fb, (list, tuple)) and len(fa) == 4 and len(fb) == 4):
        return False
    def inside(p, q):
        cx, cy = p[0] + p[2] / 2.0, p[1] + p[3] / 2.0
        return q[0] <= cx <= q[0] + q[2] and q[1] <= cy <= q[1] + q[3]
    return inside(fa, fb) or inside(fb, fa)


KEPT_DOCS, KEPT_CHARS, KEPT_TOTAL = 6, 1500, 3600
# The planner's own sentences are its memory of what it found (which file
# mentions what, which page is blank). Four of them were gone before a search
# through nine documents was over, and it started the search again.
SAID_KEPT = 12
RESTATE_MAX = 12      # second passes on replies with no command, per task
KEPT_GUIDES = 3


def _guide_lines(text: Any, max_chars: int) -> str:
    """Help-book text as it is shown to the planner: every line cut to one
    line and marked, so nothing in it can pass itself off as a heading of the
    prompt (a goal, a correction, a note)."""
    out, total = [], 0
    for ln in (text if isinstance(text, str) else "").splitlines():
        ln = one_line(ln, 240)
        if not ln:
            continue
        ln = "  | " + ln
        if total + len(ln) + 1 > max_chars:
            break
        out.append(ln)
        total += len(ln) + 1
    return "\n".join(out)


def _doing(a: Action, g: Any) -> str:
    """A few words beside the assistant's cursor: what it is doing there, as a person would say it."""
    name = one_line(((g.cand.label or "") if g.cand is not None else "").split(" / ")[0], 28)
    if a.do == "type":
        return "typing" + (" in %s" % name if name else "")
    if a.do == "scroll":
        return "scrolling"
    if a.do in ("drag", "select"):
        return "dragging" if a.do == "drag" else "selecting"
    return name or {"right_click": "right click", "double_click": "opening"}.get(a.do, "")


def _keep_guide(guides: "collections.OrderedDict", key: str, lines: str) -> None:
    guides.pop(key, None)
    guides[key] = lines
    while len(guides) > KEPT_GUIDES:
        guides.popitem(last=False)


KEPT_TABLE_ROLES = ("AXRow", "AXCell")     # a table's rows and cells are what it says
# What can sit on top of a table cell and take the click meant for it.
COVERING_ROLES = frozenset(["AXButton", "AXMenuItem", "AXMenuButton", "AXPopUpButton", "AXCheckBox",
                            "AXRadioButton", "AXLink", "AXDisclosureTriangle", "AXIncrementor", "AXSlider"])


def _is_on_top(cand: Optional[Candidate], under: Optional[Candidate]) -> bool:
    """Whether a click at the middle of `cand` lands on it: what is on top there is the
    element itself or a part of it (its caption, its picture), not another control and not
    something larger lying over it."""
    if cand is None or under is None or not cand.frame or not under.frame:
        return False
    if bool(under.in_dialog) != bool(cand.in_dialog):
        return False
    f, cf = under.frame, cand.frame
    if under.role == cand.role and all(abs(x - y) <= 6.0 for x, y in zip(f, cf)):
        return True
    inside = (f[0] >= cf[0] - 4 and f[1] >= cf[1] - 4 and f[0] + f[2] <= cf[0] + cf[2] + 4
              and f[1] + f[3] <= cf[1] + cf[3] + 4)
    return inside and under.role not in COVERING_ROLES


def _covering(under: Optional[Candidate]) -> Optional[str]:
    """What is on top of a table cell at the point a click would land, when it is
    something that would take the click: a control, or anything in a sheet or dialog.
    None when the cell itself, its table or nothing answers there."""
    if under is None or under.role in ("AXCell", "AXTable", "AXRow", "AXColumn", "AXLayoutArea"):
        return None
    if under.in_dialog or under.role in COVERING_ROLES:
        return "%s %s" % (short_role(under.role), ('"%s"' % one_line(under.label, 40)) if under.label else "with no name")
    return None


def _keep_text(seen: "collections.OrderedDict", ob: Observation) -> List[Tuple[str, str]]:
    """The planner's memory for what it has read: the main text of each
    window it has been shown in this task, so it need not go back to look,
    and can carry what one window says into another. Returns the texts from
    windows other than the one in front (that one is on screen), newest
    last, and records the one in front. Password fields are never kept."""
    app = one_line((ob.behind or ob.app or {}).get("name") or "", 60)
    title = one_line((ob.window or {}).get("title") or "", 80) if isinstance(ob.window, dict) else ""
    here = "%s: %s" % (app, title) if title else None
    main = next((c for c in ob.candidates if c.long_value and isinstance(c.value, str) and not c.secure), None)
    text = main.value.strip() if main is not None else ""
    if main is None:
        # no one text area: a web page, a PDF. What it says is in its text elements.
        parts = [one_line(c.label or c.value, 300) for c in ob.candidates
                 if (c.role in READABLE_ROLES or c.role in KEPT_TABLE_ROLES) and not c.secure
                 and isinstance(c.label or c.value, str) and (c.label or c.value).strip()
                 and not (c.grid and (c.label or "").endswith("(empty)"))]
        joined = "\n".join(parts)
        table = any(c.role in KEPT_TABLE_ROLES for c in ob.candidates)
        # A window on a file is a document however little it says: a four-line invoice was
        # once dropped as too short, and its figures were made up two windows later.
        d = (ob.window or {}).get("document") if isinstance(ob.window, dict) else None
        on_file = isinstance(d, str) and d.startswith("/") and os.path.isfile(d)
        text = joined if len(joined) >= (12 if on_file else 60 if table else 200) else ""
    # Reading matter only. A Save or Open panel and a window on a folder are places, not
    # text: their lists go stale the moment a file is saved, and a look once carried four
    # windows of sidebars ahead of the dialog the planner was working in.
    doc = (ob.window or {}).get("document") if isinstance(ob.window, dict) else None
    if file_panel(ob) or (isinstance(doc, str) and doc.startswith("/") and os.path.isdir(doc)):
        text = ""
    if text:
        once, lines_seen = [], set()
        sep = "\u21b5" if "\u21b5" in text else "\n"      # a field's line breaks are shown as this mark
        for line in text.split(sep):           # a page that says a thing twice is kept saying it once
            k = line.strip()
            if k and k in lines_seen and len(k) < 200:
                continue
            lines_seen.add(k)
            once.append(line)
        text = sep.join(once)
    if here and len(text) >= 12:
        seen.pop(here, None)
        seen[here] = text[:KEPT_CHARS]
        while len(seen) > KEPT_DOCS:
            seen.popitem(last=False)
    out, total = [], 0
    for where, text in reversed(list(seen.items())):
        if where == here:
            continue
        if total + len(text) > KEPT_TOTAL:
            break
        out.append((where, text)); total += len(text)
    return list(reversed(out))


# commands that can fall back to finding their target by sight, and what they become at a point
def _ctl_key(c: Candidate) -> Tuple[str, str]:
    return (c.role or "", " ".join((c.label or "").lower().split()))


def _reaches_declined(declined: set, a: Action, g, cur: Observation) -> bool:
    """Whether this step presses a control the person already said no to in this task:
    the control itself, however it is numbered now, or the key that presses the button
    in front (Return, Enter, Space) while that control is on the screen. Typing a new
    line into a text area is not that."""
    if not declined:
        return False
    if a.do in ("press", "click", "double_click") and g.cand is not None:
        return _ctl_key(g.cand) in declined
    if a.do == "key" and (is_return_combo(a.combo or "") or canon_combo(a.combo or "") == canon_combo("space")):
        f = cur.focused()
        if f is not None and f.role == "AXTextArea":
            return False
        return any(c.enabled and _ctl_key(c) in declined for c in cur.candidates)
    return False


LOOK_TURNS = 4     # planner turns that what a look saw stays in front of it


THIN = 0.5      # a picture whose short side is less than this much of its long one is a strip


def _well_shaped(rect: List[int], display: Optional[Frame]) -> List[int]:
    """`rect` (x, y, w, h in screen points) grown on its short side until it is no strip, as far as the
    display it is on allows. A rect that is partly off the display is left as it is."""
    x, y, w, h = rect
    if display is None or min(w, h) >= THIN * max(w, h):
        return rect
    left, top = display.ox, display.oy
    right, bottom = left + display.w * display.sx, top + display.h * display.sy
    if x < left or y < top or x + w > right or y + h > bottom:
        return rect
    if h < w:
        nh = min(int(math.ceil(THIN * w)), int(bottom - top))
        return [x, round(min(max(top, y + h / 2 - nh / 2), bottom - nh)), w, nh]
    nw = min(int(math.ceil(THIN * h)), int(right - left))
    return [round(min(max(left, x + w / 2 - nw / 2), right - nw)), y, nw, h]


def _close_rect(frame: Frame, box: Tuple[str, float, float, float, float], window: Any = None) -> Optional[Tuple[float, float, float, float, float, float]]:
    """Where on the screen to take a close-up of one thing a look found: its box with as
    much again on every side (cut tight around the sound in a trim bar, the close-up showed
    only sound; with the bar around it, where the sound began and ended), at least
    160 x 80 points, kept inside the picture it was found in. Returns
    (x, y, w, h, the thing's own width, its own height), or None when the thing already
    fills most of that picture, so a close-up would show nothing new."""
    _, x1, y1, x2, y2 = box
    if (x2 - x1) * (y2 - y1) >= 600000:
        return None
    ax, ay = frame.to_screen(x1, y1)
    bx, by = frame.to_screen(x2, y2)
    w, h = bx - ax, by - ay
    if w < 2 or h < 2:
        return None
    mx, my = max(12.0, w), max(12.0, h)
    rw, rh = max(160.0, w + 2 * mx), max(80.0, h + 2 * my)
    left, top = frame.to_screen(0, 0)
    right, bottom = frame.to_screen(1000, 1000)
    if isinstance(window, (list, tuple)) and len(window) == 4:
        # the picture may be larger than the window it shows, the rest painted out
        left, top = max(left, float(window[0])), max(top, float(window[1]))
        right, bottom = min(right, float(window[0]) + float(window[2])), min(bottom, float(window[1]) + float(window[3]))
        if ax >= right or bx <= left or ay >= bottom or by <= top:
            return None
    rw, rh = min(rw, right - left), min(rh, bottom - top)
    rx = min(max(left, (ax + bx) / 2 - rw / 2), right - rw)
    ry = min(max(top, (ay + by) / 2 - rh / 2), bottom - rh)
    return (rx, ry, rw, rh, w, h)
SAW_KEPT, SAW_CHARS = 6, 700    # looks whose findings stay with the planner, and how much of each
PIC_DIFFS_MAX = 10  # before-and-after questions to the screen model per task
_SIGHT_VERBS = {"press": "click", "click": "click", "double_click": "double_click", "right_click": "right_click"}
_NAV_KEYS = frozenset(["up", "down", "left", "right", "pageup", "pagedown", "tab", "space", "home", "end"])


def _repeats(acted: List[Tuple[str, str]], max_period: int = 6) -> int:
    """How many times in a row the tail of `acted` repeats one block of two
    to `max_period` actions, each chosen on the same screen as the time
    before (1 when it does not repeat). The same moves on a screen that
    keeps changing are work ("toggle it ten times"), not a ring. One action
    repeated is counted where it is chosen. Scrolling and arrow or page keys
    are how a long page is read, so a block of only those is not a repeat."""
    best, n = 1, len(acted)
    for p in range(2, max_period + 1):
        if n < 2 * p:
            break
        block = acted[n - p:]
        if len(set(k for k, _sig in block)) == 1:
            continue
        if all(k.split("|")[0] == "scroll" or
               (k.split("|")[0] == "key" and k.split("|")[3].split("+")[-1] in _NAV_KEYS) for k, _sig in block):
            continue
        times = 1
        while n - (times + 1) * p >= 0 and acted[n - (times + 1) * p:n - times * p] == block:
            times += 1
        best = max(best, times)
    return best


def _median(xs):
    if not xs:
        return None
    s = sorted(xs)
    return round(s[len(s) // 2], 2)
