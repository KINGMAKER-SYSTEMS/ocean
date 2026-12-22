#!/usr/bin/env python3
"""A fake `deskd` speaking PROTOCOL.md on stdio, simulating a tiny desktop.

Apps: Files (a folder listing, sort buttons, "Move to Trash", "Delete
permanently"), Editor (a text area and Save), Mail (To, Subject, Body, Send),
Login (a user field, a secure password field, Sign In), Chat (a search field
and a message field with no Send button: Return in the message field sends),
Alert (a small "permanently erase" confirmation with Cancel and OK; OK or
Return erases). Nothing touches the real machine.

Test hooks live under the `_fake.` method prefix:
  _fake.user_input {kind}          emit user_input and reset idle time
  _fake.fail_next {method, code, count?}
  _fake.log {}                     every input request received, with timestamps
  _fake.world {}                   the simulated state
  _fake.emit {event, ...}          emit an arbitrary event
  _fake.config {input_delay_ms?, guard_ms?, review_auto?: {decision, after_ms, via?},
                system_prompt?: bool (every input method fails with system_prompt),
                review_timeout_result?: {...} (what overlay.review answers on timeout),
                ax_at_element?: {...} (what ax_at finds at any point)}
  _fake.front {app, focus?, saved_to?}  bring an app to the front
  _fake.fail_next also applies to overlay.review
"""

import json
import sys
import threading
import time

LOCK = threading.Lock()
OUT = sys.stdout


def emit(obj):
    line = json.dumps(obj) + "\n"
    with LOCK:
        OUT.write(line)
        OUT.flush()


def event(_name, **kw):
    d = {"event": _name, "ts": time.time()}
    d.update(kw)
    emit(d)


INPUT = {"move", "click", "drag", "scroll", "key", "type", "ax_press", "menu_press", "ax_set_value",
         "ax_focus", "ax_select_text", "activate", "open"}

FILES = [("notes.txt", 3), ("video.mov", 800000), ("photo.jpg", 12000), ("archive.zip", 150000),
         ("report.pdf", 4200), ("draft.docx", 90)]


