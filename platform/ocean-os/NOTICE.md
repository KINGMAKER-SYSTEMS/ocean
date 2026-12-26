# Third-party notices

Ocean OS includes, ports, reimplements, or adapts material from the projects
listed below. We are grateful to their authors and contributors. Human-readable
acknowledgements are in [`CREDITS.md`](CREDITS.md).

## Pi agent/runtime baseline

`ocean-runtime` and `ocean-protocol` began from `pi-agent` and `pi-ai` version
1.0.0, published on crates.io as MIT-licensed Rust ports of the Pi agent core
and provider layer:

- <https://crates.io/crates/pi-agent/1.0.0>
- <https://crates.io/crates/pi-ai/1.0.0>
- <https://github.com/earendil-works/pi>

The crates were published by Naoki Takata. The linked Pi repository's MIT
license carries this notice:

    Copyright (c) 2025 Mario Zechner

Ocean adopted those sources into its own tree and has changed their
architecture substantially. The upstream MIT terms remain applicable to the
upstream-derived portions; Ocean's original changes are © 2026 Rising Tides
under the project license.

## Freefall

`ocean-hands` copies the command-line grammar, its tests, and the Python text
rules it depends on from the MIT-licensed Freefall project, and
`crates/ocean-core/src/redact.rs` is a port of one of its files:

- Upstream: <https://github.com/walidboulanouar/freefall>
- Revision: `67d3757`
- Copyright (c) 2026 Freefall contributors

The full terms are in [`crates/ocean-hands/LICENSE`](crates/ocean-hands/LICENSE).

## Oh My Pi

Ocean contains ports, reimplementations, adapted tests, or source-informed
mechanisms from the MIT-licensed Oh My Pi project:

- Upstream: <https://github.com/can1357/oh-my-pi>
- Principal audited revision: `03c48d073bd4849726cc14750b5aecfa310bdf26`
- Copyright (c) 2025 Mario Zechner
- Copyright (c) 2025-2026 Can Bölük

