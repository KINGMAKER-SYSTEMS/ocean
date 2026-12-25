time:      [12:15] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/session-helpers
type:      [feature-request]
area:      [backend]

A helper can ask whoever gave it the task, and the chat can stop a helper itself. session_ask saves a question beneath the task and ends the turn; the task waits with the reason question, its deadline stands still and moves on by the time waited, and the question has 24 hours. The answer is the result of the question, so it reaches the helper over the same wakes as every result, and a second row, which is owed to the chat like a result and goes away when the question is closed, tells the chat. The chat answers with session_send and reply_to, also some turns later when it has asked the person; the first answer counts. A program that sends a turn with a message_id and an agent that lists session_ask finds the question in GET /v1/messages/{id} and answers with POST /v1/messages/{id}/answer, and /health reports session_messages 5. session_cancel stops a task that the session has sent and returns what the helper had. The terminal and the web app show one line below the chat for each helper at work, from the new list helpers in GET /v1/running, with a way to stop it; POST /v1/requests/{id}/cancel now also stops a message while no turn of it runs. Checked on Linux with Clippy and the tests of the touched packages, among them one that kills and stops real daemons while a question is open and right after its answer.
_________________________________________________________________________________
