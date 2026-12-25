time:      [09:23] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/phone-alerts
type:      [review]
area:      [frontend]

Corrected what a reader found in the alerts and in the app that renews itself. A command such as /new no longer stands in the message box again when the person goes back to the chat that it was typed in: the text that is kept for a chat goes whenever the tab leaves that chat, because it either went along or the app had emptied the box. A thread reply that arrives after its thread was closed is taken out of what is kept, so it cannot be sent twice; the replies under way are now one list by thread in place of four signals for the open one, and a thread that opens again meanwhile still says that it is sending. On a connected device the old "Turn complete" notification is off. It asked for the permission without a tap, and the browser has only one for both, so a No there would have blocked the alerts too. The question before a room closes now keeps the page from loading a new version by itself, and the update line says that forms are not kept. Checked with the unit tests, Clippy, the service worker tests under Node, and the built app in a headless browser with a fake Ocean: the permission, /new, and replies in open and closed threads.
_________________________________________________________________________________
