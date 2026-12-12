# 763 exclusive custody of runs.json
- Agent: claude (claude sonnet), factory run ocean-763-e4d3d3 attempt 2.
- `JsonStore` mutators now hold an exclusive flock on `runs.json.lock`, re-read runs.json, apply the change and write by atomic rename; readers reload from disk. The kernel releases the lock when a holder dies.
- Tests: two writer processes interleaving put/update lose no run; a killed lock holder does not block the next writer.
