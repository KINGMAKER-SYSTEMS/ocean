"""Deterministic risk gate.

Every action is classified before it runs from the action kind, the target's
role and label, the app and window, the keys involved and the text to be typed.
The planner's own `risk` can raise the tier, never lower it. Some actions are
refused outright: typing into a secure field and answering a system permission
prompt."""

import re
from typing import List, Optional, Tuple

from .observe import Candidate, Observation, short_role

ORDER = {"low": 0, "medium": 1, "high": 2}


def _rx(words):
    return re.compile(r"(?<![a-z])(?:" + "|".join(words) + r")(?![a-z])", re.I)


HIGH_LABEL = [
    ("sends or posts to other people", _rx([
        r"send", r"send now", r"send message", r"post", r"publish", r"tweet", r"submit",
        r"share", r"reply all", r"forward", r"comment", r"broadcast", r"invite"])),
    ("deletes permanently", _rx([
        r"delete", r"delete permanently", r"permanently delete", r"delete forever",
        r"delete immediately", r"empty trash", r"empty bin", r"empty", r"erase", r"wipe",
        r"destroy", r"remove permanently", r"shred"])),
    ("pays, buys, orders or transfers", _rx([
        r"pay", r"pay now", r"buy", r"buy now", r"purchase", r"(?<!sort )order", r"place order",
        r"order now", r"checkout", r"check out", r"transfer", r"donate", r"subscribe",
        r"confirm payment", r"book now", r"rent now", r"place bid"])),
    ("grants a permission", _rx([
        r"allow", r"always allow", r"grant", r"authori[sz]e", r"trust", r"approve",
        r"give access", r"enable access", r"accept"])),
    ("installs, erases or formats", _rx([
        r"install", r"uninstall", r"format", r"reformat", r"partition", r"factory reset",
        r"reset all", r"restore from backup", r"update now", r"upgrade now"])),
    ("touches credentials", _rx([
        r"sign in", r"log in", r"login", r"sign up", r"create account", r"save password",
        r"change password", r"reset password", r"2fa", r"verify"])),
]
MEDIUM_LABEL = [
    ("moves to trash", _rx([r"move to trash", r"move to bin", r"trash", r"bin", r"remove", r"archive"])),
    ("overwrites or replaces", _rx([r"replace", r"replace all", r"overwrite", r"save over", r"keep both"])),
    ("discards changes", _rx([r"don'?t save", r"do not save", r"discard", r"discard changes",
                              r"revert", r"delete draft", r"close without saving"])),
    ("quits or signs out", _rx([r"quit", r"force quit", r"sign out", r"log out", r"logout",
                                r"restart", r"shut down", r"turn off"])),
    ("submits or confirms", _rx([r"confirm", r"apply"])),
]
CRED_FIELD = _rx([r"password", r"passcode", r"passphrase", r"pin", r"token", r"secret",
                  r"api key", r"apikey", r"private key", r"credit card", r"card number",
                  r"cvv", r"cvc", r"security code", r"ssn", r"social security",
                  r"routing number", r"account number", r"iban", r"one-time code",
                  r"verification code", r"otp", r"2fa code", r"seed phrase", r"recovery phrase"])
SECRET_TEXT = re.compile(
    r"(sk-[A-Za-z0-9_\-]{16,}|ghp_[A-Za-z0-9]{20,}|gho_[A-Za-z0-9]{20,}|xox[abp]-[A-Za-z0-9\-]{10,}|"
    r"AKIA[0-9A-Z]{16}|-----BEGIN [A-Z ]*PRIVATE KEY-----|\b(?:\d[ -]?){15,16}\b)")
MESSAGE_FIELD = _rx([r"message", r"imessage", r"reply", r"comment", r"chat", r"compose",
                     r"write a message", r"send a message", r"post", r"tweet", r"what's happening",
                     r"what is happening", r"status update"])
