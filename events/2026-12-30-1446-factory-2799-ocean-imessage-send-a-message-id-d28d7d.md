time:      [14:46] [12-30-26]
agent:     [ocean-claude] [claude-sonnet-5-5]
worktree:  factory/2799-ocean-imessage-send-a-message-id-d28d7d
type:      [fix]
area:      [platform/ocean-os/integrations/ocean-imessage]

`OceanDaemonClient.reply` now sends a `message_id` (a UUID derived from the iMessage guid in `TurnMessageID.swift`) with each `/v1/agent/turns` post. When the first post gets no answer, the same bytes are posted once more; the daemon returns the first turn and the bridge waits for its reply instead of texting the failure bubble. A retry whose answer does not echo the id (an older daemon that ran a second turn) is cancelled and fails. Validation: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer swift test` in `integrations/ocean-imessage` (61 tests pass).
_________________________________________________________________________________
