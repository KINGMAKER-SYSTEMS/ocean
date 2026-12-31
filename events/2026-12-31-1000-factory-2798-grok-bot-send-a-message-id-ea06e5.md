time:      [10:00] [12-31-26]
agent:     [ocean-claude] [claude-sonnet-5-5]
worktree:  factory/2798-grok-bot-send-a-message-id-with-ea06e5
type:      [fix]
area:      [platform/ocean-os/integrations/grokbot]

Grok Bot now sends a `message_id` (`grokbot-` plus 32 hex characters, derived from the job id and operation key) with each `/v1/agent/turns` dispatch and stores it, with the prompt, in two new `jobs` columns (added to existing databases on open). `refresh` re-posts an unresolved or interrupted dispatch with the same id; the daemon answers with the first turn, and the job becomes `running` with its real `request_id` and `session_id`. The capacity pre-refresh and the watchdog include such jobs. Jobs from older databases without an id stay held. `grokbot/AGENTS.md` allows the idempotent re-post. Validation: `python3 -m unittest discover -s integrations/grokbot -p 'test_*.py'` (82 tests) and `python3 -m py_compile integrations/grokbot/*.py`, from `platform/ocean-os/`.
