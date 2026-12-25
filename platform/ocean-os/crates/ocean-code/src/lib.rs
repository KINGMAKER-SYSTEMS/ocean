//! What a Git repository defines, kept once per file content, and the code that a
//! task names.
//!
//! An [`Index`] belongs to a repository with all its worktrees. It lists the
//! [`Files`] of one of them, or of a commit, and makes the [`Pack`] for a task.
//! Everything here blocks: call it from a thread that may, never from a future.

use std::time::Duration;

mod git;
mod index;
mod pack;
mod task;

pub use index::{remove_unused, Files, Index};
pub use pack::{Excerpt, Pack, Task, Times};

/// How long a turn waits for its pack, from the first look at the repository.
pub const PACK_TIME_LIMIT: Duration = Duration::from_millis(300);
