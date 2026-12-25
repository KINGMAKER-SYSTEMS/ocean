time:      [09:30] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/session-helpers
type:      [feature-request]
area:      [backend]

A chat goes on by itself when a command that it left in the background has ended. The result stays owed in session_messages until a model has answered in a turn that has it (new columns reply_turn, reply_tries and reply_after_ms), and the dispatcher starts a turn for it in the idle chat, on the settings of the last turn: folder, named agent, exact model and connected device. Results that come within three seconds share a turn, a turn that no model answers is tried again after 1, 5 and 15 minutes, and one that a crash or a shutdown cut off is followed by another. Only the chat of a person who would see it is woken, so none of Zed, only when its session file says that the command goes on, at most 20 times without a message from anybody, and not after a stop: the new table stopped_chats keeps when somebody stopped a chat. A wake approves nothing. The terminal and the web app show its first line as Ocean's own, it is never a title, GET /v1/running and GET /v1/requests mark it with wake, and Stop ends it like any turn. Helper results can use the same columns, the same dispatcher step and the same turn. Checked with Clippy and the tests of the touched packages on Linux, among them tests that kill real daemons while a command runs and while the chat is woken, and with the new tests on macOS.
_________________________________________________________________________________
