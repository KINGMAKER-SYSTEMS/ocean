#!/usr/bin/env python3
"""Offline Phase 3 proposal arithmetic; no runtime/storage/performance claims."""
import json
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / 'docs/specs/2026-12-04-ocean-rooms-phase3-remote-resource-manifest.md'
FIXTURE = ROOT / 'docs/fixtures/phase3-capacity.md'


def calculate(v):
    k, m = 1024, 1048576
    # One retained copy + a full WAL copy + index/allocator allowance per record.
    record = 2 * v['record_kib'] * k + v['index_bytes']
    outstanding = v['tickets'] + v['active']
    lifecycle = v['events_per_request']
    burst = outstanding * lifecycle
    transaction = v['active']
    ordinary = (v['audit_mib'] - v['reserve_mib']) * m
    audit_events = ordinary // record - burst - transaction
    replay_request = lifecycle * record
    replay_requests = min(v['replay_entries'],
                          v['replay_mib'] * m // replay_request - outstanding - transaction)
    # Each authority reserves a future tombstone/high-water record as well.
    pair = 2 * record
    markers = v['markers']
    protected = min((v['protected_records'] - markers) // 2,
                    (v['protected_mib'] * m - markers * record) // pair - transaction)
    per_page = min(v['page_records'],
                   (v['page_kib'] * k - v['envelope_kib'] * k) // (v['record_kib'] * k))

    def snapshot(n):
        records = 2 * n + markers
        pages = (records + per_page - 1) // per_page
        return records * v['record_kib'] * k + pages * v['envelope_kib'] * k, pages

    snapshot_limit = 0
    workspace_limit = 0
    for n in range(v['snapshot_records'] // 2 + 1):
        size, pages = snapshot(n)
        if 2 * n + markers <= v['snapshot_records'] and pages <= v['pages'] and size <= v['snapshot_mib'] * m:
            snapshot_limit = n
            # Full source image + atomic replacement/staging image + pinned suffix.
            if 2 * size + (burst + transaction) * record <= v['workspace_mib'] * m:
                workspace_limit = n
    # Simultaneous revoke of every authority, terminal for active requests,
    # one coalesced refusal per ticket, and a full atomic transaction copy.
    emergency = v['reserve_mib'] * m // record - outstanding - transaction
    authorities = min(protected, snapshot_limit, workspace_limit, emergency)
    size, pages = snapshot(authorities)
    assert min(authorities, audit_events // lifecycle, replay_requests, per_page) > 0, 'caps cannot fit assumptions'
    return dict(charged_record_bytes=record, reserved_lifecycle_events=burst,
                retained_audit_events=audit_events, audit_requests_30d=audit_events // lifecycle,
                replay_requests_24h=replay_requests, protected_authorities=protected,
                snapshot_authorities=snapshot_limit, workspace_authorities=workspace_limit,
                emergency_authorities=emergency, coherent_authorities=authorities,
                snapshot_bytes=size, snapshot_pages=pages, records_per_page=per_page,
                workspace_bytes=2 * size + (burst + transaction) * record,
                audit_requests_per_day=f'{(audit_events // lifecycle) / 30:.6f}',
                replay_requests_per_second=f'{replay_requests / 86435:.6f}')


def validate(text, manifest):
    blocks = re.findall(r'```json\n(.*?)\n```', text, re.S)
    v, expected = map(json.loads, blocks)
    # Exact numeric anchors: changes in any proposed cap require fixture review.
    anchors = [
        f"{v['audit_mib']} MiB total, including a {v['reserve_mib']} MiB emergency reserve",
        f"Maximum encoded event: {v['record_kib']} KiB",
        f"{v['replay_entries']:,} entries and {v['replay_mib']} MiB",
        f"{v['protected_records']:,} records and {v['protected_mib']} MiB",
        f"At most {v['page_records']} events and {v['page_kib']} KiB",
        f"At most {v['snapshot_records']:,} records and {v['snapshot_mib']} MiB encoded total; at most {v['pages']} pages, each at most {v['page_records']} records and {v['page_kib']} KiB",
        f"Maximum record: {v['record_kib']} KiB",
        f"separate {v['workspace_mib']} MiB owner-wide workspace cap",
        f"{v['active']} active requests, {v['tickets']} outstanding tickets",
        f"{v['snapshot_seconds']}-second lifetime, no renewal",
        'Retain at least 30 days', 'at least 24 hours', '30 seconds', '5-second skew',
    ]
    for anchor in anchors:
        assert anchor in manifest, f'manifest drift: {anchor}'
    assert v['snapshot_seconds'] == 60
    actual = calculate(v)
    assert actual == expected, f'fixture drift; calculated:\n{json.dumps(actual, indent=2)}'
    for anchor in (
        f"{actual['audit_requests_30d']:,} worst-case requests per 30 days",
        f"replay {actual['replay_requests_24h']:,} per 24-hour-plus-skew window",
        f"{actual['coherent_authorities']} with future tombstones reserved",
        f"complete {actual['snapshot_pages']}-page snapshot",
    ):
        assert anchor in manifest, f'manifest result drift: {anchor}'
    for anchor in (
        f"is {v['record_kib']} KiB encoded",
        f"{v['index_bytes']} bytes of indexes/allocator overhead",
        f"{v['events_per_request']} lifecycle slots",
        f"extra {v['active']}-record transaction reservation",
        f"{v['markers']} permanent stream/floor/recovery markers",
        "reserves 2 records", "complete encoded WAL copy",
        "not three entry IDs",
        f"({v['active']} pairs for protected state)",
        f"{v['active']} terminals, {v['tickets']} coalesced refusals, and {v['active']} atomic-write slots",
        f"{v['envelope_kib']} KiB for authenticated envelope",
        f"all {v['tickets']} tickets plus {v['active']} active requests",
        "86,435 seconds (24 hours plus maximum deadline/skew)",
    ):
        assert anchor in text, f'fixture assumption drift: {anchor}'
    return actual


if __name__ == '__main__':
    try:
        result = validate(FIXTURE.read_text(), MANIFEST.read_text())
        print('phase3-capacity: PASS (arithmetic and manifest anchors; not implementation evidence)')
        print(json.dumps(result, indent=2))
    except (AssertionError, ValueError) as error:
        sys.exit(str(error))
