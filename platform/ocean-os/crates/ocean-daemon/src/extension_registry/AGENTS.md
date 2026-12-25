# Extension Registry Changes

## Purpose

Own everything that changes extensions: the registry writer, and the routes that
ask it for a change. `../extension_registry.rs` stays the sole registry schema,
digest and descriptor authority.

## Ownership

- `transaction.rs` owns local quarantine, typed mutations, four-file publication,
  journal recovery, retention and exact grant preview/confirmation, including
  its synthetic in-file fixtures.
- `mutation.rs` owns who may change extensions, and every refusal with its
  status and fixed text. `mutation/apply.rs` owns the work: request bodies, the
  writer call, the supervisor's part and the answer. `mutation/tests.rs` drives
  both through the daemon's router.
- `mutation/tests/acceptance.rs` runs ordinary turns beside a service that keeps
  every frame it gets (`tests/fixtures/extension-registry/recording-service.sh`).
  `crate::scripted_model` makes the tool calls of those turns. With the modules
  `acceptance` of the reader, the writer and `../extension_service.rs` it covers what
  the acceptance matrix asks for and no other test shows. The
  [evidence](../../../../docs/specs/2026-12-25-ocean-extension-stage-a-evidence.md)
  names the test for each rule: change it with the test.
- `startup_tests.rs` covers `recover_at_startup` in the parent reader and
  `start_extension_host` in `main.rs`; `test_fixture.rs` holds the config folder,
  the canary package and the service script that tests outside `transaction.rs`
  share.
- Parent contracts are `../../AGENTS.md` and the root-to-crate devlog chain.
- No CLI, Git acquisition, package execution or new dependency belongs here. The
  commands are in `ocean-cli/src/commands/extension/change.rs`. The writer never starts or stops a service. It reads the live supervisor in
  `../extension_service.rs` through `ServiceActivity`, and `mutation/apply.rs`
  calls that supervisor after a commit.

## Local Contracts

- The accepted Stage A manifest sections 5, 6, 10.1, 12, 13.1, 14–18, 19.4 and
  21 govern this module, with the operator rulings of 2026-12-15 that they carry.
  The writer's source input is the bounded earlier A3a `7804b39f`; A4
  behavior is excluded.
- Only a terminal on the daemon's own machine may change extensions. `authorize`
  checks a loopback peer, at least one `Host` and only loopback ones, that no
  proxy left its mark (`Forwarded`, `Via`, `X-Forwarded-*`), the operator key and
  the content type, in that order, before anything reads the path or the body (at
  most 1 MiB). Every change route and the trust preview go through it. Never add a
  change that a browser, the web client or another machine can make.
- These checks cannot recognise a front on this machine that forwards plain TCP, or
  that writes a loopback `Host` and leaves no mark. Behind one only the operator key
  decides. Say so wherever the rule is described; never call the `Host` a proof.
- An answer states proven facts only. `null` means unproven and never becomes
  `false` or 0; an unproven commit, or a commit at an unproven revision, is 503.
  Codes and texts are closed: a new writer code needs its row in `describe`, and
  a test scans the sources for codes without one.
- After a commit the supervisor reconciles that revision before the answer goes
  out. A refusal is followed the same way when it shows a revision that no pass
  has read, because the writer first finishes what an earlier change left behind.
  The answer stays the refusal. A disable that leaves another scope on is a
  `Narrowed` reset, not a `Disabled` one.
- `reap` is also `pending`, with 202, when a removal could not delete every file.
  Its journal stays, and every recovery tries again until the package is installed
  again.
- A delete never leaves the package's own folders. It goes through descriptors and
  never follows a link: a link is deleted, and what it names is not. A folder that
  cannot be opened is left for the retry, so a removal without `purge_state` cannot
  delete data.
- Only a project scope reads the project list. The global scope, above all the
  global disable, has to work while `projects.json` is damaged.
- A change is a task in `AppState::extension_changes` that its handler only waits
  for, and the writer runs on the blocking pool. Once shutdown begins, a change is
  refused up to its commit point, which is its journal or the first publication
  of the root. Nothing cancels it after that point.
- Four acquisition permits are process-wide across writer instances and config
  roots. Canonical aliases share cleanup custody; idle root accounting is
  removed. Local sweep admission waits at most 250 ms before a typed busy
  refusal. Acquisition/copy/hash never holds `.state.lock`.
