//! Hashline patch data types and their wire-format display.
//!
//! A patch is one or more file **sections**. Each section names a path plus the
//! content-hash tag the edit is bound to, followed by verb ops whose line
//! numbers are 1-indexed positions into the (LF, un-stripped) file.
//!
//! Wire format (faithful to oh-my-pi `packages/hashline/src/format.ts`):
//!
//! ```text
//! [path/to/file.rs#1A2B]
//! SWAP 5.=7:
//! +replacement line one
//! +replacement line two
//! DEL 10
//! INS.POST 12:
//! +appended line
//! ```

use serde::{Deserialize, Serialize};
use std::fmt;

// ── Wire sigils / separators (single source of truth) ──────────────────────

/// File-section header opening delimiter.
pub const FILE_PREFIX: char = '[';
/// File-section header closing delimiter.
pub const FILE_SUFFIX: char = ']';
/// Separator between a hashline file path and its snapshot tag.
pub const FILE_HASH_SEP: char = '#';
/// Payload sigil for a literal body row.
pub const PAYLOAD_SIGIL: char = '+';
/// Separator between two line numbers in a range, e.g. `5.=10`.
pub const RANGE_SEP: &str = ".=";
/// Separator between a header verb/anchor and an optional body.
pub const HEADER_COLON: char = ':';

/// Verb keywords.
pub const KW_SWAP: &str = "SWAP";
pub const KW_DEL: &str = "DEL";
pub const KW_INS: &str = "INS";
pub const KW_INS_PRE: &str = "PRE";
pub const KW_INS_POST: &str = "POST";
pub const KW_INS_HEAD: &str = "HEAD";
pub const KW_INS_TAIL: &str = "TAIL";

// ── Types ──────────────────────────────────────────────────────────────────

/// Where an insert op lands relative to existing content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InsertPos {
    /// Insert before a concrete 1-indexed line (`INS.PRE N:`).
    Pre(usize),
    /// Insert after a concrete 1-indexed line (`INS.POST N:`).
    Post(usize),
    /// Insert at the start of the file (`INS.HEAD:`).
    Head,
    /// Insert at the end of the file (`INS.TAIL:`).
    Tail,
}

/// A single verb op within a section. Line numbers are 1-indexed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Op {
    /// Replace lines `start..=end` inclusive with `body`. `SWAP N.=M:`.
    Swap {
        start: usize,
        end: usize,
        body: Vec<String>,
    },
    /// Delete lines `start..=end` inclusive. `DEL N` / `DEL N.=M`.
    Del { start: usize, end: usize },
    /// Insert `body` at `pos`. `INS.PRE|POST|HEAD|TAIL:`.
    Ins { pos: InsertPos, body: Vec<String> },
}

impl Op {
    /// The inclusive 1-indexed anchor span `(start, end)` this op references
    /// (used for stale-mismatch context rendering and recovery remapping).
    /// `Head`/`Tail` inserts have no concrete anchor. Returned as a pair, not
    /// a per-line vector: a range op spans real lines, and materializing one
    /// entry per line lets an unvalidated `start.=end` (see
    /// [`crate::tokenizer`]) allocate an unbounded vector before any
    /// file-bounds check can run.
    pub fn anchor_span(&self) -> Option<(usize, usize)> {
        match self {
            Op::Swap { start, end, .. } | Op::Del { start, end } => Some((*start, *end)),
            Op::Ins { pos, .. } => match pos {
                InsertPos::Pre(l) | InsertPos::Post(l) => Some((*l, *l)),
                InsertPos::Head | InsertPos::Tail => None,
            },
        }
    }
}

/// One file section: a path, the content-hash tag the edit is bound to, and the
/// ordered ops to apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    pub path: String,
    pub expected_hash: String,
    pub ops: Vec<Op>,
}

/// A parsed patch: one or more file sections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Patch {
    pub sections: Vec<Section>,
}

// ── Display (round-trips through the parser) ────────────────────────────────

/// Format a section header line, e.g. `[src/foo.rs#1A2B]`.
pub fn format_header(path: &str, file_hash: &str) -> String {
    format!("{FILE_PREFIX}{path}{FILE_HASH_SEP}{file_hash}{FILE_SUFFIX}")
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Op::Swap { start, end, body } => {
                if start == end {
                    writeln!(f, "{KW_SWAP} {start}{HEADER_COLON}")?;
                } else {
                    writeln!(f, "{KW_SWAP} {start}{RANGE_SEP}{end}{HEADER_COLON}")?;
                }
                for line in body {
                    writeln!(f, "{PAYLOAD_SIGIL}{line}")?;
                }
                Ok(())
            }
            Op::Del { start, end } => {
                if start == end {
                    writeln!(f, "{KW_DEL} {start}")
                } else {
                    writeln!(f, "{KW_DEL} {start}{RANGE_SEP}{end}")
                }
            }
            Op::Ins { pos, body } => {
                match pos {
                    InsertPos::Pre(l) => writeln!(f, "{KW_INS}.{KW_INS_PRE} {l}{HEADER_COLON}")?,
                    InsertPos::Post(l) => writeln!(f, "{KW_INS}.{KW_INS_POST} {l}{HEADER_COLON}")?,
                    InsertPos::Head => writeln!(f, "{KW_INS}.{KW_INS_HEAD}{HEADER_COLON}")?,
                    InsertPos::Tail => writeln!(f, "{KW_INS}.{KW_INS_TAIL}{HEADER_COLON}")?,
                }
                for line in body {
                    writeln!(f, "{PAYLOAD_SIGIL}{line}")?;
                }
                Ok(())
            }
        }
    }
}