TERMINAL_HINTS = ("terminal", "iterm", "warp", "ghostty", "kitty", "alacritty", "wezterm",
                  "hyper", "console", "shell", "tabby", "rio")
SETTINGS_HINT = _rx([r"settings", r"preferences", r"system settings", r"system preferences",
                     r"options", r"privacy", r"security"])
SETTING_ROLES = frozenset(["AXCheckBox", "AXSwitch", "AXToggle", "AXPopUpButton", "AXRadioButton",
                           "AXSlider", "AXMenuItem", "AXSegmentedControl"])
PERMISSION_APPS = ("securityagent", "universalaccessauthwarn", "coreservicesuiagent",
                   "com.apple.tcc", "tccd", "authorizationhost", "systemuiserver.permission")
PERMISSION_TEXT = re.compile(
    r"(would like to (access|control|record|receive|use|find|connect)|wants to (access|use|make changes|"
    r"control)|is trying to|to allow this|enter your password to allow|grant access|"
    r"accessibility access|screen recording|full disk access|allow .* to (access|control|record))", re.I)
EDITED_WINDOW = re.compile(r"(edited|unsaved|modified|\u2022|\*$)", re.I)
INSTALLER_EXT = re.compile(r"\.(pkg|mpkg|dmg|app|command|sh|tool)(\?|$)", re.I)


class Verdict(object):
    __slots__ = ("tier", "reasons", "refuse")

    def __init__(self, tier="low", reasons=None, refuse=None):
        self.tier = tier
        self.reasons = reasons or []   # type: List[str]
        self.refuse = refuse           # type: Optional[str]

    def raise_to(self, tier: str, reason: str):
        if ORDER[tier] > ORDER[self.tier]:
            self.tier = tier
        if reason and reason not in self.reasons:
            self.reasons.append(reason)

    def __repr__(self):
        return "Verdict(%s, %s, refuse=%s)" % (self.tier, self.reasons, self.refuse)


def is_terminal(ob: Optional[Observation]) -> bool:
    if ob is None:
        return False
    s = ("%s %s" % (ob.app.get("name") or "", ob.app.get("bundle_id") or "")).lower()
    return any(h in s for h in TERMINAL_HINTS)


def is_permission_prompt(ob: Optional[Observation]) -> bool:
    if ob is None:
        return False
    s = ("%s %s" % (ob.app.get("name") or "", ob.app.get("bundle_id") or "")).lower()
    if any(h in s for h in PERMISSION_APPS):
        return True
    texts = [ob.window.get("title") or ""]
    texts += [c.label for c in ob.candidates[:60] if c.label]
    texts += [c.value for c in ob.candidates[:60] if c.value]
    return bool(PERMISSION_TEXT.search(" \n ".join(texts)))


def _labels(c: Optional[Candidate]) -> str:
    if c is None:
        return ""
    return " ".join(x for x in (c.label, c.value if c.role not in ("AXTextField", "AXTextArea") else "") if x)


