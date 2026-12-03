time: [12:22 EST] [2026-12-03] America/New_York
agent: [ocean-glm (Ocean glm/glm-5.4)] [factory run ocean-546-ba7ea7, attempt 2]
worktree: [factory/546-security-turn-on-private-vulnera-ba7ea7]
type: [fix]
area: [repository root] [security policy] [support routing]

Issue #546. Review repair on PR #562: commit ba89b559 moved the security and
support policy to the repository root and fixed the support link but carried no
event entry. Root `AGENTS.md` requires one before final head review and checks,
and the commit-message receipt from attempt 1 does not satisfy that contract.

Attempt 1 (already on this branch) moved `platform/ocean-os/SECURITY.md` and
`platform/ocean-os/SUPPORT.md` to the repository root so GitHub shows the
policy on the Security tab, pointed `SUPPORT.md` at the real Issues page
instead of the repository-relative `../../issues`, gave `SECURITY.md` the direct
private advisory URL, linked both files from `README.md`, and recorded the
root-only policy location in `AGENTS.md`. Private vulnerability reporting was
turned on through the repository setting by the authenticated maintainer
session on this machine during attempt 1. That is a repository setting, not a
file change, so nothing in this entry covers it.

This attempt adds only this event file. It does not change policy text, code,
workflows, or frozen event entries.

Validation on 2026-12-03 from the repository root:

- `git diff --check origin/main` passed with no whitespace errors.
- Every local Markdown link in `SECURITY.md`, `SUPPORT.md`, `README.md`, and
  `AGENTS.md` resolves to a tracked file.
- `git ls-files platform/ocean-os/SECURITY.md platform/ocean-os/SUPPORT.md`
  returned nothing, confirming no second policy remains under the component.
- Documentation-only change: the root CI scope job skips both build jobs, so
  there is no test suite to run for this change.