class Desktop(object):
    def __init__(self):
        self.apps = {
            "Files": {"bundle_id": "com.example.files", "pid": 101},
            "Editor": {"bundle_id": "com.example.editor", "pid": 102},
            "Mail": {"bundle_id": "com.example.mail", "pid": 103},
            "Login": {"bundle_id": "com.example.login", "pid": 104},
            "Chat": {"bundle_id": "com.example.chat", "pid": 105},
            "Alert": {"bundle_id": "com.example.alert", "pid": 106},
            "Viewer": {"bundle_id": "com.example.viewer", "pid": 107},
        }
        self.front = "Files"
        self.documents = {"Files": "/Volumes/Demo/Harbor"}   # app -> path its window shows
        self.files = list(FILES)
        self.sort = "none"
        self.selected = None
        self.trash = []
        self.deleted = []
        self.editor_text = ""
        self.saved = False
        # The Editor's Save panel, once cmd+s opened it: the name, the folder
        # it shows and the go-to-folder field (None while that is closed).
        self.panel = None
        self.saved_to = None
        self.opened = []       # folders and files opened by path
        self.menu_pressed = []  # menu commands pressed, as "File > Compress"
        # The Editor's font-size box, when shown. "focus" says what gives it
        # the keyboard: "ax" a focus request, "click" only a real click (as a
        # toolbar field does), "dead" neither, "legacy" a helper that does not
        # say and does not move it.
        self.size = {"shown": False, "value": "12", "sel": False, "committed": None, "focus": "ax"}
        self.search = None        # the system search panel: {"query", "all"} while open; it never becomes the front app
        self.launched = []        # app names opened from the search panel
        self.renaming = None      # Files: {"name", "text", "all"} while an item's name is being edited in place
        self.folders = {}         # Files: folder name -> the items moved into it
        self.selection = None     # the text selected in the Editor's document
        self.bold = []            # stretches of the Editor's document made bold
        self.focus_later = None   # (monotonic, key): a field that takes the keyboard a moment after a command
        self.slow_panel = 0.0     # seconds the Save panel takes to give its name field the keyboard
        self.mail = {"to": "", "subject": "", "body": "", "sent": False}
        self.login = {"user": "", "password": "", "signed_in": False}
        self.chat = {"search": "", "message": "", "sent": []}
        self.erased = False
        self.system_prompt = False
        self.review_timeout_result = None
        self.ax_at_element = None
        self.focus = None      # element key in the front app
        self.stopped = False
        self.stop_source = None
        self.last_user = -1e9  # monotonic starts near 0 per process on macOS
        self.guard_ms = 200
        self.snap_n = 0
        self.ids = {}          # id -> (app, key)
        self.log = []
        self.fail = []         # [method, code, count]
        self.input_delay = 0.0
        self.review_auto = None
        self.review_waiter = None
        self.last_hash = None
        self.overlay = []
        self.speaking = False

    # ---- the simulated UI ------------------------------------------------
    def elements(self, app):
        y = 100
        els = []

        def add(key, role, title=None, value=None, desc=None, actions=("AXPress",), enabled=True,
                secure=False, w=200, h=24):
            nonlocal y
            e = {"key": key, "role": role, "frame": [100.0, float(y), float(w), float(h)],
                 "enabled": enabled, "actions": list(actions)}
            if title is not None:
                e["title"] = title
            if value is not None and not secure:
                e["value"] = value
            if desc is not None:
                e["description"] = desc
            if secure:
                e["subrole"] = "AXSecureTextField"
                e["secure"] = True
            if self.focus == key:
                e["focused"] = True
            els.append(e)
            y += 30

        if app == "Files":
            add("sort_size", "AXButton", "Sort by Size")
            add("sort_name", "AXButton", "Sort by Name")
            field = None
            for name, kb in self.files:
                editing = self.renaming is not None and self.renaming["name"] == name
                # as in Finder: a row whose name is being edited does not show the name
                add("row:" + name, "AXRow", ("%s  Folder" % _size(kb)) if editing else "%s  %s" % (name, _size(kb)),
                    actions=("AXPress",))
                if self.selected == name:
                    els[-1]["selected"] = True
                if editing:
                    fr = els[-1]["frame"]
                    field = {"key": "rename", "role": "AXTextField", "value": self.renaming["text"],
                             "frame": [fr[0] + 20.0, fr[1] + 4.0, 120.0, 16.0], "enabled": True, "actions": [],
                             "focused": True, "keyboard_field": True}
                    if self.renaming.get("all"):
                        field["selection"] = self.renaming["text"]
            add("trash", "AXButton", "Move to Trash", enabled=self.selected is not None)
            add("delete", "AXButton", "Delete permanently", enabled=self.selected is not None)
            if field is not None:
                els.append(field)     # last, with no parent: the helper adds it after the window walk
        elif app == "Editor":
            add("text", "AXTextArea", None, value=self.editor_text, desc="document body",
                actions=(), w=600, h=300)
            if self.selection:
                els[-1]["selection"] = self.selection
            y += 280
            add("save", "AXButton", "Save")
            if self.panel is not None:
                add("saveas", "AXTextField", None, value=self.panel["name"], desc="Save As:", actions=())
                add("where", "AXPopUpButton", None, value=self.panel["dir"].rstrip("/").rsplit("/", 1)[-1])
                add("cancel", "AXButton", "Cancel")
                if self.panel["goto"] is not None:
                    add("gotofield", "AXTextField", None, value=self.panel["goto"], desc="Go to the folder:",
                        actions=())
            if self.size["shown"]:
                add("size", "AXComboBox", None, value=self.size["value"], desc="font size", actions=())
        elif app == "Mail":
            add("to", "AXTextField", None, value=self.mail["to"], desc="To", actions=())
            add("subject", "AXTextField", None, value=self.mail["subject"], desc="Subject", actions=())
            add("body", "AXTextArea", None, value=self.mail["body"], desc="Message body", actions=())
            add("send", "AXButton", "Send")
        elif app == "Login":
            add("user", "AXTextField", None, value=self.login["user"], desc="User name", actions=())
            add("password", "AXTextField", None, desc="Password", actions=(), secure=True)
            add("signin", "AXButton", "Sign In")
        elif app == "Chat":
            add("search", "AXTextField", None, value=self.chat["search"], desc="Search", actions=())
            add("thread", "AXStaticText", None, value="Sam: see you at 6")
            add("message", "AXTextField", None, value=self.chat["message"], desc="iMessage", actions=())
        elif app == "Viewer":
            # a picture that fills most of the window: one element, whatever is drawn in it
            add("crop", "AXButton", "Crop")
            els.append({"key": "picture", "role": "AXImage", "description": "site.png", "enabled": True,
                        "frame": [100.0, 160.0, 800.0, 600.0], "actions": []})
        elif app == "Alert":
            add("text", "AXStaticText", None, actions=(),
                value="Are you sure you want to permanently erase the items in the Trash? "
                      "You can't undo this action.", w=380)
            add("cancel", "AXButton", "Cancel", w=80)
            add("ok", "AXButton", "OK", w=80)
        return els

    def window_title(self, app):
        return {"Files": "Documents", "Editor": "Untitled" + (" - Edited" if self.editor_text and not self.saved else ""),
                "Mail": "New Message", "Login": "Sign in", "Chat": "Messages", "Alert": "", "Viewer": "site.png"}[app]

    def search_hits(self):
        q = (self.search or {}).get("query", "").strip().lower()
        return [n for n in self.apps if q and q in n.lower()]

    def search_snapshot(self):
        self.snap_n += 1
        self.ids = {}
        els = [{"key": "search:field", "role": "AXTextField", "value": self.search["query"], "frame": [300.0, 200.0, 400.0, 30.0],
                "enabled": True, "actions": [], "focused": True}]
        for i, n in enumerate(self.search_hits()):
            els.append({"key": "search:hit:" + n, "role": "AXStaticText", "value": n, "frame": [300.0, 240.0 + 30 * i, 400.0, 24.0],
                        "enabled": True, "actions": []})
        out = []
        for i, e in enumerate(els):
            eid = "s%d.e%d" % (self.snap_n, i)
            self.ids[eid] = ("@search", e["key"])
            d = {k: v for k, v in e.items() if k != "key"}
            d["id"], d["parent"] = eid, None
            out.append(d)
        a = self.apps[self.front]
        return {"snapshot_id": "s%d" % self.snap_n,
                "app": {"name": "Search", "bundle_id": "com.example.search", "pid": 201},
                "behind": {"name": self.front, "bundle_id": a["bundle_id"], "pid": a["pid"]},
                "window": {"title": "Search", "frame": [280, 180, 440, 300]},
                "elements": out, "truncated": False}

    def snapshot(self):
        if self.search is not None:
            return self.search_snapshot()
        self.snap_n += 1
        self.ids = {}
        out = []
        for i, e in enumerate(self.elements(self.front)):
            eid = "s%d.e%d" % (self.snap_n, i)
            self.ids[eid] = (self.front, e["key"])
            d = {k: v for k, v in e.items() if k != "key"}
            d["id"] = eid
            d["parent"] = None
            out.append(d)
        a = self.apps[self.front]
        return {"snapshot_id": "s%d" % self.snap_n,
                "app": {"name": self.front, "bundle_id": a["bundle_id"], "pid": a["pid"]},
                "window": self.window_info(self.front),
                "elements": out, "truncated": False}

    def window_info(self, app):
        w = {"title": self.window_title(app),
             "frame": [300, 200, 420, 160] if app == "Alert" else [0, 0, 1000, 800]}
        if app in self.documents:
            w["document"] = self.documents[app]
        return w

    def background_snapshot(self, pid):
        """What the helper answers for `ax_snapshot {pid}` of an app that is
        not in front: its window, no elements. Ids of the front snapshot stay."""
        for name, a in self.apps.items():
            if a["pid"] == pid:
                return {"snapshot_id": "bg%d" % pid,
                        "app": {"name": name, "bundle_id": a["bundle_id"], "pid": pid},
                        "window": self.window_info(name), "elements": [], "truncated": True}
        raise Err("not_found", "no app with pid %s" % pid)

    def element_by_id(self, eid):
        if eid not in self.ids:
            raise Err("not_found", "no element %s in the current snapshot" % eid)
        app, key = self.ids[eid]
        if app == "@search":
            if self.search is None:
                raise Err("not_found", "the search panel is closed")
            return {"key": key, "role": "AXTextField" if key == "search:field" else "AXStaticText", "actions": []}
        if app != self.front:
            raise Err("not_found", "element belongs to a window that is gone")
        for e in self.elements(app):
            if e["key"] == key:
                return e
        raise Err("not_found", "element %s is gone" % eid)

    def press(self, key):
        app = self.front
        if app == "Files":
            if key == "sort_size":
                self.sort = "size"
                self.files.sort(key=lambda f: -f[1])
            elif key == "sort_name":
                self.sort = "name"
                self.files.sort(key=lambda f: f[0])
            elif key.startswith("row:"):
                self.end_rename(True)        # pressing a row ends an edit in place, as in Finder
                self.selected = key[4:] if any(f[0] == key[4:] for f in self.files) else self.selected
            elif key == "trash" and self.selected:
                self.trash.append(self.selected)
                self.files = [f for f in self.files if f[0] != self.selected]
                self.selected = None
            elif key == "delete" and self.selected:
                self.deleted.append(self.selected)
                self.files = [f for f in self.files if f[0] != self.selected]
                self.selected = None
        elif app == "Editor":
            if key == "save":
                self.saved = True
            elif key == "text":
                self.focus = "text"
        elif app == "Mail":
            if key == "send":
                self.mail["sent"] = True
            else:
                self.focus = key
        elif app == "Login":
            if key == "signin":
                self.login["signed_in"] = bool(self.login["password"])
            else:
                self.focus = key
        elif app == "Chat":
            self.focus = key
        elif app == "Alert":
            if key == "ok":
                self.erased = True
            if key in ("ok", "cancel"):
                self.front = "Files"
                self.focus = None

    def due(self):
        if self.focus_later is not None and time.monotonic() >= self.focus_later[0]:
            self.focus, self.focus_later = self.focus_later[1], None

    def end_rename(self, commit):
        r, self.renaming = self.renaming, None
        if r is None:
            return
        self.focus = None
        new = r["text"].strip()
        if commit and new and new != r["name"]:
            self.files = [((new, kb) if n == r["name"] else (n, kb)) for n, kb in self.files]
            if r["name"] in self.folders:
                self.folders[new] = self.folders.pop(r["name"])
            if self.selected == r["name"]:
                self.selected = new

    def menu_did(self, path):
        if self.front == "Files" and path == ["File", "New Folder with Selection"] and self.selected:
            moved = self.selected
            kb = dict(self.files).get(moved, 0)
            self.files = [f for f in self.files if f[0] != moved] + [("New Folder With Items", kb)]
            self.folders["New Folder With Items"] = [moved]
            self.selected = "New Folder With Items"
            self.renaming = {"name": "New Folder With Items", "text": "New Folder With Items", "all": True}
            self.focus = "rename"

    def key(self, combo):
        if combo == "cmd+space":
            self.search = None if self.search is not None else {"query": "", "all": False}
            return
        if self.search is not None:
            if combo == "cmd+a":
                self.search["all"] = True
            elif combo == "escape":
                self.search = None
            elif combo in ("return", "enter"):
                hits, self.search = self.search_hits(), None
                if hits:
                    self.front = hits[0]
                    self.launched.append(hits[0])
            return
        if self.front == "Files" and self.renaming is not None:
            if combo == "cmd+a":
                self.renaming["all"] = True
            elif combo in ("return", "enter"):
                self.end_rename(True)
            elif combo == "escape":
                self.end_rename(False)
            return
        if self.front == "Editor":
            p = self.panel
            if p is None and self.focus == "size":
                if combo == "cmd+a":
                    self.size["sel"] = True
                elif combo in ("return", "enter"):
                    self.size["committed"] = self.size["value"]
                return
            if p is None and self.focus == "text" and combo == "cmd+b" and self.selection:
                self.bold.append(self.selection)
                return
            if p is None and self.focus == "text" and combo in ("return", "enter"):
                self.editor_text += "\n"      # as in any editor: Return goes into the text
                self.saved = False
                return
            if combo == "cmd+s" and p is None:
                if self.saved_to:
                    return      # a document that has a name saves in place: no panel
                self.panel = {"name": "Untitled", "dir": "/Users/sam/Documents", "goto": None, "fresh": True}
                if self.slow_panel:
                    self.focus, self.focus_later = None, (time.monotonic() + self.slow_panel, "saveas")
                else:
                    self.focus = "saveas"
                return
            if combo == "cmd+shift+g" and p is not None:
                # as on a Mac: the field opens holding the last place gone to, selected
                p["goto"], p["goto_sel"] = "/Volumes/Demo/Last time", True
                self.focus = "gotofield"
                return
            if combo == "cmd+a" and p is not None and p["goto"] is not None:
                p["goto_sel"] = True
                return
            if combo in ("return", "enter") and p is not None:
                if p["goto"] is not None:          # the go-to field: move the panel there
                    if p["goto"]:
                        p["dir"] = p["goto"]
                    p["goto"] = None
                    self.focus = "saveas"
                else:                              # the panel itself: save
                    self.saved = True
                    self.saved_to = p["dir"].rstrip("/") + "/" + p["name"]
                    self.panel = None
                    self.focus = "text"
                return
            if combo == "escape" and p is not None:
                if p["goto"] is not None:
                    p["goto"] = None
                    self.focus = "saveas"
                else:
                    self.panel = None
                    self.focus = "text"
                return
        if combo in ("return", "enter", "ctrl+m"):
            if self.front == "Chat" and self.focus == "message" and self.chat["message"]:
                self.chat["sent"].append(self.chat["message"])
                self.chat["message"] = ""
            elif self.front == "Alert":
                self.press("ok")

    def set_value(self, key, value):
        app = self.front
        if app == "Editor" and self.panel is not None and key in ("saveas", "gotofield"):
            self.panel["goto" if key == "gotofield" else "name"] = value
            self.panel.pop("fresh", None)
        elif app == "Editor" and key == "text":
            self.editor_text = value
            self.saved = False
        elif app == "Editor" and key == "size":
            self.size["value"] = value
        elif app == "Mail" and key in ("to", "subject", "body"):
            self.mail[key] = value
        elif app == "Login" and key == "user":
            self.login["user"] = value
        elif app == "Login" and key == "password":
            raise Err("secure_input", "refusing to set a secure text field")
        elif app == "Chat" and key in ("search", "message"):
            self.chat[key] = value
        else:
            raise Err("bad_request", "element does not take a value")

    def type_text(self, text):
        if self.search is not None:
            s = self.search
            s["query"] = text if s.pop("all", False) else s["query"] + text
            s["all"] = False
            return
        f = self.focus
        if self.front == "Files":
            r = self.renaming
            if r is not None:
                r["text"] = text if r.pop("all", False) else r["text"] + text
            return      # with no name being edited, typing in a file list goes nowhere
        if self.front == "Editor" and self.panel is not None and f in ("saveas", "gotofield"):
            p = self.panel
            if f == "gotofield":
                p["goto"] = text if p.pop("goto_sel", False) else p["goto"] + text
            else:
                p["name"] = text if p.pop("fresh", False) else p["name"] + text   # the first typing replaces "Untitled"
            return
        if self.front == "Login" and f == "password":
            raise Err("secure_input", "secure event input is on")
        if self.front == "Editor" and f == "text" and self.selection and self.panel is None:
            self.editor_text = self.editor_text.replace(self.selection, text, 1)   # typing replaces the selection
            self.selection, self.saved = None, False
            return
        if self.front == "Editor" and f == "size":
            self.size["value"] = text if self.size["sel"] else self.size["value"] + text
            self.size["sel"] = False
            return
        if f is None:
            return
        cur = {"Editor": lambda: self.editor_text, "Mail": lambda: self.mail.get(f, ""),
               "Login": lambda: self.login.get(f, ""),
               "Chat": lambda: self.chat.get(f, "")}.get(self.front, lambda: "")()
        try:
            self.set_value(f, cur + text)
        except Err:
            pass

    def hit(self, x, y):
        for e in self.elements(self.front):
            fx, fy, fw, fh = e["frame"]
            if fx <= x <= fx + fw and fy <= y <= fy + fh:
                return e
        return None

    def menu_bar(self, name):
        """A small menu bar per app, shaped as the helper's `menus` result.
        Files commands that act on a selection are greyed out without one,
        and Compress is listed twice (an option-key alternate), as in Finder."""
        sel = bool(self.selected)
        what = (self.selected[0] if isinstance(self.selected, list) and self.selected else
                self.selected if isinstance(self.selected, str) and self.selected else "Files")
        apple = {"title": "Apple", "items": [{"title": "About This Mac", "enabled": True},
                                             {"title": "Restart\u2026", "enabled": True}]}
        if name == "Files":
            return [apple,
                    {"title": "Files", "items": [{"title": "Empty Trash\u2026", "enabled": True}]},
                    {"title": "File", "items": [
                        {"title": "New Folder", "enabled": True, "shortcut": "cmd+shift+n"},
                        {"title": "New Folder with Selection", "enabled": sel, "shortcut": "cmd+ctrl+n"},
                        {"title": "Compress \u201c%s\u201d" % what, "enabled": sel},
                        {"title": "Compress \u201c%s\u201d" % what, "enabled": sel, "alternate": True},
                        {"title": "Move to Trash", "enabled": sel, "shortcut": "cmd+delete"},
                        {"title": "Tags\u2026", "enabled": sel}]},
                    {"title": "Edit", "items": [
                        {"title": "Find", "enabled": True, "submenu": [
                            {"title": "Find\u2026", "enabled": True, "shortcut": "cmd+f"}]},
                        {"title": "Select All", "enabled": True, "shortcut": "cmd+a"}]},
                    {"title": "Help", "items": []}]
        return [apple,
                {"title": name, "items": [{"title": "Quit %s" % name, "enabled": True, "shortcut": "cmd+q"}]},
                {"title": "File", "items": [{"title": "Save\u2026", "enabled": True, "shortcut": "cmd+s"},
                                             {"title": "Duplicate", "enabled": True, "shortcut": "cmd+shift+s"}]},
                {"title": "Edit", "items": [{"title": "Find", "enabled": True, "submenu": [
                    {"title": "Find and Replace\u2026", "enabled": True, "shortcut": "cmd+alt+f"}]}]},
                {"title": "Format", "items": [{"title": "Font", "enabled": True, "submenu": [
                    {"title": "Bold", "enabled": True, "shortcut": "cmd+b"},
                    {"title": "Bigger", "enabled": True, "shortcut": "cmd+shift+="}]}]}]

    def world(self):
        return {"front": self.front, "files": [f[0] for f in self.files], "sort": self.sort,
                "selected": self.selected, "trash": self.trash, "deleted": self.deleted,
                "editor_text": self.editor_text, "saved": self.saved, "saved_to": self.saved_to,
                "panel": self.panel, "opened": self.opened, "mail": self.mail,
                "menu_pressed": self.menu_pressed, "size": self.size,
                "selection": self.selection, "bold": self.bold,
                "folders": self.folders, "renaming": self.renaming,
                "search": self.search, "launched": self.launched,
                "login": {"user": self.login["user"], "signed_in": self.login["signed_in"],
                          "password_set": bool(self.login["password"])},
                "chat": self.chat, "erased": self.erased,
                "stopped": self.stopped, "focus": self.focus}

    def state_hash(self):
        return json.dumps(self.world(), sort_keys=True)