Affected areas include hashline editing, LSP/code-intelligence behavior,
structural code summaries, OAuth and provider behavior, filesystem walking and
search, command-output minimization, runtime retry/tool scheduling, selected
TUI history, diff, and Markdown interaction patterns, and the shared-session
authority model (view/control links, host-only session mutation, guest command
scoping) adapted from `packages/wire` into `ocean-agent-sdk::shared_session`.
For TH01, the essential/deferred tool split and model-triggered activation
follow [`search-tool-bm25.ts` at `1dba122c534302dd3e13a0195086f8feeee7578f`](https://github.com/can1357/oh-my-pi/blob/1dba122c534302dd3e13a0195086f8feeee7578f/packages/coding-agent/src/tools/search-tool-bm25.ts)
under the MIT notice above. The implementation is Ocean-authored Rust extending
the existing keyword ranking and runtime dispatch.

Ocean's `web_search` follows the provider-fallback design recorded in the
[OMP port map's Web / external / media section](docs/specs/2026-07-03-omp-port-map.md#web--external--media--profile-tuiacp-browser-ocean-has-its-own-cef-direction)
at the principal audited revision `03c48d073bd4849726cc14750b5aecfa310bdf26`.
The adapter, permission flow, and fixtures are Ocean-authored.

IDE07 reuses the existing `ocean-ast` grammar selection adapted from
[`crates/pi-ast` at the principal audited revision](https://github.com/can1357/oh-my-pi/tree/03c48d073bd4849726cc14750b5aecfa310bdf26/crates/pi-ast). Its Tree-sitter
queries, literal replacement planning and Ocean permission flow are
Ocean-authored.

QA01 draws on the isolated-worktree mechanism in
[`packages/coding-agent/src/task/worktree.ts` at the principal audited revision](https://github.com/can1357/oh-my-pi/blob/03c48d073bd4849726cc14750b5aecfa310bdf26/packages/coding-agent/src/task/worktree.ts).
Ocean's evaluator uses Git's detached worktrees in a private repository pinned
to committed fixture inputs. Its runner and fixtures are Ocean-authored.

CT01 adapts the explicit-ID memory edit actions from
[`memory-edit.ts` at `057a8f77f268f31a49b7f6f262ee05b106dd969f`](https://github.com/can1357/oh-my-pi/blob/057a8f77f268f31a49b7f6f262ee05b106dd969f/packages/coding-agent/src/tools/memory-edit.ts).
That MIT revision also credits © 2026 Stencil Labs, Inc. Ocean implements the
actions in Rust over its own partition and revision checks.

For CT04, Ocean's checkpoint, exploration, and retained report follow
[Oh My Pi's rewind mechanism at `d5b3c781329f957ebf124b7582b4222144cfc684`](https://upd.dev/can1357/oh-my-pi/src/commit/d5b3c781329f957ebf124b7582b4222144cfc684/docs/tools/rewind.md)
under the MIT notice above. Ocean-authored Rust stores verified transcript
ranges and a provider projection over ordered session rows. No donor source
was copied.

EX01 draws on the persistent kernels and tool bridge in
[`packages/coding-agent/src/tools/eval.ts` at the principal audited revision](https://github.com/can1357/oh-my-pi/blob/03c48d073bd4849726cc14750b5aecfa310bdf26/packages/coding-agent/src/tools/eval.ts).
Ocean's private execution-kernel protocol, gate and fixtures are Ocean-authored.

IDE04 follows bounded request lifetimes, request correlation, and single-session
debugging from Oh My Pi's
[`dap/client.ts`](https://github.com/can1357/oh-my-pi/blob/03c48d073bd4849726cc14750b5aecfa310bdf26/packages/coding-agent/src/dap/client.ts)
and [`dap/session.ts`](https://github.com/can1357/oh-my-pi/blob/03c48d073bd4849726cc14750b5aecfa310bdf26/packages/coding-agent/src/dap/session.ts)
at the principal audited MIT revision. Ocean's original Rust implementation
uses the [Debug Adapter Protocol specification](https://github.com/microsoft/debug-adapter-protocol/blob/33b31f1f5243fc56bb531af1846974c383fe6877/specification.md)
for stdio framing and startup sequencing. No donor source was copied.

WK01 adapted opt-in validation of a worker's final text from
[`packages/coding-agent/src/task/executor.ts` at the principal audited revision](https://github.com/can1357/oh-my-pi/blob/03c48d073bd4849726cc14750b5aecfa310bdf26/packages/coding-agent/src/task/executor.ts)
under the MIT notice above. Ocean authored the closed versioned schema, raw
reply retention and validation in its subagent plugin, which was removed on
2026-12-25.

Narrow donor paths and exclusions are recorded in source headers and
crate-local notices where available, especially under `ocean-minimizer`,
`ocean-walker`, and `ocean-search`.

## inertia-tui

The 3D camera and projection mathematics in
`crates/ocean-tui/src/shell/spatial.rs` are reimplemented and adapted from the
MIT OR Apache-2.0 licensed inertia-tui project. Ocean elects the MIT terms for
this donor material.

- Upstream: <https://github.com/aclfe/inertia>
- Audited donor revision: `99196825d5f62bd7524485c411f4b1e58d4f8a98`
- Copyright (c) 2026 Kairav Mittal

The adapted scope is the world-to-camera basis transform, perspective
projection, orbit/pan/zoom camera controls, and 2:1 terminal-cell aspect
correction. Ocean uses local graph-specific data structures and rendering.

## RTK

The standalone `ocean-minimizer` crate inherits pytest-summary state-machine
concepts through its pinned Oh My Pi donor from RTK:

- Upstream: <https://github.com/rtk-ai/rtk>
- Audited revision: `878af7de99e0ba71da2e8fd996f6b52a1836e06c`
- Upstream path: `src/cmds/python/pytest_cmd.rs`
- Copyright (c) 2024 Patrick Szymkowiak
- License: Apache License 2.0

Ocean's version is modified and reimplemented for its bounded,
already-tokenized minimizer. RTK had no `NOTICE` file at the audited revision.
The Apache License 2.0 text is distributed in [`LICENSE-APACHE`](LICENSE-APACHE).

## MIT license text for the MIT donor material above

MIT License

Copyright (c) 2025 Mario Zechner
Copyright (c) 2025-2026 Can Bölük
Copyright (c) 2026 Kairav Mittal

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Dependency and asset notices

Rust dependencies remain under the licenses declared by their packages and
recorded in `Cargo.lock`; release artifacts should include a generated
package-level license inventory. Sibling Ocean repositories carry their own
notices for UI dependencies and bundled assets such as Lucide icons and
Poppins fonts.

Third-party names and marks belong to their respective owners. Inclusion here
does not imply endorsement of Ocean OS or Rising Tides.

## JPEG encoder

`ocean-runtime` uses the `jpeg-encoder` crate (<https://crates.io/crates/jpeg-encoder>,
MIT OR Apache-2.0, with parts under the IJG license). This software is based in
part on the work of the Independent JPEG Group.
