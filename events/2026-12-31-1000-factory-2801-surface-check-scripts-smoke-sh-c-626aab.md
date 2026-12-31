time: [10:00 UTC] [2026-12-31]
agent: [ocean-claude (Ocean claude-code/claude-sonnet-5-5) on local, factory run ocean-2801-626aab attempt 1]
worktree: [factory/2801-surface-check-scripts-smoke-sh-c-626aab @ 946f6947d]
type: [bug fix]
area: [ocean-surface] [check scripts]

# Surface check scripts send a message_id with each turn (#2801)

`smoke.sh` and `scripts/capture-gauntlet-cli.sh` mint a fresh id (`uuidgen`, else `python3 uuid`) and send it as `message_id` on `POST /v1/agent/turns`. The gauntlet curl fallback reads the turn back with `GET /v1/messages/{id}` instead of grepping `turn_id`. `scripts/surface-scripts.test.mjs` checks both sources and the executed smoke request body.

`SESSION_MESSAGES.md` is untouched; its 'Send no id' row can drop 'check scripts' once this lands.

Validation: `node scripts/surface-scripts.test.mjs` from `apps/ocean-surface` (all pass).
