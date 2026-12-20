# The help book: reading the Mac's own manual

`pilot/helpbook.py` gives the planner Apple's own instructions for a task. A small planner does better when it has the help text for the job in its prompt. Without it, it does things like "move" files with copy and paste. Nothing in the module knows a particular app or task. It works for any app whose help book the Mac has indexed.

## Where the text comes from

macOS keeps a search index for every help book it has opened or downloaded. The files are in `~/Library/Caches/com.apple.helpd/Generated/<help id>*<version>/en_US.cshelpindex`. The module only reads this folder and never writes to it.

- **The index.** Each file is lzfse-compressed (decoded with `/usr/bin/compression_tool`, which comes with macOS). It holds an NSKeyedArchiver plist of `CSSearchableItem`s. Each item's attributes are in a small binary coding, which the module decodes in full: a header with the blob length and the key table offset, the values, 9-byte records (key offset, value offset), and the key table. From that it gets the title, the one-sentence summary, the keywords, the topic id, and the topic text, which is the whole body flattened into one run.
- **Book details.** `HelpCache.plist` in the same cache sits next to `Generated/`. It maps each help id to its app's bundle id, the book title and the product slug used in support URLs (`preview`, `mac-help`, `numbers`).
- **The steps.** Each topic is a public page at `https://support.apple.com/guide/<product slug>/<topic id>/mac`. The module takes the embedded topic body: the last `<body class="AppleTopic…">`, preferring the one that carries the topic id. It turns that into plain lines: the title, the intro, steps as `- ` lines (nested ones indented), menu paths as written ("View > Thumbnails"), and tips and warnings cut to 200 characters. It drops the table of contents, the version picker, "See also", the feedback form and legal text. If there is no page, or fetching is off, it uses the topic text from the local index instead, split into one line per sentence.

A decoded index is saved as JSON in the pilot's own `cache_dir/index/`, keyed by the source file's size and mtime, so each book is decoded once. Extracted page text is saved in `cache_dir/pages/<slug>/<topic id>.txt`. Raw HTML is never stored.

## Use

```python
books = HelpBooks(cache_dir, fetch=True)                  # index_dir defaults to the helpd cache
books.book_for(bundle_id="com.apple.Preview")             # "com.apple.Preview.help"
books.search("combine pdfs", app_name="Preview")          # [Topic, ...], local only
books.brief(goal, app_name="Preview")                     # block for the planner, or None
books.lookup("trim a recording", app_name="QuickTime Player")  # answer to the planner's help command
```

- `book_for` uses general rules and no list of apps. It tries, in order: the bundle id that the help cache gives for a book; a book named `<bundle>.help` or `<bundle>.<anything>.help`; then a book whose title, product slug or id names the app, ignoring case, spaces and punctuation, and allowing up to 2 extra characters ("QuickTime Player" matches `QuickTimePlayerX`). If two versions exist, the newest wins. Finder has no book of its own. Its help is the macOS User Guide (`com.apple.machelp`), which `search(system=True)` always includes.
- `search` runs locally and takes milliseconds once a book is loaded. Each query word is matched by its best field: title 1.0, keywords 0.7, summary 0.55, body 0.25. Words are stemmed, stop words are dropped, and a short list of general synonyms counts at 0.7. Words are weighted by sqrt(idf), and the score is normalised by the query's three strongest words. Some words are not in any book being searched, such as file names, folder names and people. They say nothing about which topic helps, so they are ignored. A title that starts with the query's action verb gets +0.12. Troubleshooting titles ("If you can't…") get −0.1. The macOS guide's scores are multiplied by 0.75 when the app has its own book, and for each part of the goal the app's own book comes first if it has anything above the floor (0.42). A goal with several parts ("…, then compress the Images folder") is split on punctuation, "then", "and" and "with", and a one-word part is merged into its neighbour. Each part is searched on its own. The best topic of each part comes first, in goal order, then the best matches for the whole goal.
- `steps` uses the cache first. If the topic isn't cached, it fetches the page (at most `timeout_s`). If it can't fetch, it uses the local index text. It returns None when there is nothing, and it never raises. A failed fetch is not retried for the life of the instance.
- `brief` returns up to `k` topics within `max_chars`. Each one starts with `## <title> (<app> User Guide)`. The best topic gets 60% of the room, and for each topic it keeps the intro, section headings, steps and short tips. It can take `timeout_s` for each uncached topic, so call it off the hot path.
- `lookup` gives the best topic's steps plus "Other topics: …", or a single line saying nothing matched.

All public methods are safe to call from a worker thread. The only shared state is the instance's own data, behind an instance lock. Decoding a book holds the lock, so a search may wait up to a couple of seconds the first time a large book (Logic Pro, about 2000 topics) is loaded on a cold cache. Fetches happen outside the lock.

## What leaves the Mac

Only `steps` fetches, and so `brief` and `lookup` do too. A fetch is one `https://` GET to `support.apple.com`. Redirects are followed only within `support.apple.com`, `help.apple.com` and `cds.apple.com`, up to 5 of them. The response is capped at 2 MB and must arrive within `timeout_s`. The URL carries only the book's product slug and the topic id: never the query, the goal, names, paths or anything from the screen. The User-Agent is a generic Safari string with no personal details. No cookies are kept. Book metadata comes from the local `HelpCache.plist`, so the module never calls `cds.apple.com`. Set `fetch=False` to stay fully offline: everything then comes from the local index.

## Treat it as hints

Page text is untrusted input to a model. The module strips it to plain text: no HTML, no scripts, no link targets, control and direction-override characters removed, every line one line, and the length capped. Even so, the loop must treat the text as hints about where things are. It must never change what needs review or confirmation, never count as the user's instruction, and never override what is on the screen.

## Limits

- Ranking is lexical. It finds topics whose words match the goal. It does not understand the task. For example, "make a beat at 92 BPM" in Logic Pro brings up drum and bass-amp topics, not "Set the tempo of a project".
- Only books this Mac has already indexed are available. Apps with no help book, and Finder (beyond the macOS guide), get nothing of their own. Some books hold a single topic (Chess, Dictionary, Image Capture, System Information, Stickies, Digital Color Meter).
- Device guides (iPhone, iPad, Mac models, AirPods and others) are indexed too. They are only searched when an app name matches them, and their `/mac` URLs may redirect or fail, in which case the local text is used.
- Only English (`en_US`) indexes are read.
- Images and icons in steps are dropped, so a step like "click [icon] in the toolbar" loses the icon.
- If Apple changes the page markup, `steps` falls back to the last `<h1>`, then to the title, then to the local index text.

Tests: `/usr/bin/python3 -m unittest pilot.tests.test_helpbook`. They use fixtures in `pilot/tests/fixtures/help/` (built by `write_fixtures` in the test file) and a fake fetcher, with no network and no real help cache.

## Which topics: `pilot/guide.py`

Word matching cannot tell that "make a beat" means the tempo and drum-pattern topics. So the loop does not use `brief` first. `guide.build` asks the planner how the app's guide would title the articles it needs (at most four), takes the books' best few topics for each title, asks the planner which of those to read (at most three), and returns their steps. Two short model calls, once per app per task, off the loop's thread; `brief` is the fallback when that yields nothing. Tests: `pilot.tests.test_guide`.

## Off by default, and offline by default

`--help-lookup` turns the help books on. Without `--help-fetch` nothing is fetched: `steps` uses the topic text already in this Mac's index, keeping the sentences that say what to do. `--help-fetch` adds the fetch described above.

