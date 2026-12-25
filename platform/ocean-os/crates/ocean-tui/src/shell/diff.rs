//! Edit-preview **diff cards** — the OMP `Diff.diffWords` rendering ported to
//! ratatui (docs/specs/2026-07-03-omp-port-map.md, Slice 4) — and the patches
//! of `/diff` and of the editor, which get the same rows.
//!
//! When a tool call is an edit tool the chat surface renders its card as a diff
//! instead of raw output. This module owns the *pure* classification — args →
//! a `Vec<DiffRow>` — so the rendering in `components::chat` stays a thin,
//! theme-coloured projection and the interesting logic is unit-testable without
//! a terminal.
//!
//! Two shapes of edit tool are recognised:
//!  * `edit` / `write` — args carry `old_string` / `new_string` (a `write` is a
//!    whole-file replace, so `old_string` defaults to empty). We run a
//!    [`similar`] line diff and, for a replaced line *pair* that stays similar,
//!    a word-level diff whose changed runs are flagged for `Modifier::REVERSED`.
//!  * `hashline_edit` — the `patch` arg is already line-op formatted
//!    (`SWAP`/`DEL`/`INS…` headers + `+`-sigil body rows). We render the header
//!    rows dim and the `+` body rows as additions, without re-diffing.
//!
//! Everything here is defensive: malformed / missing args return `None` so the
//! caller falls back to the plain tool card, and nothing indexes unchecked.

use std::time::Duration;

use serde_json::Value;
use similar::{ChangeTag, DiffTag, TextDiff};

/// The role of a diff row, which the renderer maps to a gutter sigil + colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiffKind {
    /// Unchanged context line (dim, no gutter sigil).
    Context,
    /// Removed line (`-` gutter, red-tinted).
    Del,
    /// Added line (`+` gutter, green-tinted).
    Add,
    /// A hashline op header (`SWAP 5.=7` / `DEL 10` …) — dim, set-off.
    Header,
}

/// One span of a diff row. `changed` marks a word-level intra-line difference,
/// which the renderer paints with `Modifier::REVERSED` (SGR inverse).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffSeg {
    pub text: String,
    pub changed: bool,
}

impl DiffSeg {
    fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            changed: false,
        }
    }
    fn changed(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            changed: true,
        }
    }
}

/// One rendered diff row: a kind (gutter/colour) plus the styled segments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffRow {
    pub kind: DiffKind,
    pub segs: Vec<DiffSeg>,
}

impl DiffRow {
    fn simple(kind: DiffKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            segs: vec![DiffSeg::plain(text)],
        }
    }
}

/// Below this word-similarity ratio a replaced line pair is treated as two
/// unrelated lines (plain del + add) rather than a word-level edit — mirrors
/// OMP's "don't inverse-highlight a wholesale rewrite" heuristic.
const WORD_SIMILARITY_FLOOR: f32 = 0.5;

/// Longer pairs, as in minified files, take too long to compare word by word.
const WORD_DIFF_MAX_BYTES: usize = 4_000;

/// After this time a comparison of files settles for more changed lines than needed.
const LONGEST_DIFF: Duration = Duration::from_secs(1);

/// Names this module renders as a diff card. Anything else → plain card.
pub(crate) fn is_edit_tool(name: &str) -> bool {
    matches!(name, "edit" | "hashline_edit" | "write")
}

/// Classify an edit tool's args into diff rows, or `None` to fall back to the
/// plain card (unknown tool, missing/wrong-typed args, nothing to show).
pub(crate) fn edit_tool_diff(name: &str, args: &Value) -> Option<Vec<DiffRow>> {
    match name {
        "hashline_edit" => {
            let patch = args.get("patch").and_then(Value::as_str)?;
            let rows = hashline_rows(patch);
            (!rows.is_empty()).then_some(rows)
        }
        "edit" | "write" => {
            // `write` is a whole-file replace: no `old_string` ⇒ pure addition.
            let old = args.get("old_string").and_then(Value::as_str).unwrap_or("");
            let new = args
                .get("new_string")
                .or_else(|| args.get("content"))
                .and_then(Value::as_str)?;
            let rows = string_rows(old, new);
            (!rows.is_empty()).then_some(rows)
        }
        _ => None,
    }
}

