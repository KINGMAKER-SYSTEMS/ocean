# Phase 3 capacity sizing fixture

Status: inert proposal evidence, not operator acceptance or a production rate claim.
Run `python3 xtask/phase3_capacity.py` from `platform/ocean-os`.
Inputs and exact calculated report are the two JSON blocks; validator rejects cap/report drift.
All sizes are bytes unless keys specify KiB/MiB. No production data or storage engine is used.

## Assumptions

- Worst-case homogeneous mix: every audit, replay lifecycle slot, protected record and
  snapshot record is 8 KiB encoded, including its record-level metadata. A request
  reserves 3 lifecycle slots (admission, cancellation, terminal), even when not all occur.
  Replay byte accounting charges all three slots per distinct request, not three entry IDs.
- Each durable record additionally charges 512 bytes of indexes/allocator overhead and
  a complete encoded WAL copy. This is a conservative **assumed budget**, not a proven SQLite bound.
  An extra 8-record transaction reservation (8 pairs for protected state) covers
  atomic replacement while the old state remains charged. No uncharged spill is allowed.
- 16 permanent stream/floor/recovery markers; each authority reserves 2 records
  (live authority plus future revoke/tombstone/high-water growth). The admitted population
  includes all retired identities: permanent growth consumes this budget without TTL reuse.
  More streams, larger records/indexes, or additional lifecycle facts require recomputation.
- Reserve all 256 tickets plus 8 active requests concurrently, with 3 events each.
  This is also the full pinned suffix budget for one 60-second snapshot: stop new admission
  once exhausted, even if fewer than 60 seconds elapsed. Pins reference charged audit records;
  workspace conservatively charges another physical copy plus atomic-transaction allowance.
- A page reserves 1 KiB for authenticated envelope/cursor metadata. Source and replacement
  snapshot images coexist in workspace. One snapshot only; no overlapping renewals.
- Emergency space covers simultaneous revoke of the entire admitted authority population,
  8 terminals, 256 coalesced refusals, and 8 atomic-write slots. Further refusal spam
  is coalesced/stopped, never recursively journaled. Ordinary reservations cannot use it.
- Thirty-day audit volume assumes no preexisting facts other than the explicitly reserved
  burst/transaction. All ordinary facts count against it: background events reduce request
  capacity. Replay rate divides by 86,435 seconds (24 hours plus maximum deadline/skew),
  conservatively allowing the last transition 35 seconds after admission. These are upper
  arithmetic averages, not burst permission or sustainable service rates.

## Inputs

```json
{
  "record_kib": 8,
  "index_bytes": 512,
  "events_per_request": 3,
  "audit_mib": 256,
  "reserve_mib": 16,
  "replay_entries": 65536,
  "replay_mib": 128,
  "protected_records": 65536,
  "protected_mib": 64,
  "page_records": 256,
  "page_kib": 256,
  "snapshot_records": 65536,
  "snapshot_mib": 64,
  "pages": 256,
  "workspace_mib": 64,
  "envelope_kib": 1,
  "tickets": 256,
  "active": 8,
  "markers": 16,
  "snapshot_seconds": 60
}
```

## Calculated report

```json
{
  "charged_record_bytes": 16896,
  "reserved_lifecycle_events": 792,
  "retained_audit_events": 14094,
  "audit_requests_30d": 4698,
  "replay_requests_24h": 2375,
  "protected_authorities": 1969,
  "snapshot_authorities": 3960,
  "workspace_authorities": 1620,
  "emergency_authorities": 720,
  "coherent_authorities": 720,
  "snapshot_bytes": 11975680,
  "snapshot_pages": 47,
  "records_per_page": 31,
  "workspace_bytes": 37468160,
  "audit_requests_per_day": "156.600000",
  "replay_requests_per_second": "0.027477"
}
```

## Interpretation and refusal boundary

The audit byte bound wins over 30 days: at most 4,698 worst-case requests
(156.6/day average), versus replay's 2,375 distinct requests per 24-hour-plus-skew
window. These bounds must both hold; a burst can fill either bucket earlier.
The advertised 65,536 entry/record ceilings are not achievable for this worst-case mix.
Emergency revoke coverage wins authority cardinality: 720 live-or-retired authorities,
including reserved future growth, plus 16 markers. Their complete snapshot uses 47
pages of at most 31 records, not 256 maximum-sized records per page. Byte/page limits
win before record ceilings; workspace simultaneously holds both images and the suffix.
Audit replay pages likewise fit only 31 maximum events after the 1 KiB envelope.

On the next request/identity/snapshot that cannot reserve **all** relevant buckets,
refuse before I/O or mutation. Do not evict unexpired audit/replay facts, protected
records, or pinned suffixes. A crash may turn all eight active admissions into
interrupted terminals using reservations; revoke closes the gate even on write failure.
The validator checks budget inequalities, not executable crash recovery or refusal code.

## Later implementation benchmark (still required)

Measure actual maximal encodings, index/page fragmentation, WAL/checkpoint size,
filesystem atomic-write/fsync overhead and concurrent snapshot memory/disk copies.
Prove those costs remain within these assumed charges, or lower load/cardinality and
revise this fixture before implementation acceptance. Test crash/full-store/quarantine
and trusted-clock retention behavior against the real storage implementation. Physical
media exhaustion can still prevent durability: stop service, remain closed across restart,
and require reconciliation. Arithmetic neither proves performance nor activates Phase 3.