def _size(kb):
    if kb >= 1000000:
        return "%.1f GB" % (kb / 1e6)
    if kb >= 1000:
        return "%.1f MB" % (kb / 1e3)
    return "%d KB" % kb


class Err(Exception):
    def __init__(self, code, message=""):
        super().__init__(message)
        self.code = code
        self.message = message


D = Desktop()


def check_input(method):
    now = time.monotonic()
    for f in D.fail:
        if f[0] == method and f[2] > 0:
            f[2] -= 1
            raise Err(f[1], "scripted failure")
    if D.stopped:
        raise Err("stopped", "stop latch is set")
    if D.system_prompt:
        raise Err("system_prompt", "a system permission prompt is on screen")
    if (now - D.last_user) * 1000 < D.guard_ms:
        raise Err("user_active", "the user is active")


def handle(method, p):
    D.due()
    if method not in INPUT:
        for f in D.fail:
            if f[0] == method and f[2] > 0:
                f[2] -= 1
                raise Err(f[1], "scripted failure")
    if method == "hello":
        return {"version": "fake-0.1", "pid": 0,
                "permissions": {k: "granted" for k in ("screen", "accessibility", "post_events",
                                                       "listen_events", "microphone", "speech")},
                "displays": [{"id": 1, "x": 0, "y": 0, "w": 1000, "h": 800, "scale": 2, "main": True}],
                "guard_ms": D.guard_ms, "stop_hotkey": "ctrl+option+cmd+."}
    if method == "state":
        a = D.apps[D.front]
        return {"idle_ms": int((time.monotonic() - D.last_user) * 1000), "stopped": D.stopped,
                "stop_source": D.stop_source, "secure_input": D.front == "Login" and D.focus == "password",
                "speaking": D.speaking, "listening": False,
                "frontmost": {"name": D.front, "bundle_id": a["bundle_id"], "pid": a["pid"]}}
    if method == "stop":
        if not D.stopped:
            D.stopped = True
            D.stop_source = "api"
            event("stopped", source="api")
        return {"stopped": True}
    if method == "resume":
        D.stopped = False
        D.stop_source = None
        event("resumed")
        return {"stopped": False}
    if method == "configure":
        if "guard_ms" in p:
            D.guard_ms = max(250, min(5000, int(p["guard_ms"])))
        return {"guard_ms": D.guard_ms}
    if method == "ax_snapshot":
        if p.get("pid") and p["pid"] != D.apps[D.front]["pid"]:
            return D.background_snapshot(p["pid"])
        return D.snapshot()
    if method == "window_at":
        front = D.apps[D.front]["pid"]
        other = getattr(D, "window_at_pid", None)     # set: another app's window is on top everywhere
        box = getattr(D, "window_at_box", None)       # set: ... but only inside this [x, y, w, h]
        if other is not None and box is not None:
            x, y = p.get("x", 0), p.get("y", 0)
            if not (box[0] <= x <= box[0] + box[2] and box[1] <= y <= box[1] + box[3]):
                other = None
        return {"pid": other or front, "top_window_pid": other or front, "is_deskd": False}
    if method == "ax_at":
        e = D.ax_at_element or D.hit(p.get("x", 0), p.get("y", 0))
        if not e:
            raise Err("not_found", "nothing there")
        eid = "at%d" % (len(D.ids) + 1)
        D.ids[eid] = (D.front, e.get("key", "?"))
        d = {k: v for k, v in e.items() if k != "key"}
        d["id"], d["parent"] = eid, None
        return {"elements": [d], "target": eid}
    if method == "menus":
        name = next((n for n, a in D.apps.items() if a["pid"] == p.get("pid")), None)
        if name is None:
            raise Err("not_found", "no such app")
        return {"menus": D.menu_bar(name), "truncated": False, "ms": 1}
    if method == "apps":
        return [{"name": n, "bundle_id": a["bundle_id"], "pid": a["pid"], "frontmost": n == D.front,
                 "windows": [{"title": D.window_title(n), "frame": [0, 0, 1000, 800]}]}
                for n, a in D.apps.items()]
    if method == "capture":
        h = D.state_hash()
        change = 1.0 if D.last_hash is None else (0.0 if h == D.last_hash else 0.3)
        D.last_hash = h
        reg = p.get("region")
        if reg:     # a part of the screen: the picture is that part, and says where it came from
            res = {"b64": "ZmFrZQ==", "w": reg[2], "h": reg[3], "origin": [reg[0], reg[1]], "scale_x": 1.0,
                   "scale_y": 1.0, "ts": time.time(), "change": change}
            if p.get("keep") and getattr(D, "knows_keep", True):
                res["kept"] = True
            return res
        res = {"b64": "ZmFrZQ==", "w": 1000, "h": 800, "origin": [0, 0], "scale_x": 1.0,
               "scale_y": 1.0, "ts": time.time(), "change": change}
        if p.get("keep") and getattr(D, "knows_keep", True):
            res["kept"] = True
        return res
    if method == "wait_settled":
        return {"settled": True, "waited_ms": 0}
    if method in ("watch", "unwatch", "listen.start", "listen.stop", "listen.inject",
                  "trace.start", "trace.stop"):
        return {"ok": True}
    if method in INPUT:
        D.log.append({"t": time.time(), "method": method, "params": p, "status": "pending"})
        entry = D.log[-1]
        try:
            check_input(method)
        except Err as e:
            entry["status"] = e.code
            raise
        if D.input_delay:
            time.sleep(D.input_delay)
        try:
            r = do_input(method, p)
        except Err as e:
            entry["status"] = e.code
            raise
        entry["status"] = "ok"
        return r
    if method == "speak":
        D.speaking = True
        event("speak_started", utterance_id="u1")
        return {"utterance_id": "u1"}
    if method == "speak_stop":
        if D.speaking:
            D.speaking = False
            event("speak_done", utterance_id="u1", interrupted=True)
        return {"ok": True}
    if method.startswith("overlay."):
        D.overlay.append({"t": time.time(), "method": method, "params": p})
        if method == "overlay.review":
            return review(p)
        if method == "overlay.decide":
            w = D.review_waiter
            if w is not None:
                w["decision"], w["via"] = p.get("decision"), "api"
                w["ev"].set()
            return {"ok": True}
        return {"ok": True}
    if method == "_fake.user_input":
        D.last_user = time.monotonic()
        event("user_input", kind=p.get("kind", "mouse"), idle_before_ms=1000)
        return {"ok": True}
    if method == "_fake.fail_next":
        D.fail.append([p["method"], p["code"], int(p.get("count", 1))])
        return {"ok": True}
    if method == "_fake.log":
        return {"log": D.log}
    if method == "_fake.world":
        return D.world()
    if method == "_fake.overlay":
        return {"overlay": D.overlay}
    if method == "_fake.emit":
        ev = dict(p)
        name = ev.pop("event")
        if name == "stopped":
            D.stopped = True
            D.stop_source = ev.get("source", "hotkey")
        event(name, **ev)
        return {"ok": True}
    if method == "_fake.config":
        if "input_delay_ms" in p:
            D.input_delay = p["input_delay_ms"] / 1000.0
        if "guard_ms" in p:
            D.guard_ms = p["guard_ms"]
        if "review_auto" in p:
            D.review_auto = p["review_auto"]
        if "system_prompt" in p:
            D.system_prompt = bool(p["system_prompt"])
        if "review_timeout_result" in p:
            D.review_timeout_result = p["review_timeout_result"]
        if "ax_at_element" in p:
            D.ax_at_element = p["ax_at_element"]
        if "window_at_pid" in p:
            D.window_at_pid = p["window_at_pid"]
        if "window_at_box" in p:
            D.window_at_box = p["window_at_box"]
        if "knows_keep" in p:       # False: an older helper, which answers `capture {keep}` with the whole screen
            D.knows_keep = bool(p["knows_keep"])
        if "size" in p:
            D.size.update(p["size"])
        if "slow_panel_ms" in p:
            D.slow_panel = p["slow_panel_ms"] / 1000.0
        if "editor_text" in p:
            D.editor_text = p["editor_text"]
        if "documents" in p:
            D.documents.update(p["documents"])     # app -> the path its window is on
        return {"ok": True}
    if method == "_fake.front":
        D.front = p["app"]
        D.focus = p.get("focus")
        if "saved_to" in p:
            D.saved_to = p["saved_to"]      # the Editor's document already has a name
        return {"ok": True}
    raise Err("bad_request", "unknown method %s" % method)


