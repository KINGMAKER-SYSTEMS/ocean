# Oceanmesh

## Purpose

Optional standard-library Python client for device heartbeats and seat delivery through Bedrock's file API.

## Ownership

- `oceanmesh.py` owns configuration, message claims, seat dispatch and terminal results.
- `fake_bedrock.py` is an in-memory development stand-in, not a production service.
- `test_oceanmesh.py` owns deterministic isolated delivery-failure regressions.
- `README.md` owns setup, trust and operational limitations.

## Local Contracts

- Never replay an acknowledged or unresolved claim automatically. A confirmed absent claim may be retried using create-only persistence.
- Release a local seat reservation when no worker was launched, even when claim reconciliation fails. Preserve foreign claims.
- Keep seats busy through final result persistence. Retry the same result at most three times, never the seat invocation; report exhausted persistence in logs and as a failing `agent --once` exit.
- Shutdown terminalizes executing seats and gives in-flight final writers up to five seconds to finish, without competing writes. A timed-out flush is reported explicitly and left for readback/startup recovery without replay.
- Existing shared-file trust and startup recovery limits remain; this client does not establish per-seat authorization or an always-on host.

## Work Guidance

Tests use temporary directories, fake Bedrock objects and mocked seat calls. Do not read live tokens, invoke providers, or change launchd during verification.

## Verification

- `python3 -m unittest discover -s tools/oceanmesh -p test_oceanmesh.py -v`
- `python3 -m py_compile tools/oceanmesh/oceanmesh.py tools/oceanmesh/fake_bedrock.py tools/oceanmesh/test_oceanmesh.py`

## Child devlog Index

None.
