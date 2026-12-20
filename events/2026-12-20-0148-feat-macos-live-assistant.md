time:      [01:48] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [backend]

Third review pass on the desktop pilot's risk gate closed four more gaps (form fields mistaken for search fields, more checkout wording, long link text, extensionless programs in Finder) and removed a false pause on typing into a document. Added a no-model path for requests that are one plain command (open an app by name, scroll, press a key, standard edit keys, click the one control with that name); the line it writes goes through the same validation and gate as a planner reply. Measured read-only against the real helper: about 30 ms from request to a rated action, with nothing posted. Still no live run on real apps; that waits on the owner's go-ahead for the screen.
_________________________________________________________________________________
