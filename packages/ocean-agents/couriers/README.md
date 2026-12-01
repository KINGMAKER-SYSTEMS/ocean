# Couriers

Couriers are narrow delivery packages discovered from manifests. They resolve a
destination, confirm it in human terms, and ship a bounded payload through a
shared transport.

## Shared route

[`transport/slack.py`](transport/slack.py) is the public Slack transport
reference. It owns token resolution, destination parsing, API normalization,
upload flow, retries, rate limits, messages, threads, and canvas operations.
Packages must not duplicate that logic.

## Public package

| Courier | Mode | Purpose |
| --- | --- | --- |
| [`file-courier`](file-courier) | deterministic | Upload files or send text to a confirmed Slack destination |

Run the authoritative registry:

```bash
python3 hub/router.py list
```

## Adding a package

1. Create `couriers/<name>/courier.toml`.
2. Add `CLAUDE.md`, `AGENTS.md`, and a narrow `bin/courier` harness or an
   agentic prompt contract.
3. Import shared transport instead of writing direct API calls.
4. Keep the package organization-neutral and free of destinations or tokens.
5. Update the public indexes and checks.

## Configuration

Token resolution prefers `OCEAN_SLACK_BOT_TOKEN`, then `SLACK_BOT_TOKEN`, then
`OCEAN_SLACK_TOKEN_FILE` (default `~/.slack_token`). Local environment files are
gitignored.

## Retry and upload recovery

`Slack.call` makes at most `max_tries` attempts (default three, with at least
one attempt). Rate limits share that budget with explicit Slack transient
errors; the last failed attempt returns without another sleep. Transport and
malformed-response failures return `ok: false, error: network_error` rather
than raising. They are not automatically replayed because a write may already
have reached Slack.

If upload completion is uncertain, the transport returns `completion_unknown`
with the reserved Slack `file_id`. File-courier preserves the local file and
writes a `pending:` JSON record to `courier.ledger`. Subsequent sends report
`CHECK BEFORE RESENDING` and refuse to upload that path again. Other files in
the batch still proceed.

Before resolving a pending record, inspect that file ID in Slack and verify
its channel/thread delivery. If delivered, replace the entire `pending:` line
with the record's plain `path` value (the existing success-ledger format). If
confirmed not delivered, remove only that pending line to permit another send.
If delivery cannot be verified, leave the record in place. Do not clear the
ledger just to retry an uncertain completion.

## Offline verification

From `packages/ocean-agents`:

```bash
python3 -m unittest discover -s couriers/tests -v
python3 couriers/hub/router.py list
python3 -m py_compile couriers/transport/slack.py couriers/file-courier/harness/courier.py
```
