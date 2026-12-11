time: [11:53PM 2026-12-10 EST] [2026-12-11T04:53:48.181112+00:00]
agent: Codex, implementation worker
worktree: codex/issue661-body-retention-dec11
type: [handoff]
area: [testing], [backend]

External PR677 merged as canonical main175b6c66bd414a6389ad6ed8fffb75bad91fcba7, observed by the release owner at2026-12-11T04:43:14Z, implementing complete web-fetch body retention and closing issue661. PR676 is now a verification/docs follow-up rather than a competing implementation. This reconciliation preserves original3737730e1a405d98954b9d0655f3df444cc5402d ancestry and merges fresh main for normal fast-forward transport.

Preserved the merged production implementation byte-for-byte: entire runtime capability.rs and every byte before the test module in tools/web_fetch.rs equal175b6c66. Retained two unit fixtures and two registered-tool fixtures, adapting assertions to the merged structured recovery contract (status artifact plus id) and checking the derived artifact URI appears in the advertised raw-byte read guidance. No production behavior, dependencies, permissions or API shape were changed.

Coverage verifies complete same-GET exact bytes, empty and exact-cap bodies, quota/storage failure, incomplete capture, eviction refusal, disabled/unbound profiles, and registered read recovery before/after durable registry recreation. Invalid UTF-8, NUL, markup and multibyte bytes survive reversible offset/base64 paging while preview bounds remain intact. The nearest runtime and crate-index guides now describe actual retention rather than stale unavailable-recovery claims. No new ownership boundary was introduced.

Focused checks passed:10/10 web-fetch units,18/18 artifact_spill_wiring, docs-check(32 packages,178 active Markdown files,257 local links), scoped rustfmt and whitespace checks. Tests ran with jobs1 in the assigned existing cache, synthetic absolute auth/config/XDG and unchanged HOME; loopback fixtures only, no provider calls. Capacity stayed45GiB. Evidence: /tmp/ocean-676-units-dec11.log, /tmp/ocean-676-wiring-dec11.log, /tmp/ocean-676-docs-dec11.log. Historical pre677 missing-retention regression evidence remains /tmp/ocean-661-red-dec11.log; this recovery did not repeat an obsolete runtime build or claim a new production defect.

The original events/2026-12-11-0406-issue661-body-retention.md remains byte-identical as historical evidence. This new entry records supersession without rewriting history. Release owner receives exclusive custody of the frozen two-parent head after independent exact-head review and required checks; issue54 approvals remain required. No push, merge or deployment was performed by this worker.
