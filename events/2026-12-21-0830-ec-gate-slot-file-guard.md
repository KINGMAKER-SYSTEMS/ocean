time: 2026-12-21 08:30 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: fix + test
area: Ocean OS local model gate (ocean-protocol providers/openai.rs)

From the independent gate-heal review (finding 1): the gate's exclusion lives
on the slot file, so a slot file removed while held lets the next turn in
beside the holder. Two guards:
1. Taking a slot marks its file as just used (mtime), so an age-based temp
   cleaner (macOS per-user $TMPDIR, systemd-tmpfiles) does not remove a file
   that was idle for days and is now held for a turn.
2. After locking, the gate checks the path still names the file it locked
   (dev + inode). A file removed or replaced between open and lock is skipped.
Still not covered: someone deleting the gate directory by hand during a turn.
Operators who clean it must check `lsof` first, or set OCEAN_LOCAL_GATE_DIR
outside temp.
Finding 2: the permission-error test now skips with a message under root,
where no error can be injected.

Validation: `taking_a_slot_marks_its_lock_file_as_just_used` (red: slot file
still 10 days old; green) and `a_lock_on_a_removed_slot_file_is_not_held` (red
with a stub; green). `cargo test -p ocean-protocol` all pass (335 unit + all
integration incl. contention, cross-process, first-token); clippy clean apart
from known prompt_capture_env.rs:51; daemon check rc 0; docs-check PASS.
