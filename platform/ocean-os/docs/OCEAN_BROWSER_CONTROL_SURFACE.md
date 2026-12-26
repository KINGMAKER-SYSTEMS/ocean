# Ocean Browser — Agent Control Surface Spec

> The complete taxonomy of browser-control mechanics available to an Ocean agent,
> mapped to **current status** (what works today over CDP) and **target** (what an
> embedded Ocean browser unlocks), organized into build phases.
>
> Companion to [`OCEAN_BROWSER_CONTROL_PLANE.md`](OCEAN_BROWSER_CONTROL_PLANE.md)
> (the phasing/permission model) and the client table in `ocean_core::clients`
> (the `[BRWSR]` flag). This doc is the **what**:
> every lever an agent can pull in a browser, and how much of each we have.

## TL;DR — the control delta

Today the agent controls **the page** (CDP on Chrome-for-Testing: ~near-total
perception + actuation inside whatever tab it's on). It does **not** control the
**browser shell** around the page (tabs, omnibox, profiles, downloads, settings)
— that stays Google's territory because we're a guest in Chrome-for-Testing.

| Layer | What it is | Today | Embedded target |
|---|---|---|---|
| 1 — Perception | see the page (DOM, a11y, net, screenshot) | ~90% | ~100% |
| 2 — Actuation | act on the page (click/type/scroll/JS) | ~95% | ~100% |
| 3 — Browser shell | tabs, omnibox, nav, downloads, settings | ~20% | ~100% |
| 4 — Identity & persistence | signed-in profile, cookies, sessions | ~10% | ~100% |
| 5 — Extensibility | extensions, content scripts, CDP depth, emulation | partial | deep |
| 6 — Agent-native primitives | tab-as-task, omnibox-as-intent, native cockpit | 0% | the differentiator |

**Engine internals (how Blink renders, JS engine guts, sandbox)** are out of scope
for *every* level including embedded — that's the only thing a Chromium **fork**
buys, and it's a perpetual multi-engineer C++ rebase tar-pit no agent task needs.
We embed Chromium (CEF / WebView2 / equivalent), we do **not** fork the engine.

---

## Layer 1 — Perception (what the agent can *see*)

| Mechanic | Today (CDP) | Notes / target |
|---|---|---|
| DOM read (tree, attrs, computed styles) | ✅ `browser_read_page` | full |
| **Accessibility tree** | ⚠️ underused | a11y roles/labels are often *better* than DOM for agents — surface it as a first-class read |
| Visible text extraction | ✅ | readable content stripped of chrome |
| Screenshots (viewport / full / element) | ✅ `browser_screenshot` | full |
| Visual coordinates (bounding boxes) | ✅ | enables click-by-pixel |
| Console stream | ✅ `browser_console` | logs/errors/warnings |
| Network observation (req/res/timing/payloads/ws) | ✅ `browser_network`, `browser_capture_network` | answers are kept as text; no websocket frames, no requests of workers |
| Page state (scroll/focus/form values/selection) | ✅ via JS | |
| Cookies / storage (local, session, IndexedDB) | ⚠️ via JS only | promote to a typed read |
| Media state (playing/time/audio) | ⚠️ via JS | useful for TikTok/video workflows |

**Status: ~90%.** Gaps: accessibility tree and structured storage/cookie reads.

### Element refs

A read marks each element it finds with `data-ocean-ref="<reading>-<frame>-<n>"`,
and that attribute selector is the element's `ref`. `<reading>` is random for
each read, `<frame>` is the number of the frame (0 is the page itself), and a new
read of the tab removes its older marks. So:

- a ref matches one element of one read, never a look-alike;
- after the page redraws the element, or is read again, the old ref matches
  nothing and the click answers "page changed since it was read";
- a selector that matches several elements clicks nothing and says how many.

A click by ref looks in the frame that the ref names, scrolls to the element,
waits until it stands still and clicks its middle, wherever the page has moved,
scaled or turned the frame. Any other selector is looked up in the page itself. Both
also look in open shadow roots. Closed shadow roots cannot be read.

### What a page read holds

A read collects the text and every interactive element of the page, of its open
shadow roots and of up to 200 frames, those of other sites too. It holds up to
2,000,000 characters and 10,000 elements. Elements on the screen come first; the
others have `on_screen: false`. The text of a frame follows that of the page,
under a line `[frame <n>: <address>]`. What is missing is said in the text: a
frame that could not be read is named there with the reason, and so are frames,
text and elements over the limits. Frames that the page does not show are only
counted. `frames` has the counts.

The browser keeps the last reading of each tab, and an answer is one part of it, sized to the
model's context window: up to 40 elements and 1,500 characters of text at 16K
tokens or less, 80 and 3,000 up to 64K, 120 and 6,000 above that. When there is
more, `truncated` gives the totals and `next` the place to go on.

- `from: <next>` goes on in the same reading. When the page has changed since, the
  answer still comes from that reading and has a `note` that says so. After a
  newer read of the tab, or in another browser, the place is refused.
- `find: <words>` returns only the elements and places in the text with these
  words, in any case and with any white space between them, each place with 120
  characters on either side. `matches` counts them all. It works with `from` too.

### Size of a picture

A screenshot is a JPEG at most 1280 pixels wide and never larger than its CSS
size. If it is still too big for a tool result it is taken again at 960 pixels
and lower quality; if that is too big as well, the tool says so. The result
states the image size, the page area it shows, and the factor that turns image
pixels into the CSS pixels a click uses.

## Layer 2 — Actuation (what the agent can *do* on a page)

| Mechanic | Today | Notes |
|---|---|---|
| Click (selector / a11y ref / pixel) | ✅ `browser_click` | |
| Type / keypress (keys, modifiers) | ✅ `browser_type`, `browser_key` | real keystrokes |
| Scroll (element / delta / into-view) | ✅ `browser_scroll` | |
| Form fill (inputs/selects/checkboxes/**file upload**) | ⚠️ partial | file-upload path needs hardening |
| Drag & drop | ❌ | add |
| Hover (triggers menus/tooltips clicks miss) | ❌ | add |
| JS injection (arbitrary script + return) | ✅ `browser_eval_js` | permission-gated |
| **Network interception** (block/modify/mock) | ❌ | big unlock — mock APIs, strip ads, inject during scrape |
| Dialog handling (alert/confirm/prompt/file/basic-auth) | ⚠️ | must be robust — dialogs block the CDP channel |
| Clipboard (read/write) | ❌ | add |
| Wait primitives (selector/nav/net-idle/condition) | ✅ `component_wait` family | |

**Status: ~95%.** Gaps: drag/drop, hover, clipboard, and **network interception**
(the highest-value missing actuation for scraping/automation).

### Action result delta

Click, type, key and scroll wait for the page to settle (three equal reads,
100 ms apart, of a fully loaded page; two seconds at most), then answer with the
action on the first line and what it changed below, one line for each:

- `url: <before> → <after>`
- `title: "<new title>"`
- `focused: <tag>#<name or id> (<input type>) value="<text>"`, or `focused: nothing`
- `clicked element is gone`
- `no change to the address, title or focus`, when there is none of the above
- `(page state unavailable)`, when the page could not be read; the action itself
  still counts as done

Each value is cut at 120 characters and the whole at 600. Text in password,
one-time-code and card fields never leaves the page: its value reads
`<8 chars, hidden>`. A page read leaves out password values too. The delta looks
at the page itself and its open shadow roots; of a focused frame it names only
the frame.

## Layer 3 — Browser shell (the biggest jump from embedding)

| Mechanic | Today | Embedded target |
|---|---|---|
| Tab lifecycle (open/close/switch/reorder/dupe/pin) | ⚠️ clumsy, single-target | ✅ own the tab model — multi-tab workspaces |
| Window management (new/split/arrange/fullscreen/size) | ❌ | ✅ |
| Navigation (back/forward/reload/stop) | ⚠️ partial | ✅ |
| **Omnibox / address bar** | ❌ (Google's chrome) | ✅ build it — URL *or* natural-language intent |
| History (read/search/navigate/clear) | ❌ | ✅ agent-readable |
| Bookmarks (read/create/organize) | ❌ | ✅ |
| **Downloads** (trigger/monitor/locate/route file) | ✅ `browser_downloads` gives the path of each file | ✅ native — file flows straight into agent context |
| New-tab page | ❌ | ✅ agent-controlled |
| Find-in-page | ⚠️ via JS | ✅ native |
| Zoom / reader / print-to-PDF | ❌ | ✅ |

**Status: ~20%.** This is where "automate someone else's browser" becomes "own the
browser." Highest-value target: **multi-tab**.

### Acting on a tab

`browser_navigate`, `browser_read_page`, `browser_screenshot`, `browser_click`,
`browser_type`, `browser_key`, `browser_scroll`, `browser_eval_js`,
`browser_console` and `browser_network` take an optional `tab`, an id from
`browser_list_tabs`, and act there while the active tab stays what it is. Without
`tab` they act on the active one. An id that is not open is refused, and so is a
ref that was read in another tab; the answer names the tab to pass. In the shared
browser, tools that ask for no permission also refuse a tab that Ocean has not
used; `OCEAN_CHROME.md` says why.

### Downloads

Downloads are on from the start of the browser. `browser_downloads` lists each
one with `name`, `url`, `state` (`in_progress`, `completed`, `canceled`,
`failed`), sizes and `path`. A `path` is always a file that is there; without one
`problem` says why. The call waits up to 30 seconds while something is running.
Of the downloads that have ended the last 50 are listed, and `dropped` counts the
older ones.

- A private browser puts complete files into the chat's folder,
  `<state dir>/browser-files/chat-<session>/`, never over another file. A chat
  keeps at most 500 MB there; a download that does not fit is refused. Files are
  deleted after seven days, at the next start of Ocean or of a private browser.
  Until a file is complete it lies in a directory that goes away with its
  browser, so nothing half-written stays.
- The shared browser belongs to a person too, so its files stay where that
  Chrome puts them, without a limit, and Ocean never deletes them.
- The files of a leased browser stay on its computer, and the list says so.

`browser_enable_downloads` with `dir` puts the files that complete from then on
into that folder instead; without `dir` it goes back. A folder that was chosen
this way has no limit.

### Requests and answers

`browser_capture_network` starts a capture of every tab and its frames, also of
tabs that open later. `browser_captured_requests` answers with:

- `dropped`: older requests that were let go. A capture keeps the last 200
  (`limit`, up to 1,000) and at most 20 MB of bodies.
- `started_after_load`: tabs that had a page before the capture and have not
  loaded another since, so what that page had requested is missing.
- `stopped: true` when the capture lost its connection; start it again.
- `requests`, one row for each and for every hop of a redirect: `request_id`,
  `tab`, `method`, `url`, `status`, `mime_type`, `bytes`, `state` (`loading`,
  `finished`, `failed` with `error`, also for what was still running when its page
  moved on, or its frame or tab was closed) and `body`: `kept`, `too_large` (over 1 MB),
  `not_text`, or `failed` when Chrome did not hand it out. A row that has a `status`
  and stays `loading` was answered, but its page has not read the answer to the end.
  The script of a worker stays `loading` too, without a `status`.

Bodies are fetched as soon as they are complete, so `browser_response_body` has
them after the page has moved on or the tab is closed. Request headers, request
bodies and cookies are never kept, and requests of Ocean's own pages are not
listed.

A capture ends when the chat that began it has not worked for five minutes
(`release_after_turn_secs`), also in the shared browser, which stays open.

## Layer 4 — Identity & persistence (makes multi-step workflows real)

| Mechanic | Today | Embedded target |
|---|---|---|
| Profiles (multiple, switchable — per client/campaign) | ❌ throwaway test profile | ✅ first-class |
| **Persistent login sessions** (agent acts signed-in as you) | ⚠️ fragile | ✅ durable identity |
| Cookie/auth jar surviving restarts | ⚠️ | ✅ |
| Saved credentials / autofill | ❌ (and **security-gated** — see safety rules) | ✅ but gated: never auto-enter financial/password creds |
| Per-site permissions (cam/mic/loc/notif/popups) | ❌ | ✅ |

**Status: ~10%.** **This layer is what turns "do one thing on one page" into "log in
and run a real workflow."** For the TikTok/campaign/creator use-cases, persistent
signed-in identity + per-campaign profiles is the single highest-leverage upgrade.

## Layer 5 — Extensibility & deep hooks

| Mechanic | Today | Notes |
|---|---|---|
| Extension management (install/configure/drive) | ⚠️ the cockpit ext auto-loads | broaden |
| Content scripts (persistent JS on every page) | ❌ | enables ambient page augmentation |
| Service-worker / background hooks | ❌ | |
| Custom protocol handlers (`ocean://`) | ❌ | agent-native deep links |
| DevTools protocol at full depth (perf/coverage/memory/emulation) | ⚠️ subset | expose more |
| Device emulation (mobile viewport/geo/timezone/UA) | ❌ | critical for mobile-first TikTok scraping |

**Status: partial.** Device emulation is the standout for social-platform work.

## Layer 6 — Agent-native primitives (0% today; impossible without our own browser)

This is not "more control %" — it's a different category. Only buildable when the
browser is **ours**.

- **A tab that IS an agent task** — a workspace the agent owns, not a page it visits.
- **Omnibox-as-intent** — natural language in the address bar dispatches to the agent.
- **Cockpit as real chrome** — docked natively, not a CSP-fighting extension guest.
- **Always-on browsing context** — "what am I looking at across all tabs" as
  structured state the agent always has, no probe round-trip.
- **Workflow record/replay** — capture a human browse, replay as an agent macro.
- **Provenance/audit** — every agent browser action logged + auditable (the security
  model wants this anyway).

---

## Build phases (proposed sequencing)

**Phase A — close the cheap Layer 1/2 gaps (no new browser needed).**
Still on CDP/Chrome-for-Testing. Add: accessibility-tree read, structured cookie/
storage read, network **interception**, drag/hover/clipboard, robust dialog + file-
upload handling, device emulation. Pure additive tools on the existing
`BrowserProvider`. Highest ROI per effort; unblocks better scraping today.

**Phase B — the embedded shell decision + spike.**
Pick the base: **CEF** (Chromium Embedded Framework — most control, C++/Rust bindings),
WebView2 (Windows-lean), or a Tauri/WRY shell (lightest, less deep). Spike: an Ocean
window that hosts a real Chromium view + the cockpit as native chrome + ocean-os
driving it. Decision criteria: how deep into Layer 3/4 each base actually reaches.

**Phase C — Layer 3 (browser shell control).**
Multi-tab lifecycle + window management + native navigation/omnibox + **downloads**.
This is the "own the browser" jump. Map each mechanic to an agent tool + a
`ClientContext.browser` field so the agent always knows the live shell state.

**Phase D — Layer 4 (identity & persistence).**
Per-campaign/per-client profiles, durable signed-in sessions, per-site permissions.
Security-gated per the action rules (never auto-enter financial/password creds; each
new capability is an explicit user-visible escalation).

**Phase E — Layer 6 (agent-native primitives).**
Tab-as-task, omnibox-as-intent, native cockpit, always-on context, record/replay,
audit trail. The differentiator — a browser whose primitives are built for an agent.

---

## What we are NOT doing

- **Not forking Chromium's engine.** Embedding (CEF/WebView2/WRY) gives ~98% of
  total browser control without owning Blink/V8 source. The ~2% a fork adds (engine
  internals) costs a perpetual C++ rebase team and unblocks no real agent task.
- **Not bypassing the runtime.** Every browser capability registers as a
  `CapabilityProvider` tool (like today's `BrowserProvider`), permission-gated; the
  agent loop stays the single authority.

## Where this plugs into the code

- `crates/ocean-browser/` — the chromiumoxide/CDP driver (Layers 1–2 today).
- `crates/ocean-runtime/src/tools/browser/` — agent-facing tools
  (`nav`/`input`/`inspect`/`perceive`) registered via `BrowserProvider`.
- `ocean_core::clients` — the `[BRWSR]` flag of `surface-extension`; the browser
  host is represented by the browser capability
  profile rather than a desktop-client alias.
- `ClientContext.browser` (planned, per control-plane doc) — the live shell state
  (active tab URL/title/selection, tab list) the agent reads each turn.

## Current status snapshot (2026-06)

- Layers 1–2: live and strong on CDP. Layer 3–4: minimal (guest in Chrome-for-Testing).
- Active in-tree work (uncommitted): browser tool changes (`ocean-browser`,
  `tools/browser/*`), MCP (`ocean-mcp` — the cloud multi-agent/memory hub direction),
  ACP (`ocean-acp`), and a new `POST /v1/agent/sessions` create endpoint. These are
  Phase-A-adjacent + infrastructure; commit in logical groups (browser / mcp / acp /
  session-create), keeping main's shipped #32 surface-awareness intact.
- Direction chosen: **embedded Ocean browser, not an engine fork.**