/// Line diff `old` → `new`, upgrading similar replaced pairs to word-level.
pub(crate) fn string_rows(old: &str, new: &str) -> Vec<DiffRow> {
    let diff = TextDiff::from_lines(old, new);
    let olds = diff.old_slices();
    let news = diff.new_slices();
    let mut rows: Vec<DiffRow> = Vec::new();

    for op in diff.ops() {
        match op.tag() {
            DiffTag::Equal => {
                for s in &olds[op.old_range()] {
                    rows.push(DiffRow::simple(DiffKind::Context, trim_eol(s)));
                }
            }
            DiffTag::Delete => {
                for s in &olds[op.old_range()] {
                    rows.push(DiffRow::simple(DiffKind::Del, trim_eol(s)));
                }
            }
            DiffTag::Insert => {
                for s in &news[op.new_range()] {
                    rows.push(DiffRow::simple(DiffKind::Add, trim_eol(s)));
                }
            }
            DiffTag::Replace => {
                let od = &olds[op.old_range()];
                let nw = &news[op.new_range()];
                rows.extend(replace_rows(od, nw));
            }
        }
    }
    rows
}

/// Render a replaced region. Paired del/add lines that stay word-similar get an
/// intra-line word diff (REVERSED changed runs); the rest render as plain
/// del-then-add rows. All removed lines are emitted before all added lines so
/// the card reads as a hunk, not interleaved.
fn replace_rows(old: &[&str], new: &[&str]) -> Vec<DiffRow> {
    let mut del_rows: Vec<DiffRow> = Vec::new();
    let mut add_rows: Vec<DiffRow> = Vec::new();
    let pairs = old.len().min(new.len());

    for i in 0..pairs {
        let o = trim_eol(old[i]);
        let n = trim_eol(new[i]);
        match word_segments(o, n) {
            Some((dsegs, asegs)) => {
                del_rows.push(DiffRow {
                    kind: DiffKind::Del,
                    segs: dsegs,
                });
                add_rows.push(DiffRow {
                    kind: DiffKind::Add,
                    segs: asegs,
                });
            }
            None => {
                del_rows.push(DiffRow::simple(DiffKind::Del, o));
                add_rows.push(DiffRow::simple(DiffKind::Add, n));
            }
        }
    }
    // Unpaired remainder (line counts differ): trailing dels or adds.
    for s in old.iter().skip(pairs) {
        del_rows.push(DiffRow::simple(DiffKind::Del, trim_eol(s)));
    }
    for s in new.iter().skip(pairs) {
        add_rows.push(DiffRow::simple(DiffKind::Add, trim_eol(s)));
    }
    del_rows.extend(add_rows);
    del_rows
}

/// Word-level diff of a del/add line pair. Returns `(del_segs, add_segs)` with
/// changed runs flagged, or `None` when the pair is too dissimilar to be a
/// meaningful intra-line edit, or too long (caller falls back to plain rows).
fn word_segments(del: &str, add: &str) -> Option<(Vec<DiffSeg>, Vec<DiffSeg>)> {
    if del == add {
        return None; // identical — no intra-line highlight to show
    }
    if del.len() + add.len() > WORD_DIFF_MAX_BYTES {
        return None;
    }
    let wd = TextDiff::from_words(del, add);
    if wd.ratio() < WORD_SIMILARITY_FLOOR {
        return None;
    }
    let mut dsegs: Vec<DiffSeg> = Vec::new();
    let mut asegs: Vec<DiffSeg> = Vec::new();
    for ch in wd.iter_all_changes() {
        let v = ch.value();
        match ch.tag() {
            ChangeTag::Equal => {
                push_seg(&mut dsegs, DiffSeg::plain(v));
                push_seg(&mut asegs, DiffSeg::plain(v));
            }
            ChangeTag::Delete => push_seg(&mut dsegs, DiffSeg::changed(v)),
            ChangeTag::Insert => push_seg(&mut asegs, DiffSeg::changed(v)),
        }
    }
    Some((dsegs, asegs))
}

/// Append a segment, coalescing with the previous one when the `changed` flag
/// matches (keeps span counts low and REVERSED runs contiguous).
fn push_seg(segs: &mut Vec<DiffSeg>, seg: DiffSeg) {
    if seg.text.is_empty() {
        return;
    }
    if let Some(last) = segs.last_mut() {
        if last.changed == seg.changed {
            last.text.push_str(&seg.text);
            return;
        }
    }
    segs.push(seg);
}