def classify(a, cand: Optional[Candidate], ob: Optional[Observation]) -> Verdict:
    """`a` is an actions.Action; `cand` the grounded element (or None)."""
    v = Verdict()
    do = a.do
    focused = ob.focused() if ob is not None else None
    if do in ("done", "ask", "wait"):
        return _model_raise(v, a)

    # never answer a system permission prompt
    if do not in ("open", "activate", "wait", "scroll") and is_permission_prompt(ob):
        v.refuse = "a system permission prompt is on screen; only you can answer it"
        v.raise_to("high", "system permission prompt")
        return v

    if do in ("press", "click", "double_click", "right_click"):
        lab = _labels(cand)
        if lab and do != "right_click":
            for reason, rx in HIGH_LABEL:
                if rx.search(lab):
                    v.raise_to("high", reason)
            if v.tier != "high":
                for reason, rx in MEDIUM_LABEL:
                    if rx.search(lab):
                        v.raise_to("medium", reason)
        if cand is not None and cand.role in SETTING_ROLES and ob is not None and SETTINGS_HINT.search(
                "%s %s" % (ob.app.get("name") or "", ob.window.get("title") or "")):
            v.raise_to("medium", "changes a setting")
        if cand is not None and re.search(r"close", cand.label or "", re.I) and ob is not None \
                and EDITED_WINDOW.search(ob.window.get("title") or ""):
            v.raise_to("medium", "closes a window with unsaved changes")

    elif do == "type":
        field = cand or focused
        if field is not None and field.secure:
            v.refuse = "that is a secure (password) field; I never type into those"
            v.raise_to("high", "secure field")
            return v
        flab = _labels(field) if field is not None else ""
        text = a.text or ""
        if flab and CRED_FIELD.search(flab):
            v.raise_to("high", "touches credentials")
        if SECRET_TEXT.search(text):
            v.raise_to("high", "text looks like a credential")
        if "\n" in text or "\r" in text:
            if is_terminal(ob):
                v.raise_to("high", "runs a shell command")
            elif flab and MESSAGE_FIELD.search(flab):
                v.raise_to("high", "sends a message")
        if is_terminal(ob) and re.search(r"\b(sudo|rm|curl|dd|mkfs|diskutil|chmod|chown)\b", text):
            v.raise_to("medium", "shell command text")

    elif do == "key":
        combo = a.combo or ""
        parts = combo.split("+")
        key = parts[-1]
        mods = set(parts[:-1])
        if key in ("return", "enter"):
            if is_terminal(ob):
                v.raise_to("high", "runs a shell command")
            elif focused is not None and MESSAGE_FIELD.search(_labels(focused) or ""):
                v.raise_to("high", "sends a message")
            elif "cmd" in mods:
                v.raise_to("medium", "submits")
            elif focused is not None and focused.secure:
                v.raise_to("high", "touches credentials")
        if key == "delete" and "cmd" in mods:
            if "alt" in mods or "shift" in mods:
                v.raise_to("high", "deletes permanently")
            else:
                v.raise_to("medium", "moves to trash")
        if key == "forward_delete" and "cmd" in mods:
            v.raise_to("high", "deletes permanently")
        if "cmd" in mods and key == "q":
            v.raise_to("medium", "quits an app")
        if "cmd" in mods and key == "w" and ob is not None and EDITED_WINDOW.search(ob.window.get("title") or ""):
            v.raise_to("medium", "closes a window with unsaved changes")
        if "cmd" in mods and "shift" in mods and key == "q":
            v.raise_to("high", "logs out")

    elif do == "open":
        if INSTALLER_EXT.search(a.app or ""):
            v.raise_to("high", "installs or runs software")

    elif do == "drag":
        if cand is not None and re.search(r"trash|bin", _labels(cand), re.I):
            v.raise_to("medium", "moves to trash")
        if isinstance(a.to, int) and ob is not None and a.to in ob.by_idx:
            if re.search(r"trash|bin", _labels(ob.by_idx[a.to]), re.I):
                v.raise_to("medium", "moves to trash")

    return _model_raise(v, a)


def _model_raise(v: Verdict, a) -> Verdict:
    r = getattr(a, "risk", None)
    if r in ORDER and ORDER[r] > ORDER[v.tier]:
        v.raise_to(r, "planner marked it %s" % r)
    return v


def review_text(a, cand: Optional[Candidate], ob: Optional[Observation], v: Verdict) -> Tuple[str, str]:
    what = a.describe(ob)
    where = ""
    if ob is not None:
        where = " in %s" % (ob.app.get("name") or "the frontmost app")
    title = (a.summary or what)[:120]
    detail = "%s%s. Why this needs you: %s." % (what, where, ", ".join(v.reasons) or v.tier)
    if cand is not None and cand.role:
        detail += " Target: %s \"%s\"." % (short_role(cand.role), (cand.label or "")[:60])
    return title, detail[:400]
