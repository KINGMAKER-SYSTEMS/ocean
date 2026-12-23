# A full tool list makes room, and whole-screen pictures reach the model

- Date/time: 2026-12-23 10:00 EST
- Agent: claude (claude-opus)
- Branch/ref (worktree): ec/tool-slots-and-screenshots
- Type: fix
- Area: ocean-runtime (tool discovery, desktop and phone tools)
- A turn can load 16 tools through `search_tools`, and none was ever dropped. In a live job on the Studio two broad searches filled the list, so `browser_navigate` was refused with `tool_limit` in five more searches and the job failed. A new match now replaces the tool that was called or found longest ago, and the result lists it in `unloaded`. Kimi K3 is unchanged: its list is rebuilt from the transcript, where loaded tools stay declared.
- `desktop_screenshot` gave a PNG of 627,632 base64 bytes for a page with a photo. The limit is 262,144, so the picture was left out and the model guessed. A desktop or phone picture over the limit is now sent as a JPEG with the same width and height, so click positions still match. Smaller ones stay PNG.
- New dependency: `jpeg-encoder` 0.6.1 (the version the computer-control pull requests use), with a license exception for IJG. `png` was already in the lockfile.
