"""Configuration and endpoint resolution.

Resolution order for the model endpoint: CLI flags, then environment
(DESKTOP_PILOT_MODEL_URL / DESKTOP_PILOT_MODEL, optional
DESKTOP_PILOT_VISION_MODEL_URL / DESKTOP_PILOT_VISION_MODEL), then a named peer
from Ocean's mesh configuration (env OCEAN_MESH_PEERS or the file
~/.config/ocean-rs/mesh.env, format ``name=url,name=url``). The mesh file is
only ever read. No hostname or address is hard-coded here.
"""

import os
from dataclasses import dataclass, field
from typing import Dict, List, Optional

PLUGIN_DIR = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DEFAULT_STATE_DIR = os.path.expanduser("~/.local/state/ocean/desktop-control")
MESH_FILE = os.path.expanduser("~/.config/ocean-rs/mesh.env")


@dataclass
class Config:
    # helper
    deskd_argv: Optional[List[str]] = None
    deskd_socket: Optional[str] = None
    deskd_call_timeout_s: float = 10.0
    # model
    model_url: Optional[str] = None
    model: Optional[str] = None
    vision_model_url: Optional[str] = None
    vision_model: Optional[str] = None
    api_key: Optional[str] = None
    model_timeout_s: float = 20.0       # time allowed to the first token / between chunks
    model_total_timeout_s: float = 60.0
    max_tokens: int = 500
    # When a step did not change the screen or the same move keeps coming back,
    # the next plan call lets the model reason first. Slower (seconds), so it
    # is used only then. Empty string turns it off.
    stuck_reasoning: str = "low"
    plan_first: bool = True             # a goal of several parts is thought through once, before the first step
    plan_min_words: int = 12            # shorter goals are one or two steps: act at once
    plan_reasoning: str = "low"
    plan_max_tokens: int = 1500
    keep_originals: bool = True         # copy a file first when the request makes a new one out of it
    keep_wait_s: float = 2.0            # for that answer, before the first change; it is asked when the file is seen
    plan_wait_s: float = 4.0            # how long the first step waits for it; later it joins the task when it lands
    plan_timeout_s: float = 20.0        # no plan by then: go on without one
    plan_grace_s: float = 25.0          # unless the model has begun answering: then this much longer, at most
    think_always: bool = False          # let the planner reason before every reply, not only when stuck (slower; for measuring)
    stuck_max_tokens: int = 1500
    # Screen models that answer in the UI-TARS format (see pilot/tars.py).
    vision_style: str = "auto"          # auto (by model name) | generic | tars | owl
    owl_image_turns: int = 2            # earlier screenshots replayed to a GUI-Owl acting model (each costs time and context)
    sight_family: str = ""              # screen-pointing model for what the element list cannot show: qwen | holo2 | guiowl | tars
    tars_min_image_tokens: int = 1024   # the serving build's image size clamp, in 28x28 patches
    tars_max_image_tokens: int = 2048
    tars_reply_tokens: int = 160
    planner_sees: bool = False          # the planner reads pictures itself: while a picture is worked on, it goes into its own request
    # loop
    mode: str = "auto"                  # ax | vision | auto
    max_candidates: int = 120
    sparse_threshold: int = 6           # fewer labelled candidates than this -> add a screenshot in auto mode
    max_steps: int = 150
    max_batch: int = 12
    max_declines: int = 2          # the review that ends a task: the first decline lets it try another way
    restate: bool = True          # a reply with no command gets one short second call that writes the command for what it said
    done_check_after: int = 8     # a task that took this many looks or more is asked once to check its "done" against the goal (0: never)
    done_untouched_check: bool = True   # a "done" before any command has run is asked once whether something was to be done
    nudge_after_steps: int = 10   # from this many steps on, each look reminds the planner how long it has been at it
    place_search: bool = True          # goto may look a folder up on disk by name
    place_search_ms: int = 600
    file_search_ms: int = 2500         # `search "words"`: how long the disk is read for names and text
    place_roots: Optional[List[str]] = None   # where that lookup starts; the home folder when unset
    place_index: bool = True           # keep this Mac's folder names in memory, read in the background
    place_index_refresh_s: int = 1800
    type_focus_wait_ms: int = 3000
    prose_lines_max: int = 40        # a reply this many lines long with no command is cut off (0: never). Was 4: that cut
                                     # a list the planner was sorting on paper, and it wrote the same list again
    goto_panel_wait_ms: int = 1500     # how long goto waits for a Save or Open panel to appear
    menu_commands: bool = True         # `menu "File > Save"`, and the app's menu names in the planner's view
    menu_changes: bool = True          # "What changed" also says what the app's menus show a step did (undo name, commands now available)
    menu_changes_ms: int = 200         # the most that read may take; measured 10 to 180 ms on Finder, TextEdit and Preview
    name_wait_ms: int = 900            # how long a later command of a reply waits for the element it names to appear
    help_lookup: bool = False          # read this Mac's own help books for how an app does a task (helpbook.py)
    help_fetch: bool = False           # also fetch a topic's page from Apple's help site (only the book and topic id go out); off: the text already on this Mac
    notebook: bool = True              # learn from finished tasks on this Mac and recall what fits (notebook.py)
    goto_field_wait_ms: int = 400      # for the go-to-folder field to open before typing into it
    # A request that is one plain command (open an app, scroll, press a key,
    # click the one control with that name) skips the planner; see instant.py.
    instant: bool = True
    resume_after_idle_ms: int = 1500
    resume_after_move_ms: int = 600    # after the pointer only moved (no click, key or scroll)
    settle_timeout_ms: int = 1500
    settle_ms: int = 150
    open_wait_ms: int = 5000       # how long to wait for a window to come up after a file is opened from a list
    drop_wait_ms: int = 2500       # how long to wait for a list to redraw after a drag and drop
    medium_review_ms: int = 4000
    high_review_ms: int = 30000
    capture_max_width: int = 1280
    earlier_steps: int = 36             # lines of this task's own earlier steps shown with every look (0: only the last six)
    look_max_width: int = 800
    backup_after_s: float = 4.0         # with backup eyes: a look the main eyes have not begun to answer by then is asked of them too
    # Two captures go to the screen model when it is asked what a step changed. Measured on frames from a live
    # run (Qwen 3.5 9B, an M4): 800 px 5 s, 560 px 2.7 s, 448 px 2 s; at 448 it misread a word, at 560 it did not.
    look_closer: bool = True            # a small thing a look finds, or one looked for twice, is looked at again close up
    look_closer_px: int = 24            # "small": this many screen points or fewer on its shorter side
    diff_max_width: int = 560           # a look at a picture: the local model's time grows with the pixels it is sent
    speak: bool = False                 # speak step status aloud 
    memory_file: str = ""               # what it remembers about the person, a Markdown list ("" : nothing is remembered)
    skills_dirs: List[str] = field(default_factory=list)   # folders of SKILL.md-style notes the planner is given when they fit
    steer: bool = False                 # what is said while it works is understood first, and halts it only when it has to
    dead_ends: int = 3                  # moves that may be closed off as leading nowhere before the person is asked
    skills_wait_s: float = 0.25         # how long a first step waits for them
    show_answers: bool = False          # with captions off: what a request asked to be told is shown, a long one in a text window
    captions: bool = True               # off: only questions and failures are shown on screen, not what it heard or is doing
    speak_done: bool = True             # speak the summary / questions for voice-started tasks
    auto_context_s: int = 900           # include the previous task as context if it ended this recently
    # storage / sockets
    state_dir: str = DEFAULT_STATE_DIR
    socket_path: Optional[str] = None
    keep_frames: bool = False
    # At start-up, keep the journals (and saved frames) of this many newest
    # tasks and nothing older than this many days. 0 turns a limit off.
    retain_tasks: int = 200
    retain_days: int = 30
    # Before a task's first look, note where the front window of every other
    # running app is (its file or folder), within this many ms. 0 turns it off.
    seed_places_ms: int = 300
    seed_places_max: int = 6
    # voice
    listen: bool = False
    stt_cmd: Optional[str] = None
    stt_serve: bool = False
    extra: Dict[str, str] = field(default_factory=dict)

    def resolved_socket(self) -> str:
        return self.socket_path or os.path.join(self.state_dir, "pilot.sock")