impl fmt::Display for Section {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{}", format_header(&self.path, &self.expected_hash))?;
        for op in &self.ops {
            write!(f, "{op}")?;
        }
        Ok(())
    }
}

impl fmt::Display for Patch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for section in &self.sections {
            write!(f, "{section}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn format_header_plain_path() {
        assert_eq!(format_header("src/foo.rs", "1A2B"), "[src/foo.rs#1A2B]");
    }

    #[test]
    fn format_header_path_with_spaces_is_not_quoted_or_escaped() {
        assert_eq!(
            format_header("my dir/some file.rs", "FFFF"),
            "[my dir/some file.rs#FFFF]"
        );
    }

    #[test]
    fn anchor_span_for_anchored_ops() {
        let swap = Op::Swap {
            start: 5,
            end: 7,
            body: vec![],
        };
        assert_eq!(swap.anchor_span(), Some((5, 7)));
        let del = Op::Del { start: 3, end: 3 };
        assert_eq!(del.anchor_span(), Some((3, 3)));
        let pre = Op::Ins {
            pos: InsertPos::Pre(9),
            body: vec![],
        };
        assert_eq!(pre.anchor_span(), Some((9, 9)));
        let post = Op::Ins {
            pos: InsertPos::Post(12),
            body: vec![],
        };
        assert_eq!(post.anchor_span(), Some((12, 12)));
    }

    #[test]
    fn anchor_span_is_none_without_anchor() {
        for pos in [InsertPos::Head, InsertPos::Tail] {
            let op = Op::Ins {
                pos,
                body: lines(&["x"]),
            };
            assert_eq!(op.anchor_span(), None);
        }
    }

    #[test]
    fn display_op_swap_single_line_and_range() {
        let single = Op::Swap {
            start: 4,
            end: 4,
            body: lines(&["a", "b"]),
        };
        assert_eq!(single.to_string(), "SWAP 4:\n+a\n+b\n");
        let range = Op::Swap {
            start: 5,
            end: 7,
            body: lines(&["new"]),
        };
        assert_eq!(range.to_string(), "SWAP 5.=7:\n+new\n");
    }

    #[test]
    fn display_op_del_single_line_and_range() {
        assert_eq!(Op::Del { start: 10, end: 10 }.to_string(), "DEL 10\n");
        assert_eq!(Op::Del { start: 2, end: 6 }.to_string(), "DEL 2.=6\n");
    }

    #[test]
    fn display_op_ins_each_position() {
        let ins = |pos| Op::Ins {
            pos,
            body: lines(&["l1", "l2"]),
        };
        assert_eq!(ins(InsertPos::Pre(3)).to_string(), "INS.PRE 3:\n+l1\n+l2\n");
        assert_eq!(
            ins(InsertPos::Post(12)).to_string(),
            "INS.POST 12:\n+l1\n+l2\n"
        );
        assert_eq!(ins(InsertPos::Head).to_string(), "INS.HEAD:\n+l1\n+l2\n");
        assert_eq!(ins(InsertPos::Tail).to_string(), "INS.TAIL:\n+l1\n+l2\n");
    }

    #[test]
    fn display_op_preserves_empty_and_sigil_prefixed_body_lines() {
        let op = Op::Ins {
            pos: InsertPos::Head,
            body: lines(&["", "+x"]),
        };
        assert_eq!(op.to_string(), "INS.HEAD:\n+\n++x\n");
        let empty = Op::Swap {
            start: 1,
            end: 1,
            body: vec![],
        };
        assert_eq!(empty.to_string(), "SWAP 1:\n");
    }

    #[test]
    fn display_section_header_then_ops() {
        let section = Section {
            path: "a b.rs".to_string(),
            expected_hash: "1A2B".to_string(),
            ops: vec![
                Op::Swap {
                    start: 5,
                    end: 7,
                    body: lines(&["r1", "r2"]),
                },
                Op::Del { start: 10, end: 10 },
                Op::Ins {
                    pos: InsertPos::Post(12),
                    body: lines(&["tail"]),
                },
            ],
        };
        assert_eq!(
            section.to_string(),
            "[a b.rs#1A2B]\nSWAP 5.=7:\n+r1\n+r2\nDEL 10\nINS.POST 12:\n+tail\n"
        );
        let no_ops = Section {
            path: "x.rs".to_string(),
            expected_hash: "0000".to_string(),
            ops: vec![],
        };
        assert_eq!(no_ops.to_string(), "[x.rs#0000]\n");
    }

    #[test]
    fn display_patch_concatenates_sections_and_empty_is_blank() {
        let patch = Patch {
            sections: vec![
                Section {
                    path: "a.rs".to_string(),
                    expected_hash: "AAAA".to_string(),
                    ops: vec![Op::Del { start: 1, end: 2 }],
                },
                Section {
                    path: "b.rs".to_string(),
                    expected_hash: "BBBB".to_string(),
                    ops: vec![Op::Ins {
                        pos: InsertPos::Tail,
                        body: lines(&["z"]),
                    }],
                },
            ],
        };
        assert_eq!(
            patch.to_string(),
            "[a.rs#AAAA]\nDEL 1.=2\n[b.rs#BBBB]\nINS.TAIL:\n+z\n"
        );
        assert_eq!(Patch { sections: vec![] }.to_string(), "");
    }
}