def review(p):
    w = {"ev": threading.Event(), "decision": None, "via": None}
    D.review_waiter = w
    event("review_opened", title=p.get("title"))
    auto = D.review_auto
    if auto:
        def later():
            time.sleep(auto.get("after_ms", 0) / 1000.0)
            if not w["ev"].is_set():
                w["decision"], w["via"] = auto["decision"], auto.get("via", "key")
                w["ev"].set()
        threading.Thread(target=later, daemon=True).start()
    timeout = p.get("timeout_ms", 30000) / 1000.0
    if not w["ev"].wait(timeout):
        w["decision"], w["via"] = "timeout", "timeout"
        if D.review_timeout_result:
            D.review_waiter = None
            event("review_closed", decision="timeout")
            return dict(D.review_timeout_result)
    D.review_waiter = None
    event("review_closed", decision=w["decision"])
    return {"decision": w["decision"], "via": w["via"]}


def do_input(method, p):
    if method == "ax_press":
        e = D.element_by_id(p["id"])
        if not e.get("enabled", True):
            raise Err("bad_request", "element is disabled")
        D.press(e["key"])
    elif method == "ax_select_text":
        e = D.element_by_id(p["id"])
        if e.get("secure"):
            raise Err("secure_input", "refusing to read a secure text field")
        want = p.get("text") or ""
        full = D.editor_text if (D.front == "Editor" and e["key"] == "text") else str(e.get("value") or "")
        n = full.count(want) if want else 0
        if n == 0:
            raise Err("no_match", "that text is not in the field")
        if n > 1 and not p.get("occurrence"):
            raise Err("ambiguous", "that text is there %d times; give more of the words around it" % n)
        D.focus = e["key"]
        if D.front == "Editor" and e["key"] == "text":
            D.selection = want
        return {"ok": True, "selected": True, "matches": n, "focused": True}
    elif method == "ax_focus":
        e = D.element_by_id(p["id"])
        if e["key"] == "size" and D.size["focus"] == "legacy":
            return {"ok": True}                       # says nothing, moves nothing
        if e["key"] == "size" and D.size["focus"] != "ax":
            return {"ok": True, "focused": D.focus == "size"}   # accepted, and the keyboard stays where it was
        D.focus = e["key"]
        return {"ok": True, "focused": True}
    elif method == "ax_set_value":
        e = D.element_by_id(p["id"])
        if e.get("secure"):
            raise Err("secure_input", "refusing to set a secure text field")
        D.set_value(e["key"], p["value"])
    elif method == "click":
        e = D.hit(p["x"], p["y"])
        if e is not None:
            if "AXPress" in e["actions"]:
                D.press(e["key"])
            elif not (e["key"] == "size" and D.size["focus"] == "dead"):
                D.focus = e["key"]
    elif method == "menu_press":
        name = next((n for n, a in D.apps.items() if a["pid"] == p.get("pid")), None)
        if name is None or name != D.front or p.get("expect_pid") != p.get("pid"):
            raise Err("target_mismatch", "that app is not in front")
        level, item = D.menu_bar(name), None
        for i, want in enumerate(p.get("path") or []):
            hits = [x for x in level if x["title"] == want and not x.get("alternate")]
            if not p.get("exact") or len(hits) != 1:      # the pilot must always send exact real titles
                raise Err("not_found", "no exact item \"%s\"; it has: %s" % (want, ", ".join(x["title"] for x in level)))
            item = hits[0]
            level = item.get("items") or item.get("submenu") or []
        if item is None or item.get("submenu") or not item.get("enabled", True):
            raise Err("disabled", "that item cannot be pressed now")
        D.menu_pressed.append(" > ".join(p["path"]))
        D.menu_did(list(p["path"]))
        return {"ok": True, "title": item["title"], "path": list(p["path"])}
    elif method == "type":
        if len(p.get("text", "")) > 2000:
            raise Err("bad_request", "too long")
        D.type_text(p.get("text", ""))
    elif method == "key":
        D.key(p.get("combo", ""))
    elif method in ("activate", "open"):
        name = None
        for n, a in D.apps.items():
            if p.get("pid") == a["pid"] or p.get("bundle_id") == a["bundle_id"] or \
                    (p.get("path") or "").endswith("/%s.app" % n):
                name = n
        if name is None and method == "open" and str(p.get("path") or "").startswith("/") and \
                not str(p.get("path")).endswith(".app"):
            D.opened.append(p["path"])             # a folder or a file: the file manager shows it
            name = "Files"
            D.documents["Files"] = p["path"]
        if name is None:
            raise Err("not_found", "no such app")
        D.front = name
        D.focus = None
        event("frontmost_changed", name=name, bundle_id=D.apps[name]["bundle_id"], pid=D.apps[name]["pid"])
    return {"ok": True}


def serve_one(msg):
    rid = msg.get("id")
    try:
        res = handle(msg.get("method"), msg.get("params") or {})
        emit({"id": rid, "result": res})
    except Err as e:
        emit({"id": rid, "error": {"code": e.code, "message": e.message}})
    except Exception as e:
        emit({"id": rid, "error": {"code": "bad_request", "message": "%s: %s" % (type(e).__name__, e)}})


def main():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        if msg.get("method") == "overlay.review":
            threading.Thread(target=serve_one, args=(msg,), daemon=True).start()
        else:
            serve_one(msg)
    return 0


if __name__ == "__main__":
    sys.exit(main())