def parse_mesh_peers(text: str) -> Dict[str, str]:
    """Parse ``name=url,name=url`` (also tolerates newlines, comments and a
    leading ``OCEAN_MESH_PEERS=`` assignment as found in env files)."""
    peers: Dict[str, str] = {}
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("export "):
            line = line[len("export "):].strip()
        if line.startswith("OCEAN_MESH_PEERS="):
            line = line[len("OCEAN_MESH_PEERS="):]
        line = line.strip().strip('"').strip("'")
        for part in line.split(","):
            part = part.strip()
            if "=" not in part:
                continue
            name, url = part.split("=", 1)
            name, url = name.strip(), url.strip()
            if name and url and "://" in url:
                peers[name] = url
    return peers


def mesh_peers(env: Optional[Dict[str, str]] = None, mesh_file: str = MESH_FILE) -> Dict[str, str]:
    env = os.environ if env is None else env
    if env.get("OCEAN_MESH_PEERS"):
        return parse_mesh_peers(env["OCEAN_MESH_PEERS"])
    try:
        with open(mesh_file, "r", encoding="utf-8") as fh:
            return parse_mesh_peers(fh.read())
    except OSError:
        return {}


def resolve_models(cli_url: Optional[str], cli_model: Optional[str],
                   cli_vision_url: Optional[str], cli_vision_model: Optional[str],
                   peer: Optional[str] = None,
                   env: Optional[Dict[str, str]] = None,
                   mesh_file: str = MESH_FILE) -> Dict[str, Optional[str]]:
    env = os.environ if env is None else env
    url = cli_url or env.get("DESKTOP_PILOT_MODEL_URL")
    source = "cli" if cli_url else ("env" if url else None)
    if not url:
        peer = peer or env.get("DESKTOP_PILOT_MODEL_PEER")
        peers = mesh_peers(env, mesh_file)
        if peer and peer in peers:
            url, source = peers[peer], "mesh:" + peer
    model = cli_model or env.get("DESKTOP_PILOT_MODEL")
    vurl = cli_vision_url or env.get("DESKTOP_PILOT_VISION_MODEL_URL")
    vmodel = cli_vision_model or env.get("DESKTOP_PILOT_VISION_MODEL")
    return {"url": url, "model": model, "vision_url": vurl, "vision_model": vmodel,
            "source": source}


def default_deskd_argv(env: Optional[Dict[str, str]] = None) -> Optional[List[str]]:
    env = os.environ if env is None else env
    if env.get("DESKD_BIN"):
        return [env["DESKD_BIN"]]
    for p in (os.path.join(PLUGIN_DIR, "bin", "deskd"),
              os.path.join(PLUGIN_DIR, "native", ".build", "release", "deskd"),
              os.path.join(PLUGIN_DIR, "native", ".build", "debug", "deskd")):
        if os.path.isfile(p) and os.access(p, os.X_OK):
            return [p]
    return None


def default_state_dir(env: Optional[Dict[str, str]] = None) -> str:
    env = os.environ if env is None else env
    return env.get("DESKTOP_PILOT_STATE_DIR") or DEFAULT_STATE_DIR
