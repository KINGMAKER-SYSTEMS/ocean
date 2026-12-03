time: [12:19 EST] [2026-12-03] America/New_York
agent: [ocean-glm] [factory run ocean-547-43b0d1, attempt 1]
worktree: [factory/547-docs-add-a-license-file-at-the-t-43b0d1]
type: [docs]
area: [repo-root] [licensing]

Issue #547. The public repository root had no `LICENSE` file, so GitHub's
repository page reported no license while the real terms lived in each
component. Added a root `LICENSE` that maps `platform/ocean-os/` to
`MIT OR Apache-2.0`, `apps/ocean-surface/` to MIT as declared in its Cargo
and `package.json` manifests, and `packages/ocean-agents/` to its documented
all-rights-reserved status pending its provenance and governance review. The
file does not restate any license text; it links to each component's own
`LICENSE`, `LICENSE-MIT`, `LICENSE-APACHE`, `NOTICE.md`, `TRADEMARKS.md`
and Surface asset notices, which remain authoritative. It also states that
root-level documentation is offered under the same `MIT OR Apache-2.0`
choice and records the contribution licensing posture already published in
`platform/ocean-os/.github/CONTRIBUTING.md`.

`README.md` now links to the root `LICENSE`. No component file changed, and
the GitHub license badge populates from the root file after merge.

Validation from the repository root. All local link targets in `LICENSE` and
`README.md` resolve, including the `#license-status` anchor in
`packages/ocean-agents/README.md`. `.github/build-scope.py` logic replayed
against the changed paths: the new extensionless root `LICENSE` counts as a
shared root build input, so CI runs both build jobs unchanged.
