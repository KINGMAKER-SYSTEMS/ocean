# Finding a command in any app (`pilot/discover.py`)

A person who does not know an app searches for the command. `discover.py` gives the pilot the same move without any app-specific recipe: the helper already lists an app's whole menu bar without opening a menu (`menus {pid}`, PROTOCOL.md), and this module turns that listing into a searchable index, ranks commands for free text the way a command palette does, and writes a short summary of what an unfamiliar app can do. The only word lists in it are verbs and menu names common to every Mac app. Python 3.9 standard library, pure apart from an optional cache directory the caller passes. It is not wired into the loop yet (see the proposal at the end).

## API

- `build_index(menus_result, app=None) -> Index`: flattens the helper's result (or its `menus` list) into `Command`s with the full path (`File > Export To > PDF…`), `enabled`, `shortcut` in the pilot's key syntax (`cmd+shift+e`; `combo` is the `risk.canon_combo` form), `mark` (checked), `content` and `also` (the shortcuts of option-key alternates). Separators are skipped. A disabled item with no shortcut and no submenu that appears more than once in a single list is a section header (window-tiling menus repeat `Quarters`) and is skipped. Alternates fold into the item before them that has the same title. The same title twice under one menu becomes one command: enabled if any copy is, extra shortcuts go into `also`. Items under Recent Items, Open Recent and Services, and the window list at the end of the Window menu (after Bring All to Front), are marked `content`. A shortcut with no modifier and one character (the helper reports Enter Full Screen's globe-key shortcut as a bare `f`) is dropped and kept as `raw_shortcut`, because pressing it would type the letter.
- `search(index, query, limit=8, min_score=30) -> [Hit]`: best first. A `Hit` has `command`, `score`, `why` (`title`, `prefix`, `phrase` or `words`) and the `menu`, `path`, `enabled` and `shortcut` of its command. `query` can be words (`make text bigger`), a title (`Export as PDF…`) or a path (`File > Export`).
- `render_hits(hits, max_chars=900) -> str`: one line per hit, ready for the planner, for example `File > Export To > PDF…  (cmd+shift+e)`, `Edit > Find > Find and Replace…  (cmd+alt+f)  [greyed out now]` or `Format > Word Count  [checked]`. If there are no hits it returns `No menu command matches.` A hit read from the cache says `[greyed out when last read]`.
- `shortcuts_for(index, words, limit=5)`: the best matches that have a shortcut. `command_for_shortcut(index, combo)` answers what a key combination does in this app.
- `describe_app(index, max_chars=600)`: `<App>: N menu commands in File, Edit, … Notable: File: …; View: …`. It leaves out the Apple, Help and Window menus, content, commands every Mac app has (Undo, Copy, Minimize, …) and the generic submenus (Writing Tools, AutoFill, …). Each menu then gets its next most distinctive command in turn (one with a shortcut first, then an enabled one, then a top-level one) until the budget runs out. A truncated listing says so.
- Cache: `cache_key(app, top_titles)` hashes the bundle id (else the name), `app["version"]` and the top-level menu titles. `get_index(menus_result, app, cache_dir)` builds the index and stores it. `cached_index(cache_dir, app, top_titles, max_age_s=7 days)` returns the stored index or None. `store_cached` and `load_cached` are the parts. Files are JSON (never pickle) and written atomically, with the directory at mode 0700 and the files at 0600. Least recently used files are evicted once there are more than 128 or they hold more than 16 MiB. A truncated listing is never cached. A directory inside the plugin's source tree is refused.

## Ranking

The query is folded the same way as titles: case, curly quotes, `…` and `...`, and `&` become `and`. It is then split into units. A phrase from the synonym table (`zoom in`, `select all`, `make text bigger`) is one unit, and every other word is its own unit. Stopwords (`the`, `a`, `my`, `app`, …) never count against a command. Leading verbs such as `open`, `go`, `use`, `click` and `make` are weak: they add 8 when they match and never count against a command (`open settings` finds `Settings…`).

Each strong unit scores against a command. A word or its stem in the title scores 1.0. The stemmer is light: `exporting`, `exported` and `exports` all become `export`, and `copies` becomes `copy`. A word that is a prefix of a title word scores 0.75. A synonym in the title scores 0.6. The unit's words in the parent menu path score 0.55, and a synonym in the parent path scores 0.35. One edit away from a title word of 5 or more letters (`footnoet`) scores 0.5.

A command is a candidate when at least one strong unit matches (half of them when there are three or more). If none matches, a weak verb that equals a title word is enough: `open a file` still finds `Open…`.

The score starts at `100 × (mean unit score)`, then:

- +40 when the folded title equals the query
- +15 when the title starts with the query, or +10 when it contains the query as a phrase
- +15 when the path in the query (`File > …`) matches the path
- +10 when every unit is in the title itself
- +20 × the share of the title's words that the query accounts for, so short exact titles beat long ones that merely contain the words
- −12 if greyed out, −25 for content, −12 for a title that reads like content (` - `, `://`, a domain, a path)
- −6 for the Apple menu, −2 for a submenu item
- +1.5 for having a shortcut

Ties keep menu-bar order. Hits under 30 are dropped. Greyed-out commands are returned and marked, never hidden. They are greyed only for the current selection and window, which can change.

The synonym groups are generic Mac verbs: save/export, close/shut (kept apart from quit/exit, so closing a window is never confused with quitting), find/search/look up, settings/preferences/options, zoom in/bigger/larger, zoom out/smaller, new/create/make/add, delete/remove/trash, duplicate/copy, open/launch, show/reveal, full screen/maximize, compress/zip, info/properties, reload/refresh, back/previous, forward/next, tag/label, rotate/turn and a few others. A synonym always scores below the command's own word.

## Measured on real listings

Thirteen apps were read from this Mac (2026-12-20): four from Apple and nine others. Their listings were read with the helper, and the contents stay off the repo. The numbers below are from `DISCOVER_DUMPS=<dir> /usr/bin/python3 -m unittest pilot.tests.test_discover` and a scratch script that runs the same tables per app.

| app | items listed | commands | with shortcut | content | listing ms | realistic top 1 | top 3 | own words top 1 | top 3 |
|---|---|---|---|---|---|---|---|---|---|
| A | 378 | 320 | 94 | 61 | 1942 | 34/34 | 34/34 | 849/855 | 855/855 |
| B | 289 | 248 | 80 | 47 | 122 | 29/30 | 30/30 | 641/645 | 645/645 |
| C | 278 | 247 | 105 | 46 | 1403 | 24/25 | 25/25 | 675/680 | 680/680 |
| D | 259 | 228 | 115 | 48 | 65 | 25/27 | 27/27 | 586/596 | 596/596 |
| E | 239 | 212 | 71 | 47 | 52 | 28/28 | 28/28 | 567/573 | 573/573 |
| F | 238 | 209 | 67 | 46 | 179 | 22/22 | 22/22 | 537/542 | 542/542 |
| G | 219 | 193 | 76 | 50 | 202 | 25/25 | 25/25 | 473/477 | 477/477 |
| H | 207 | 182 | 79 | 47 | 59 | 27/28 | 28/28 | 447/456 | 456/456 |
| I | 182 | 157 | 53 | 47 | 54 | 27/27 | 27/27 | 351/356 | 356/356 |
| J | 164 | 141 | 37 | 69 | 137 | 9/12 | 11/12 | 214/222 | 221/222 |
| K (truncated) | 159 | 134 | 37 | 46 | 2035 | 19/21 | 21/21 | 278/279 | 279/279 |
| L | 145 | 123 | 33 | 46 | 798 | 18/19 | 19/19 | 229/235 | 235/235 |
| M | 100 | 90 | 39 | 9 | 757 | 17/18 | 18/18 | 237/241 | 241/241 |
| all | | | | | | 304/316 (96%) | 315/316 (99.7%) | 6084/6157 (98.8%) | 6156/6157 |

"Realistic" is the generic table `REALISTIC` in the test file. It has 39 everyday requests such as `open settings`, `exit the app`, `make text smaller`, `select everything`, `go fullscreen`, `show sidebar` and `open a file`. Each one is asked only of the apps that have a matching command. "Own words" asks for each command in four ways: by its exact title, by its title words in lower case, with its first word as a gerund (`exporting pdf`) and with the menu name in front (`file new folder`). That is the easy case. The realistic table is the better signal, and both are small.

Timing on this Mac with `/usr/bin/python3`: building an index took a median of 3.8 ms (7.6 ms at most), loading one from the cache 2.6 ms (4.5 ms at most), and a search a median of 0.9 to 1.4 ms over about 6,500 queries. The worst single search was 24 ms, a one-off outlier. On a synthetic index of 1,752 commands the median search was 10 ms (14 ms at worst); the test allows 20 ms. `describe_app` produced 409 to 592 characters within a 600 limit.

Misses that remain: `open a file` in an app whose only match is `Open…` puts `Open Workspace from File…` and `New Text File` above it, because those contain the word "file". Asking with the menu name in front (`file open`) misses there for the same reason. `search` in browsers ranks history entries (page titles listed in the History menu) close to Find. A command's own Find item still makes the top 3.

What the data showed:

- Listings are slow in some apps: 0.75 to 2 s for five of the thirteen. One listing was truncated at the 2 s cap after only 4 menus, so whole menus were missing. That is the case for the cache.
- About 20% of each index is content rather than commands: the system-wide Recent Items (about 45 entries in every app), Open Recent, Services and the window list. Most duplicate titles come from Recent Items, which repeats its "Show … in Finder" entries.
- Only 25 to 45% of commands have a shortcut. Every app has one Enter Full Screen whose shortcut comes through as a bare `f`, because the globe/fn modifier is lost.
- Dynamic titles carry the current selection or the account (a `Compress "<file>"` item, a `Log Out <name>…` item). The menu matcher handles them by prefix. The cache stores them as read, outside the repo.
- Option-key alternates are rare: 0 to 3 per app.
- Everything is greyed out when an app has no window in front, so "greyed out" is a statement about now and nothing more.
- The helper gives no app version, so with what it sends today the cache key is the bundle id plus the top-level titles. With a 7-day age limit, an app update that keeps the same menus serves a stale index for up to a week. The loop never presses from the cache (see below), so the worst outcome is a stale suggestion.

## How the loop should use it (proposal, not wired)

1. **A planner command `find "words"`** returns hits and does nothing on screen: `find "export pdf"` → the top 5 from `render_hits`, put in the next observation as `Commands matching "export pdf": …`. The loop gets the index through `discover.cached_index(state_dir/discover, app, top_titles)`. The loop already reads the top titles once per app with `titles_only`. On a miss it calls `menus {pid, max_items: 2000, max_ms: 2000}` and then `discover.get_index(...)`. Cost: one cheap read plus a few milliseconds, or one full walk the first time an app is used. Add the command to `prompts.SYSTEM`: `find "words"   list menu commands matching the words (nothing is pressed)`. The `menu` command stays the only way to press. It resolves against a fresh listing, as now, so an index served from the cache never decides what is pressed.
2. **Automatic hints when `menu "…"` names nothing.** Where `loop.py` handles `menus.resolve(...)` returning `not_found` or `ambiguous`, add `discover.render_hits(discover.search(index, " ".join(path), 5))` to the note in place of, or as well as, the raw candidate titles. The planner then sees `Did you mean: File > Export To > PDF… (cmd+shift+e)` and not a list of everything in the File menu.
3. **The app summary the first time an app is in front.** When the frontmost bundle id changes to one not yet seen in this task, add `discover.describe_app(index, 600)` to that observation once, next to the existing `Menus: …` line, and not on later steps. It costs about 150 tokens per new app.

The lead's wiring also needs to:

- pass a cache dir under the pilot's state dir (never the repo);
- give `app` a `version` if the helper can add one (`CFBundleShortVersionString`) — optional;
- add tests in `test_loop.py` for the `find` command and the not-found hint against `fake_deskd`'s `menus`;
- keep `render_hits` output in the observation, never in the system prompt, so the prompt prefix cache survives.

## Verification

```sh
/usr/bin/python3 -m unittest pilot.tests.test_discover
DISCOVER_DUMPS=/path/to/dumps /usr/bin/python3 -m unittest pilot.tests.test_discover   # optional real-listing table
```

The fixtures in `test_discover.py` are invented apps. The real-listing class is skipped unless `DISCOVER_DUMPS` is set. It prints only counts.
