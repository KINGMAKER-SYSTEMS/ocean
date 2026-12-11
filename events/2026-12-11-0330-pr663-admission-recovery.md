time: [10:30pm America/New_York] [12-10-26] / 2026-12-11T03:30:08.318036+00:00
agent: Codex, recovery implementation worker
worktree: codex/pr663-recovery-dec11
type: [bug report], [refactor], [handoff]
area: [backend], [testing], [review]

Recovered existing public PR663 from 0d4530225c2fa1bfa801db38581ebec65bcf12f6 by merging canonical main 0653aa54c76e55b0827912d87bbce40b7293818c into a new isolated Mac mini worktree. Original branch ancestry and owner checkout are preserved. Root holds recovery custody under PR663 comment7608559945; this worker does not push, merge or deploy.

Shared the existing native and strict named-agent preflight between durable admission and each provider attempt. Refused requests preserve existing session bytes, including an unfinished same-request marker. Effective-model resolution precedes admission; early refusals cannot publish terminal state over a previous marker. Implicit-session lease identity, fallback acceptance boundary, Stop-hook continuation, terminal HTTP failure classification, folder-agent system context and session compaction fields remain intact.

Original published native-control finding reproduced as a failing unchanged-bytes regression. Final hermetic regressions cover native Grok/Cursor permission and restricted-context refusals plus empty strict tools, strict subprocess and fake text-only ceilings, each against completed and unfinished same-ID records. Removing only the pre-admission guard makes both regressions fail with "refusal changed durable session"; restoring it passes both (14 cases). No native CLI login or live provider call was used.

Validation: targeted ocean-agent tests passed for refusal preservation, all four existing strict named-agent tests, native CLI, durable boot recovery, terminal turn limit, accepted-user fallback reuse, Stop-hook continuation and folder-agent instructions. ocean-core durable-session serde compatibility passed. cargo check --locked -p ocean-daemon --tests passed with existing warnings. Tests used jobs=1, an exclusively handed-off existing target cache, synthetic absolute auth/config/XDG paths and unchanged HOME. Logs: /tmp/ocean-pr663-final.log, /tmp/ocean-pr663-preflight-mutation.log and /tmp/ocean-pr663-restored.log on the Mac mini. Git diff whitespace checks passed.

PR650 is closed as superseded by the explicit #634 split into #654 admission, #655 identity/projection and #656 startup recovery (issue634 comment7589062108); its broad daemon changes are not revived here. PR663 implements #654 only. Preserve the #655 then #656 dependency holds; no daemon startup recovery is wired. The historical automatic-dispatch size limit is exceeded by the retained implementation and meaningful regressions; root explicitly owns manual recovery after the size-only release. Required maintainer approval and fresh exact-head builds/review remain mandatory.

Devlog: ocean-agent owns the pre-admission/terminal contract; ocean-core owns additive durable metadata; the crates index retains those boundaries. Root/platform/daemon contracts need no new changes for this repair. Existing event files remain unchanged. This entry records local implementation/verification only: not pushed, merged, deployed or live-verified.