- Persistent `<config>/.extensions-acquisition.lock` supplies cross-process
  custody: acquire a shared lock before any bootstrap/quarantine directory and
  retain it through the acquisition lease; both orphan sweeps require exclusive
  custody. Verify the no-follow descriptor's owner, single link, exact 0600 mode,
  empty regular-file shape and named inode. Never unlink or rewrite it. An
  in-use or unprovable lock refuses destructive recovery; local live leases
  preserve the existing skip-sweep behavior while journal recovery proceeds.
- Existing schema-1 shapes, limits and `sha256-tree-v1` encoding stay unchanged.
  All publication/recovery holds the existing 250 ms exclusive file lock and
  uses descriptor-relative, no-follow custody. The first state rename commits;
  recovery then rolls forward verified bytes, never guesses an old revision.
  Recovery resolves the change that was cut off before any pending cleanup, which
  needs four files of one generation.
- A marker is published only with a complete journaled generation or one atomic
  absent-root publication. Strict journals bind operation, checked next revision,
  exact lowercase hashes and staged names. Missing/corrupt evidence remains a
  typed recovery error; known commit identity/revision is retained, unknown
  facts are not represented as an effective old revision.
- Every directory sync error, including unsupported-barrier errors, fails
  closed. Before commit retain the old proven generation; after a proven commit
  report the known next revision, never success without all barriers. Journal
  retirement failure attempts to restore committed proof; further restoration
  failure remains an error, never a successful durability claim. Atomic root
  publication retains its complete committed root on a failed parent barrier;
  recovery must prove that barrier too.
- Install grants no trust/enablement; update revokes all package trust and
  service grants. Update/remove require fully disabled state, a stopped package
  and no running supervisor pass. Ask for the last two once, as one
  `ServiceActivity` snapshot under the exclusive lock; two readings could miss a
  pass that starts the package in between. The supervisor alone decides whether the
  package runs: a temp folder left by a killed daemon proves no process, and the
  removal deletes it. Implement every section 12.4 retention
  transition; delayed removal cleanup never deletes a subsequent install's state.
- Confirmation binds id, digest, current revision, canonical added/removed grants
  and the exact native authority notice. References only, never secret values.
- Writer support is Unix-only: reviewed no-replace rename primitives on macOS
  and Linux, fail-closed elsewhere, where every change route answers
  `unsupported_platform`. Preserve the actual-source Windows reader and
  unsupported supervisor behavior. This module alone does not accept A3a or A3b,
  authorize later stages, or release the live migration hold.
- Startup recovery runs once, awaited, before the supervisor exists. It returns
  early unless `recovery_needed` finds `extensions/` or an unpublished bootstrap
  root, so other config folders never gain the acquisition lock file. Only a
  real directory counts as such a root; a file or link by that name stays. A busy or
  failed recovery is logged by code and left to the next change or start.
- A test here runs in the required check beside every other one. Let it wait for
  what has to happen, with a limit only against hanging, and never measure how long
  something took. Rules about time are tested with a paused clock or, like the waits
  after a failure, as a function of given moments. A package whose service has to run
  is written with `Fixture::package_with`, which restarts it.
- A test that installs a package holds `TEST_GATE_LOCK`, and takes it before the
  environment lock when it needs both.

## Work Guidance

- Preserve all existing reader fixtures and the 22 original A3a fixture groups.
  Add process-wide/canonical-alias capacity, strict journal and truthful
  committed-recovery assertions using disposable files and no-execution canaries.
- Separate-process fixtures hold real copied acquisition bytes across both
  sweep attempts, then crash the owner and prove orphan cleanup. Synthetic
  descriptor/mode replacement, deadline and pre/post-commit directory-sync
  failures must preserve custody and truthful outcomes without package execution.
- Root owns Cargo, independent review, reconciliation, PR and release proof.
  Synthetic auth/config overrides preserve real HOME; do not inspect owner state.

## Verification

- `cargo test -p ocean-daemon extension_registry::transaction::tests::a3a_ --locked -- --nocapture --test-threads=1`
- `cargo test -p ocean-daemon extension_registry:: --locked -- --nocapture --test-threads=1`
- `cargo test -p ocean-daemon extension_registry::mutation:: --locked` covers the
  change routes with a real supervisor and real child processes.
- `cargo test -p ocean-daemon --bin ocean-daemon acceptance --locked` runs the four
  modules of that name.
- `cargo test -p ocean-daemon --test extension_startup --locked` starts the real
  daemon with a malformed journal and without any extension, takes the example in
  `docs/examples/extensions/turn-counter/` from its install to its removal with the
  commands of `ocean-cli`, and looks for a bound secret in every file and log.
- Daemon all-target Clippy, test linking, workspace test compilation and the
  existing actual-source Windows reader check remain parent-owned checks.

## Child devlog Index

- None.
