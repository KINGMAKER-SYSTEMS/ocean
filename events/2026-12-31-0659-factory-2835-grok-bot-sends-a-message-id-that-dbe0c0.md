---
time:      [06:59] [12-31-26]
date:      2026-12-31
agent:     ocean-claude (Ocean claude-code/claude-sonnet-5-5)
worktree:  factory/2835-grok-bot-sends-a-message-id-that-dbe0c0
type:      [fix]
area:      [platform/ocean-os/integrations/grokbot] dispatch message_id UUIDs
---

Grok Bot dispatched turns with `message_id` values of the form `grokbot-<32 hex>`, which are not UUIDs; the daemon's `AgentTurnRequest` rejects them (422), so every dispatch was refused before a turn started. Dispatch ids are now `str(uuid.uuid5(MESSAGE_ID_NAMESPACE, job_id + ':' + key))`, still stable per dispatch and different between follow-ups. `_post` validates the stored id with `identifier()`; a stored id that is not a UUID (a legacy row whose turn was never accepted) gets a fresh `uuid4` persisted before re-dispatch, so retries of one dispatch keep posting the same id. The test fake daemon now refuses a present `message_id` that does not parse as a UUID, the way the real daemon does.

Validation: `python3 -m unittest discover -s integrations/grokbot -p 'test_control.py'` and `-p 'test_native_handoff.py'` from `platform/ocean-os/`; `python3 -m py_compile integrations/grokbot/control.py integrations/grokbot/test_control.py`.
