# ocean-memory — Scoped Durable Memory

## Purpose

Own typed provenance-bearing SQLite memory, operator, project and admitted Room
partitions, and schema compatibility.

## Ownership

- Scope: `crates/ocean-memory/`; parent contracts: `../../AGENTS.md` and
  `../AGENTS.md`.
- `src/lib.rs` owns memory vocabulary, scoped store authority and migration.
- `src/lifecycle.rs` owns text retention and explicit-ID edits in one scope.
- `src/notes.rs` owns which notes a chat can use (`NoteReach`), finding them, and
  saving one only once. `src/notes/list.rs` has the owner's view of them: a list to
  search, and forgetting one of it. `src/notes/lessons.rs` keeps what a job learned
  until its work is merged.
- `src/text_index.rs` owns the table of words that a search uses.
- `src/bin/ocean-memory-rollback.rs` owns the explicit offline legacy rollback
  command; it is not a daemon startup or installation hook.

## Local Contracts

- Legacy `MemoryStore` APIs operate only in `operator:v1`. Operator IDs remain
  globally unique across owners; Room logical IDs are namespaced by partition
  and owner. Every read, list, count, search, write and delete retains that scope.
- The runtime binds the project partition using the project's UUID, registered or
  that of a Git repository. Project, operator and Room partitions each have their own owner-scoped
  sequence. The offline rollback archives both project and Room rows.
- A Room partition is minted only from typed `RoomMemoryAdmission` evidence,
  with exact UTF-8 byte-length key encoding and the fixed shared Room owner.
  Opaque scopes expose no caller-selected partition or Room setter. Disabled
  scope refuses all operations without mutation.
- Migration preserves operator rows, existing Room rows and monotonic sequence
  state across reopen. Ambiguous operator IDs fail closed before rebuilding;
  no error may silently merge or discard memories.
- A binary-only downgrade to a pre-partition memory implementation is unsafe:
  its unscoped queries can expose Room rows. `prepare_legacy_rollback` archives
  non-operator rows and restores the old single-ID schema transactionally;
  upgrading rehydrates the archive. The command requires `--offline-confirm`,
  an absolute existing regular database file, and every database user stopped.
- `NoteReach` lists the shelves whose notes a chat can use, and only this crate makes
  one. A Room's has that Room alone. A project's has the project, those that the chat's
  place used before, and the operator's own.
- What a chat that stays on its owner's own computers saves or changes, and a lesson of
  such a job, has `local_only` in its body, because a chat on a hosted model would send it
  there. The reach says which kind of chat it is (`for_local_chat`), nothing else does. A
  query for a chat must filter with `may_have`; only the owner's list shows all. An older
  Ocean does not know the mark.
- `memory_homes` says which projects the chats of a place have used. When the place
  comes to another project, it keeps the notes that it could use so far (`until_seq`),
  and no others: not later ones of the project that it left, and nothing for the other
  places of the one that it came to. The caller names the place, and all chats with one
  name must have the same project at any time: otherwise two projects read each other's
  notes, each time a chat of the other one comes. `keep_reach` is for chats that get
  another name for their place.
- `memories_before_places` is the last number that each project had when the store of an
  older Ocean was first opened. `add_older` lets a chat use a project up to there and
  writes nothing. The table is made and filled by one statement: never fill it again,
  because that would hand over newer notes of a project that is not the chat's.
- `memory_text` is an FTS5 table that triggers on `memories` keep, so that an older
  Ocean, which writes to `memories` only, keeps it too. It holds the text of live notes
  and is made again when a trigger is missing. Never join it by `rowid`. It is set to
  delete the words of a forgotten note at once. The legacy rollback drops it.
- A search counts how many different words of the question a note has; the project
  comes before the operator's own among equals. A note that nobody has found or been
  told for 180 days (`memory_uses`), or that names a file that is gone, comes last with
  a `Doubt`. Only files that a note of a project names with their folder are looked for:
  the chats of a Room or of the operator work in different folders. This crate never looks
  for one: the disk may not answer, and whoever waits for it must not hold the store. So
  `find_notes` returns `Candidates`, the caller lets `Candidates::gone` ask for their files
  without the store, and `take_notes` gets those that are gone. `keep_lessons` takes the
  files the same way.
- The owner's list has all notes but those of the Rooms, and `forget_listed` finds a
  note in that list only. Its search also takes a part of a word, because somebody is
  still typing, and it is no use of a note: it does not touch `memory_uses`.
- The same text is not saved twice, and one that shares four fifths of its words with
  another names that one instead. Only a chat that may leave saves again what a local one
  has saved: it must not hear of that.
- A lesson is a row of the job's project whose history begins with the event `lesson`
  and the job's chat. Until the merge it is `asserted` and has a `deleted_at`, so no
  query finds it, an older Ocean's neither: never give it to anybody some other way.
  `settle_lessons` alone makes it `verified` and found, or `stale` and hidden, and the
  last call counts. It leaves alone what has a row in `memory_changes`, because somebody
  edited or forgot it. One that says what the project or the operator has already stays
  hidden, until the lesson that it repeats is taken back. A job without a project keeps
  none.
- `SCHEMA_VERSION` is `user_version` of `memory.sqlite`. Raise it only when an
  older Ocean cannot read the data, because that Ocean then refuses to start.
- Edits compare the expected revision under an immediate transaction. Legacy
  live rows start at revision 1. Edit revisions and the latest operation's
  session UUID and time live in one metadata row per edited fact. Retention
  records the originating session UUID in claim history. Edits preserve the
  original sequence. Invalidation hides a fact, and forget clears its stored
  text, evidence and history while preserving a tombstone and latest metadata.
  A forgotten fact may still appear in previous transcripts or backups.
- Explicit text retention and updates refuse recognizable raw credentials,
  including common token formats, labeled values and private key material.
  Free text can contain unlabeled secrets, and memory writes are distinct from
  normal session transcript persistence.
  New tool-facing facts are limited to 4,000 characters.

## Work Guidance

- Preserve ordinary operator-memory behavior.
- Use isolated temporary databases for migration and rollback fixtures. Never
  run fixture commands or the offline utility against an operator database.
- Keep cross-room, owner, disabled-scope, reopen and rollback fixtures with the
  persistence implementation; schema changes require their regression proof.

## Verification

- `cargo test -p ocean-memory --locked`
- Page bounds and claim status text conversion can be checked directly with
  the `clamp_page_limit` and `trust_` test filters.
- Search, places and saving once: `cargo test -p ocean-memory --locked notes`.
  `src/notes/questions.txt` has 20 invented questions; 16 must find their note among
  the first five.
- Fact text validation boundaries: `cargo test -p ocean-memory --locked validate_text`
- `cargo clippy -p ocean-memory --all-targets --locked -- -D warnings`
- `cargo check --workspace --tests --locked` for dependent consumers.

## Child devlog Index

No child boundaries defined within `ocean-memory/` at this time.