/// Only the lines that differ between two files, each change with three lines around it.
pub(crate) fn changed_rows(old: &str, new: &str) -> Vec<DiffRow> {
    let diff = TextDiff::configure()
        .timeout(LONGEST_DIFF)
        .diff_lines(old, new);
    patch_rows(&diff.unified_diff().to_string())
}

/// Render the hunks of a unified diff. Its `@@` lines and remarks become
/// headers, and lines that replace others are compared word by word.
pub(crate) fn patch_rows(patch: &str) -> Vec<DiffRow> {
    let mut rows = Vec::new();
    let (mut old, mut new) = (Vec::new(), Vec::new());
    for line in patch.lines() {
        if let Some(added) = line.strip_prefix('+') {
            new.push(added);
            continue;
        }
        let removed = line.strip_prefix('-');
        if removed.is_none() || !new.is_empty() {
            rows.append(&mut replace_rows(&old, &new));
            old.clear();
            new.clear();
        }
        if let Some(removed) = removed {
            old.push(removed);
        } else if let Some(same) = line.strip_prefix(' ') {
            rows.push(DiffRow::simple(DiffKind::Context, same));
        } else {
            rows.push(DiffRow::simple(DiffKind::Header, line));
        }
    }
    rows.append(&mut replace_rows(&old, &new));
    rows
}

/// Render a hashline patch body: `[path#tag]` and `SWAP/DEL/INS…` headers dim,
/// `+`-sigil rows as additions, anything else as context. No re-diffing — the
/// patch is already an edit script.
pub(crate) fn hashline_rows(patch: &str) -> Vec<DiffRow> {
    let mut rows: Vec<DiffRow> = Vec::new();
    for raw in patch.split('\n') {
        let line = raw.trim_end_matches('\r');
        let t = line.trim_start();
        if t.is_empty() {
            continue;
        }
        if let Some(body) = t.strip_prefix('+') {
            rows.push(DiffRow::simple(DiffKind::Add, body));
        } else if is_hashline_header(t) {
            rows.push(DiffRow::simple(DiffKind::Header, t));
        } else {
            rows.push(DiffRow::simple(DiffKind::Context, line));
        }
    }
    rows
}

/// A hashline header row: a `[…]` file-section line or a verb line
/// (`SWAP`/`DEL`/`INS…`). Deletions in hashline have no body, so a `DEL` header
/// *is* the removal signal.
fn is_hashline_header(t: &str) -> bool {
    if t.starts_with('[') {
        return true;
    }
    const VERBS: &[&str] = &["SWAP", "DEL", "INS"];
    VERBS.iter().any(|v| {
        t.strip_prefix(v)
            .map(|rest| rest.is_empty() || rest.starts_with(|c: char| !c.is_alphanumeric()))
            .unwrap_or(false)
    })
}

/// Strip a single trailing `\n`/`\r\n` for display (similar's line slices keep
/// their terminator).
fn trim_eol(s: &str) -> &str {
    s.strip_suffix('\n')
        .map(|s| s.strip_suffix('\r').unwrap_or(s))
        .unwrap_or(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn kinds(rows: &[DiffRow]) -> Vec<DiffKind> {
        rows.iter().map(|r| r.kind).collect()
    }
    fn text(row: &DiffRow) -> String {
        row.segs.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn single_line_change_is_word_paired() {
        let rows = string_rows("let x = 1;\n", "let x = 2;\n");
        // One del + one add, both word-segmented.
        assert_eq!(kinds(&rows), vec![DiffKind::Del, DiffKind::Add]);
        // The `1` / `2` token is the only changed run.
        let del = &rows[0];
        let add = &rows[1];
        assert!(del.segs.iter().any(|s| s.changed && s.text.contains('1')));
        assert!(add.segs.iter().any(|s| s.changed && s.text.contains('2')));
        // The shared prefix is NOT flagged changed.
        assert!(del
            .segs
            .iter()
            .any(|s| !s.changed && s.text.contains("let x")));
    }

    #[test]
    fn context_lines_are_preserved_around_a_change() {
        let old = "a\nb\nc\n";
        let new = "a\nB\nc\n";
        let rows = string_rows(old, new);
        assert_eq!(
            kinds(&rows),
            vec![
                DiffKind::Context,
                DiffKind::Del,
                DiffKind::Add,
                DiffKind::Context
            ]
        );
        assert_eq!(text(&rows[0]), "a");
        assert_eq!(text(&rows[3]), "c");
    }

    #[test]
    fn dissimilar_pair_is_not_word_flagged() {
        // A wholesale rewrite: no shared words → plain del + add, nothing changed-flagged
        // beyond the whole line.
        let rows = string_rows("the quick brown fox\n", "zzz\n");
        assert_eq!(kinds(&rows), vec![DiffKind::Del, DiffKind::Add]);
        // Below the similarity floor → single plain seg per row (no partial highlight).
        assert!(rows[0].segs.iter().all(|s| !s.changed));
        assert!(rows[1].segs.iter().all(|s| !s.changed));
    }

    #[test]
    fn pure_insertion_and_deletion() {
        let rows = string_rows("keep\n", "keep\nadded\n");
        assert_eq!(kinds(&rows), vec![DiffKind::Context, DiffKind::Add]);
        let rows = string_rows("keep\ngone\n", "keep\n");
        assert_eq!(kinds(&rows), vec![DiffKind::Context, DiffKind::Del]);
    }

    #[test]
    fn write_tool_is_all_additions() {
        let rows = edit_tool_diff("write", &json!({ "content": "line one\nline two\n" })).unwrap();
        assert_eq!(kinds(&rows), vec![DiffKind::Add, DiffKind::Add]);
    }

    #[test]
    fn edit_tool_uses_old_and_new_string() {
        let rows = edit_tool_diff(
            "edit",
            &json!({ "old_string": "foo = 1\n", "new_string": "foo = 2\n" }),
        )
        .unwrap();
        assert_eq!(kinds(&rows), vec![DiffKind::Del, DiffKind::Add]);
    }

    #[test]
    fn malformed_args_fall_back_to_none() {
        // edit without new_string → None (plain card).
        assert!(edit_tool_diff("edit", &json!({ "old_string": "x" })).is_none());
        // hashline_edit without a string patch → None.
        assert!(edit_tool_diff("hashline_edit", &json!({ "patch": 42 })).is_none());
        // Unknown tool → None.
        assert!(edit_tool_diff("bash", &json!({ "command": "ls" })).is_none());
        // Non-object args never panic.
        assert!(edit_tool_diff("edit", &json!("nope")).is_none());
    }

    #[test]
    fn identical_strings_yield_only_context() {
        let rows = string_rows("same\n", "same\n");
        assert_eq!(kinds(&rows), vec![DiffKind::Context]);
    }

    #[test]
    fn hashline_patch_classifies_headers_and_bodies() {
        let patch = "[src/main.rs#1A2B]\nSWAP 5.=7:\n+let x = 1;\n+let y = 2;\nDEL 10";
        let rows = hashline_rows(patch);
        assert_eq!(
            kinds(&rows),
            vec![
                DiffKind::Header, // [src/main.rs#1A2B]
                DiffKind::Header, // SWAP 5.=7:
                DiffKind::Add,    // +let x = 1;
                DiffKind::Add,    // +let y = 2;
                DiffKind::Header, // DEL 10
            ]
        );
        assert_eq!(text(&rows[2]), "let x = 1;");
    }

    #[test]
    fn hashline_ins_header_is_recognised() {
        let rows = hashline_rows("INS.POST 12:\n+appended");
        assert_eq!(kinds(&rows), vec![DiffKind::Header, DiffKind::Add]);
    }

    #[test]
    fn is_edit_tool_gate() {
        assert!(is_edit_tool("edit"));
        assert!(is_edit_tool("hashline_edit"));
        assert!(is_edit_tool("write"));
        assert!(!is_edit_tool("bash"));
    }

    #[test]
    fn push_seg_drops_empty_text() {
        let mut segs: Vec<DiffSeg> = Vec::new();
        push_seg(&mut segs, DiffSeg::plain(""));
        assert!(segs.is_empty());
        push_seg(&mut segs, DiffSeg::changed(""));
        assert!(segs.is_empty());
    }

    #[test]
    fn push_seg_coalesces_matching_changed_flags() {
        let mut segs: Vec<DiffSeg> = Vec::new();
        // Two plain segs coalesce into one.
        push_seg(&mut segs, DiffSeg::plain("ab"));
        push_seg(&mut segs, DiffSeg::plain("cd"));
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].text, "abcd");
        assert!(!segs[0].changed);
        // changed + changed coalesces too.
        push_seg(&mut segs, DiffSeg::changed("ef"));
        push_seg(&mut segs, DiffSeg::changed("gh"));
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[1].text, "efgh");
        assert!(segs[1].changed);
    }

    #[test]
    fn push_seg_keeps_plain_and_changed_separate() {
        let mut segs: Vec<DiffSeg> = Vec::new();
        // Plain then changed stays two segs.
        push_seg(&mut segs, DiffSeg::plain("ab"));
        push_seg(&mut segs, DiffSeg::changed("cd"));
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].text, "ab");
        assert!(!segs[0].changed);
        assert_eq!(segs[1].text, "cd");
        assert!(segs[1].changed);
    }

    #[test]
    fn hashline_header_requires_file_section_or_verb_boundary() {
        // File-section lines.
        assert!(is_hashline_header("[src/a.rs#1a2b]"));
        // Verb lines: bare verbs or a non-alphanumeric boundary after the verb.
        for t in ["SWAP", "DEL", "INS", "SWAP 3", "DEL:", "INS.after"] {
            assert!(is_hashline_header(t), "{t:?} should be a header");
        }
        // Words that merely start with a verb, lowercase verbs, unrelated text.
        for t in ["SWAPPED", "DELETE", "INSERT", "del", "foo"] {
            assert!(!is_hashline_header(t), "{t:?} should not be a header");
        }
    }

    #[test]
    fn trim_eol_strips_a_single_terminator() {
        assert_eq!(trim_eol("a\n"), "a");
        assert_eq!(trim_eol("a\r\n"), "a");
        assert_eq!(trim_eol("a"), "a");
        // Only one terminator is stripped; a lone \r is left as-is.
        assert_eq!(trim_eol("a\n\n"), "a\n");
        assert_eq!(trim_eol("a\r"), "a\r");
        assert_eq!(trim_eol(""), "");
    }

    #[test]
    fn word_segments_identical_pair_is_none() {
        // Identical lines have no intra-line highlight to show.
        assert!(word_segments("let x = 1;", "let x = 1;").is_none());
        assert!(word_segments("", "").is_none());
    }

    #[test]
    fn word_segments_dissimilar_pair_is_none() {
        // No shared words → ratio below WORD_SIMILARITY_FLOOR (0.5), so the
        // pair is too dissimilar for a meaningful intra-line edit.
        let del = "the quick brown fox jumps over the lazy dog";
        let add = "completely unrelated zebra quantum physics equation";
        assert!(word_segments(del, add).is_none());
    }

    #[test]
    fn word_segments_one_word_change_flags_only_that_word() {
        let del = "let x = 1;";
        let add = "let x = 2;";
        let (dsegs, asegs) = word_segments(del, add).expect("similar pair segments");

        // Concatenating each side's segment text reproduces the original line.
        let joined_del: String = dsegs.iter().map(|s| s.text.as_str()).collect();
        let joined_add: String = asegs.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(joined_del, del);
        assert_eq!(joined_add, add);

        // Only the changed word is flagged on each side. similar's word mode
        // splits on whitespace only, so the trailing `;` rides with the token.
        let del_changed: Vec<&str> = dsegs
            .iter()
            .filter(|s| s.changed)
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(del_changed, vec!["1;"]);
        let add_changed: Vec<&str> = asegs
            .iter()
            .filter(|s| s.changed)
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(add_changed, vec!["2;"]);

        // The shared prefix stays unflagged on both sides.
        assert!(dsegs.iter().any(|s| !s.changed && s.text.contains("let x")));
        assert!(asegs.iter().any(|s| !s.changed && s.text.contains("let x")));
    }

    fn plain(kind: DiffKind, t: &str) -> DiffRow {
        DiffRow::simple(kind, t)
    }

    #[test]
    fn replace_rows_pairs_equal_lengths_and_emits_dels_before_adds() {
        let rows = replace_rows(
            &["alpha beta\n", "gamma delta\n"],
            &["one two\n", "three four\n"],
        );
        assert_eq!(
            rows,
            vec![
                plain(DiffKind::Del, "alpha beta"),
                plain(DiffKind::Del, "gamma delta"),
                plain(DiffKind::Add, "one two"),
                plain(DiffKind::Add, "three four"),
            ]
        );
    }

    #[test]
    fn replace_rows_highlights_words_in_similar_pairs() {
        let rows = replace_rows(&["let value = 1"], &["let value = 2"]);
        assert_eq!(kinds(&rows), vec![DiffKind::Del, DiffKind::Add]);
        assert_eq!(
            rows[0].segs,
            vec![DiffSeg::plain("let value = "), DiffSeg::changed("1")]
        );
        assert_eq!(
            rows[1].segs,
            vec![DiffSeg::plain("let value = "), DiffSeg::changed("2")]
        );
    }

    #[test]
    fn replace_rows_keeps_extra_deletions_after_the_paired_ones() {
        let rows = replace_rows(&["alpha beta", "second", "third\n"], &["one two"]);
        assert_eq!(
            rows,
            vec![
                plain(DiffKind::Del, "alpha beta"),
                plain(DiffKind::Del, "second"),
                plain(DiffKind::Del, "third"),
                plain(DiffKind::Add, "one two"),
            ]
        );
    }

    #[test]
    fn replace_rows_keeps_extra_additions_after_the_paired_ones() {
        let rows = replace_rows(&["alpha beta"], &["one two", "second", "third\r\n"]);
        assert_eq!(
            rows,
            vec![
                plain(DiffKind::Del, "alpha beta"),
                plain(DiffKind::Add, "one two"),
                plain(DiffKind::Add, "second"),
                plain(DiffKind::Add, "third"),
            ]
        );
    }

    #[test]
    fn a_patch_keeps_its_order_and_marks_the_words_that_changed() {
        let rows = patch_rows(
            "@@ -1,4 +1,4 @@ fn main\n keep\n-let a = 1;\n-gone\n+let a = 2;\n-last\n+end\n\\ No newline at end of file\n",
        );
        let shown: Vec<_> = rows.iter().map(|row| (row.kind, text(row))).collect();
        assert_eq!(
            shown,
            [
                (DiffKind::Header, "@@ -1,4 +1,4 @@ fn main"),
                (DiffKind::Context, "keep"),
                (DiffKind::Del, "let a = 1;"),
                (DiffKind::Del, "gone"),
                (DiffKind::Add, "let a = 2;"),
                (DiffKind::Del, "last"),
                (DiffKind::Add, "end"),
                (DiffKind::Header, "\\ No newline at end of file"),
            ]
            .map(|(kind, text)| (kind, text.to_string()))
        );
        assert_eq!(rows[2].segs.last(), Some(&DiffSeg::changed("1;")));
        assert_eq!(rows[4].segs.last(), Some(&DiffSeg::changed("2;")));
        assert!(patch_rows("").is_empty());
    }

    #[test]
    fn a_very_long_pair_is_not_compared_word_by_word() {
        let line = "word ".repeat(WORD_DIFF_MAX_BYTES / 10);
        assert!(word_segments(&line, line.trim_end()).is_some());
        assert_eq!(word_segments(&line, &format!("{line}x")), None);
    }

    #[test]
    fn replace_rows_handles_empty_slices() {
        assert!(replace_rows(&[], &[]).is_empty());
        assert_eq!(
            replace_rows(&["gone\n"], &[]),
            vec![plain(DiffKind::Del, "gone")]
        );
        assert_eq!(
            replace_rows(&[], &["new\n"]),
            vec![plain(DiffKind::Add, "new")]
        );
    }

    #[test]
    fn word_segments_marks_only_the_changed_words_inline() {
        let (del, add) =
            word_segments("the quick brown fox", "the quick red fox").expect("similar");
        assert_eq!(
            del,
            vec![
                DiffSeg::plain("the quick "),
                DiffSeg::changed("brown"),
                DiffSeg::plain(" fox"),
            ]
        );
        assert_eq!(
            add,
            vec![
                DiffSeg::plain("the quick "),
                DiffSeg::changed("red"),
                DiffSeg::plain(" fox"),
            ]
        );
    }

    #[test]
    fn word_segments_falls_back_for_identical_or_dissimilar_lines() {
        assert_eq!(word_segments("same line", "same line"), None);
        assert_eq!(word_segments("alpha beta gamma", "one two three"), None);
        assert_eq!(word_segments("", "something"), None);
    }
}
