//! Runtime-owned metadata for bounded tool output (TH02, issue #516).
//!
//! Mechanism ported from Oh My Pi's `tools/output-meta.ts` (the `TruncationMeta`
//! shape and `formatTruncationMetaNotice` footer) and
//! `session/streaming-output.ts` (`TruncationResult`, `truncateMiddle`) at the
//! audited donor revision recorded in `platform/ocean-os/CREDITS.md`. Reimplemented
//! in Ocean-owned Rust; no donor source was copied verbatim. MIT notice:
//! `platform/ocean-os/NOTICE.md#oh-my-pi`.
//!
//! Every bounded tool result carries an [`OutputMeta`]: completeness, which
//! side(s) of the output were omitted, the exact ranges shown (with an explicit
//! unit and indexing convention), known totals, the next offset when the window
//! can advance, and either the artifact holding the full output or an explicit
//! reason recovery is unavailable. Capture failure — the producer lost bytes
//! before the model ever saw them — is reported separately from preview
//! truncation, which only bounds the transcript copy of a fully retained output.
//!
//! Two projections of one contract:
//! - [`OutputMeta::details`] is the structured live detail attached to the
//!   `ToolExecutionEnd` event. It never claims truncated output was complete.
//! - [`OutputMeta::footer`] is the concise model-visible continuation or
//!   recovery line. It always fits the agent loop's transcript cap, so the cap
//!   can never eat the recovery handle.
//!
//! Line ranges are half-open over 1-based lines ([`str::lines`] semantics): a
//! window keeping lines `a..=b` is `Range { start: a, end: b + 1 }`, so one
//! displayed line is `1..2` (one line, shown as `1`) and only a window that
//! keeps nothing has `start == end` (shown as `none`).

use serde::Serialize;

use crate::types::AgentToolResult;

/// Which part of the source output the shown window keeps. `Tail` and `Middle`
/// omit the start (and, for `Middle`, the middle); `Head` omits the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// Lines `1..=end` of the source are shown; the end is omitted.
    Head,
    /// The last lines of the source are shown; the start is omitted.
    Tail,
    /// The first and last lines are shown with the middle elided.
    Middle,
}

/// A half-open range in the unit named beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Range {
    /// First index included (lines are 1-based, bytes 0-based).
    pub start: usize,
    /// First index after the shown part.
    pub end: usize,
}

impl Range {
    /// Number of indices covered: empty ranges report `0`.
    pub fn len(&self) -> usize {
        self.end.saturating_sub(self.start)
    }

    /// Whether the range covers nothing.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A half-open range as a model reads it: a closed `start-end` pair, or
/// `start` when it covers one line, or `none` when it is empty.
impl std::fmt::Display for Range {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_empty() {
            write!(f, "none")
        } else if self.len() == 1 {
            write!(f, "{}", self.start)
        } else {
            write!(f, "{}-{}", self.start, self.end - 1)
        }
    }
}

/// How a bounded output can be recovered in full.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Recovery {
    /// The complete output is retained as `artifact://<id>`.
    Artifact {
        /// Artifact id; the URI is `artifact://{id}`.
        id: String,
    },
    /// No full copy exists. `reason` says why, in one machine-stable token.
    Unavailable {
        /// Stable reason code (see [`RecoveryUnavailable`]).
        reason: RecoveryUnavailable,
    },
}

impl Recovery {
    /// `artifact://<id>` when the full output is retained.
    pub fn artifact_uri(&self) -> Option<String> {
        match self {
            Recovery::Artifact { id } => Some(format!("artifact://{id}")),
            Recovery::Unavailable { .. } => None,
        }
    }
}

/// Stable reasons a bounded output cannot be recovered in full.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryUnavailable {
    /// The artifact store was disabled, unavailable, or could not retain the body.
    StoreUnavailable,
    /// The producer lost bytes before the runtime saw them (capture cap).
    CaptureFailed,
}

impl RecoveryUnavailable {
    /// Stable wire token.
    pub fn as_str(self) -> &'static str {
        match self {
            RecoveryUnavailable::StoreUnavailable => "store_unavailable",
            RecoveryUnavailable::CaptureFailed => "capture_failed",
        }
    }
}

/// One bounded text window inside a tool result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Truncation {
    /// Which side(s) of the output are omitted.
    pub direction: Direction,
    /// What the ranges count.
    pub unit: Unit,
    /// Shown line range, 1-based half-open. `Head` and `Tail` have one range
    /// with no gaps; `Middle` has a head range and a tail range.
    pub shown: ShownRanges,
    /// Lines in the complete source output, when known.
    pub total_lines: Option<usize>,
    /// Bytes in the complete source output, when known.
    pub total_bytes: Option<usize>,
    /// Lines actually shown across both ranges (never counts the marker).
    pub shown_lines: usize,
    /// 1-based line offset that continues a `Head` window. `None` when the
    /// window cannot advance (tail/middle, or the head reached the end).
    pub next_offset: Option<usize>,
    /// How to get the full output.
    pub recovery: Recovery,
}

/// Unit the ranges are counted in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Unit {
    /// Lines, split on `\n`, numbered from 1. `str::lines` semantics: a
    /// trailing `\n` does not start a new line.
    Lines,
}

/// The exact ranges shown, indexed in [`Truncation::unit`]. Every range is
/// half-open over 1-based lines, so a window keeping lines `a..=b` is
/// `Range { start: a, end: b + 1 }` and a one-line preview is never "empty".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShownRanges {
    /// One contiguous range (`Head`, `Tail`).
    Single {
        /// 1-based half-open line range.
        range: Range,
    },
    /// Two ranges with an elided gap (`Middle`).
    Split {
        /// Leading lines kept.
        head: Range,
        /// Trailing lines kept.
        tail: Range,
        /// Lines between the kept ranges.
        elided_lines: usize,
    },
}

impl ShownRanges {
    /// The one contiguous range, when there is no elided gap.
    pub fn single_range(&self) -> Option<Range> {
        match self {
            ShownRanges::Single { range } => Some(*range),
            ShownRanges::Split { .. } => None,
        }
    }
}

/// Structured output metadata attached to a tool result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutputMeta {
    /// `false` whenever anything was omitted — preview truncation or capture
    /// failure. `true` only when the producer captured everything and the
    /// entire output (or rendered text) is shown.
    pub complete: bool,
    /// Preview truncation applied by the runtime. `None` for small results,
    /// rendered excerpts, and results bounded only because capture failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncation: Option<Truncation>,
    /// Transformed web-fetch text has no direct line or byte mapping to the raw body.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rendered_excerpt: Option<RenderedExcerpt>,
    /// Bytes the producer could not capture. Reported separately from
    /// [`OutputMeta::truncation`]: nothing can recover these.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_failure: Option<CaptureFailure>,
}

/// A prefix of the rendered text of a captured response body. The offsets
/// belong to the UTF-8 text after rendering, not to the response artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RenderedExcerpt {
    /// Zero-based, half-open byte range in the rendered UTF-8 text.
    pub shown_rendered_bytes: Range,
    /// Size of the rendered text of the captured bytes (not necessarily the
    /// whole page when capture failed).
    pub captured_rendered_bytes: usize,
    /// Number of exact decoded response-body bytes captured before rendering.
    pub captured_body_bytes: usize,
    /// Recovery of the full raw body, not of the rendered text.
    pub raw_body_recovery: Recovery,
}

impl RenderedExcerpt {
    fn footer(&self, body_complete: bool) -> String {
        let range = self.shown_rendered_bytes;
        let mut text = format!(
            "rendered excerpt: bytes {}..{} (0-based, end exclusive) of {} rendered bytes from {} captured body bytes",
            range.start, range.end, self.captured_rendered_bytes, self.captured_body_bytes
        );
        if body_complete {
            text.push_str("; body capture complete");
        }
        match &self.raw_body_recovery {
            Recovery::Artifact { id } => text.push_str(&format!(
                "; exact decoded body: read artifact://{id} with byte_offset=0 (raw body offsets, not rendered text)"
            )),
            Recovery::Unavailable { reason } => text.push_str(&format!(
                "; full raw body unavailable ({})", reason.as_str()
            )),
        }
        text
    }
}

/// Output the producer itself could not capture in full.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaptureFailure {
    /// Stable reason code, from the producer.
    pub reason: String,
}

impl OutputMeta {
    /// Metadata for an untouched, fully captured result. It serializes to
    /// `{"complete": true}` so clients can rely on the key always being set
    /// and on an absent optional key rather than an explicit null.
    pub fn complete() -> Self {
        Self {
            complete: true,
            truncation: None,
            rendered_excerpt: None,
            capture_failure: None,
        }
    }

    /// Metadata for a result whose preview was bounded by `truncation`.
    pub fn truncated(truncation: Truncation) -> Self {
        Self {
            complete: false,
            truncation: Some(truncation),
            rendered_excerpt: None,
            capture_failure: None,
        }
    }

    /// Metadata for a result the producer could not capture in full.
    pub fn capture_failed(reason: impl Into<String>) -> Self {
        Self {
            complete: false,
            truncation: None,
            rendered_excerpt: None,
            capture_failure: Some(CaptureFailure {
                reason: reason.into(),
            }),
        }
    }

    /// Keep the rendered range, raw-body recovery, and capture failure distinct.
    pub(crate) fn for_rendered_excerpt(
        excerpt: RenderedExcerpt,
        capture_failure: Option<&str>,
    ) -> Self {
        Self {
            complete: capture_failure.is_none()
                && excerpt.shown_rendered_bytes.end == excerpt.captured_rendered_bytes,
            truncation: None,
            rendered_excerpt: Some(excerpt),
            capture_failure: capture_failure.map(|reason| CaptureFailure {
                reason: reason.into(),
            }),
        }
    }

    /// The metadata as the `ToolExecutionEnd.details` value, preserving every
    /// key a producer already placed there. A non-object `details` value is
    /// kept under `value` rather than dropped.
    pub fn into_details(self, details: serde_json::Value) -> serde_json::Value {
        let meta = serde_json::to_value(&self).unwrap_or(serde_json::Value::Null);
        let mut object = match details {
            serde_json::Value::Object(map) => map,
            serde_json::Value::Null => serde_json::Map::new(),
            other => serde_json::Map::from_iter([("value".into(), other)]),
        };
        object.insert("meta".into(), meta);
        serde_json::Value::Object(object)
    }

    /// The concise model-visible continuation or recovery line. Bounded to a
    /// couple of short clauses so it always survives the agent loop's
    /// transcript cap; `None` when there is no truncation or recovery to report.
    pub fn footer(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if let Some(capture) = &self.capture_failure {
            parts.push(format!(
                "output incomplete: the producer could not capture all of it ({})",
                capture.reason
            ));
        }
        if let Some(truncation) = &self.truncation {
            parts.push(truncation.footer());
        }
        if let Some(excerpt) = &self.rendered_excerpt {
            parts.push(excerpt.footer(self.capture_failure.is_none()));
        }
        (!parts.is_empty()).then(|| format!("[{}]", parts.join("; ")))
    }
}

impl Truncation {
    /// Build the truncation record for a head window that keeps lines
    /// `1..=shown_lines` of a `total_lines`-line source. `next_offset` is
    /// `Some` only while lines remain after the window.
    pub fn head(
        shown_lines: usize,
        total_lines: usize,
        total_bytes: usize,
        recovery: Recovery,
    ) -> Self {
        // `Range::end` is exclusive and lines are 1-based, so the window ends
        // one past the last displayed line: `shown_lines` displayed lines are
        // `1..=shown_lines`, never `1..=shown_lines - 1`.
        let shown_end = shown_lines.saturating_add(1);
        Self {
            direction: Direction::Head,
            unit: Unit::Lines,
            shown: ShownRanges::Single {
                range: Range {
                    start: 1,
                    end: shown_end,
                },
            },
            total_lines: Some(total_lines),
            total_bytes: Some(total_bytes),
            shown_lines,
            // The window shows lines `1..=shown_lines`, so lines remain only
            // while `shown_lines < total_lines`. Comparing the exclusive end
            // (`shown_lines + 1`) against the total instead would report a
            // continuation for an exact-fit window that shows everything, and
            // saturate the end to `usize::MAX` into a bogus offset at the
            // integer boundary.
            next_offset: (shown_lines < total_lines).then_some(shown_end),
            recovery,
        }
    }

    /// Build the tail-window truncation record for a source of `total_lines`
    /// lines whose last `shown_lines` are kept.
    pub fn tail(
        shown_lines: usize,
        total_lines: usize,
        total_bytes: usize,
        recovery: Recovery,
    ) -> Self {
        // Exclusive `end`: the window keeps lines `start..=total_lines`, so it
        // ends one past the last line. `saturating_add` keeps the constructor
        // total at `usize::MAX`.
        Self {
            direction: Direction::Tail,
            unit: Unit::Lines,
            shown: ShownRanges::Single {
                range: Range {
                    start: total_lines.saturating_sub(shown_lines) + 1,
                    end: total_lines.saturating_add(1),
                },
            },
            total_lines: Some(total_lines),
            total_bytes: Some(total_bytes),
            shown_lines,
            next_offset: None,
            recovery,
        }
    }

    /// Build the middle-elision record keeping the first `head_lines` and the
    /// last `tail_lines` of a `total_lines`-line source.
    pub fn middle(
        head_lines: usize,
        tail_lines: usize,
        total_lines: usize,
        total_bytes: usize,
        recovery: Recovery,
    ) -> Self {
        let elided = total_lines.saturating_sub(head_lines.saturating_add(tail_lines));
        Self {
            direction: Direction::Middle,
            unit: Unit::Lines,
            shown: ShownRanges::Split {
                // Exclusive `end` on both windows: the head keeps
                // `1..=head_lines`, the tail keeps its last `tail_lines`
                // through `total_lines`.
                head: Range {
                    start: 1,
                    end: head_lines.saturating_add(1),
                },
                tail: Range {
                    start: total_lines.saturating_sub(tail_lines) + 1,
                    end: total_lines.saturating_add(1),
                },
                elided_lines: elided,
            },
            total_lines: Some(total_lines),
            total_bytes: Some(total_bytes),
            shown_lines: head_lines.saturating_add(tail_lines),
            next_offset: None,
            recovery,
        }
    }

    /// The exact shown ranges as a model reads them, with unit and indexing.
    pub fn shown_summary(&self) -> String {
        match &self.shown {
            ShownRanges::Single { range } => format!("lines {range}"),
            ShownRanges::Split { head, tail, .. } => format!("lines {head} and {tail}"),
        }
    }

    /// The continuation or recovery clause of the model-visible footer.
    pub fn footer(&self) -> String {
        let totals = match (self.total_lines, self.total_bytes) {
            (Some(lines), Some(bytes)) => format!("{lines} lines, {bytes} bytes"),
            (Some(lines), None) => format!("{lines} lines"),
            (None, Some(bytes)) => format!("{bytes} bytes"),
            (None, None) => "unknown size".to_string(),
        };
        let mut text = format!("showing {} (1-based) of {totals}", self.shown_summary());
        if let ShownRanges::Split { elided_lines, .. } = &self.shown {
            text.push_str(&format!("; {elided_lines} middle lines elided"));
        }
        if let Some(next) = self.next_offset {
            text.push_str(&format!("; continue with offset={next}"));
        }
        match &self.recovery {
            Recovery::Artifact { .. } => {
                text.push_str("; full output: ");
                text.push_str(&self.recovery.artifact_uri().unwrap_or_default());
            }
            Recovery::Unavailable { reason } => {
                text.push_str(&format!("; full output unavailable ({})", reason.as_str()));
            }
        }
        text
    }
}

/// Maximum length of a model-visible footer. Kept well under the loop's
/// 32 KiB transcript cap so the recovery handle is never cut off.
pub const MAX_FOOTER_BYTES: usize = 512;

impl AgentToolResult {
    /// Crate-private: attach runtime-owned output metadata. Only the runtime's
    /// own producers and the spill wrapper call this; external tools return
    /// ordinary results and the wrapper bounds those exactly as before.
    pub(crate) fn with_output_meta(self, meta: OutputMeta) -> Self {
        self.bounded().with_meta(meta)
    }

    fn with_meta(mut self, meta: OutputMeta) -> Self {
        self.output = Some(meta);
        self
    }

    /// The runtime-owned output metadata, when this result was bounded.
    pub fn output_meta(&self) -> Option<&OutputMeta> {
        self.output.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn artifact(id: &str) -> Recovery {
        Recovery::Artifact { id: id.into() }
    }

    #[test]
    fn head_range_is_one_based_and_advances() {
        let t = Truncation::head(4, 10, 100, artifact("a1-7"));
        assert_eq!(
            t.shown,
            ShownRanges::Single {
                range: Range { start: 1, end: 5 }
            }
        );
        assert_eq!(t.shown_summary(), "lines 1-4");
        assert_eq!(t.shown_lines, 4);
        assert_eq!(t.next_offset, Some(5));
        assert_eq!(
            t.footer(),
            "showing lines 1-4 (1-based) of 10 lines, 100 bytes; \
             continue with offset=5; full output: artifact://a1-7"
        );
    }

    /// A one-line preview is a real one-line window, never "none": the
    /// half-open window of one displayed line is `1..2`, not `1..1`.
    #[test]
    fn one_line_head_is_not_empty() {
        let t = Truncation::head(1, 10, 100, artifact("a1-7"));
        assert_eq!(
            t.shown,
            ShownRanges::Single {
                range: Range { start: 1, end: 2 }
            }
        );
        assert_eq!(t.shown_summary(), "lines 1");
        assert_eq!(t.shown_lines, 1);
        assert_eq!(t.next_offset, Some(2));
    }

    #[test]
    fn tail_range_reports_the_omitted_start() {
        let t = Truncation::tail(3, 10, 100, artifact("a1-7"));
        assert_eq!(
            t.shown,
            ShownRanges::Single {
                range: Range { start: 8, end: 11 }
            }
        );
        assert_eq!(t.shown_summary(), "lines 8-10");
        assert_eq!(t.next_offset, None, "a tail cannot advance");
        assert_eq!(
            t.footer(),
            "showing lines 8-10 (1-based) of 10 lines, 100 bytes; \
             full output: artifact://a1-7"
        );
    }

    #[test]
    fn middle_reports_head_tail_and_elided_gap() {
        let t = Truncation::middle(3, 2, 10, 100, artifact("a1-7"));
        assert_eq!(
            t.shown,
            ShownRanges::Split {
                head: Range { start: 1, end: 4 },
                tail: Range { start: 9, end: 11 },
                elided_lines: 5,
            }
        );
        assert_eq!(t.shown_lines, 5);
        assert_eq!(t.next_offset, None);
        assert_eq!(
            t.footer(),
            "showing lines 1-3 and 9-10 (1-based) of 10 lines, 100 bytes; \
             5 middle lines elided; full output: artifact://a1-7"
        );
    }

    #[test]
    fn exact_fit_and_empty_ranges_are_explicit() {
        let fits = Truncation::head(10, 10, 100, artifact("a1-7"));
        assert_eq!(fits.next_offset, None, "no lines remain to advance to");
        assert_eq!(fits.shown_summary(), "lines 1-10");
        assert!(fits.footer().contains("full output: artifact://a1-7"));

        let empty = Truncation::head(0, 10, 100, artifact("a1-7"));
        assert!(matches!(
            empty.shown,
            ShownRanges::Single { ref range } if range.is_empty()
        ));
        assert_eq!(empty.shown_summary(), "lines none");
        assert_eq!(empty.next_offset, Some(1), "an empty head restarts at 1");
        assert!(empty
            .footer()
            .starts_with("showing lines none (1-based) of 10 lines"));
    }

    /// The constructors take counts, not indexes, so they must stay total on
    /// the largest representable values in debug builds too. A half-open range
    /// cannot close a window that ends at `usize::MAX` (the exclusive end is
    /// unrepresentable), so those endpoints saturate; the constructors must
    /// neither panic nor wrap.
    #[test]
    fn constructors_stay_total_at_the_integer_boundary() {
        let max = Truncation::head(usize::MAX, usize::MAX, usize::MAX, artifact("a1-7"));
        assert_eq!(
            max.shown,
            ShownRanges::Single {
                range: Range {
                    start: 1,
                    end: usize::MAX
                }
            }
        );
        // The half-open window ends at `usize::MAX`, which is exactly one past
        // the last line, so no line remains to advance to.
        assert_eq!(max.next_offset, None);

        // A head that stops one line short of the end can still advance, and
        // its continuation is the first unshown line, not the saturated bound.
        let almost_all = Truncation::head(usize::MAX - 1, usize::MAX, usize::MAX, artifact("a1-7"));
        assert_eq!(almost_all.next_offset, Some(usize::MAX));

        let tail = Truncation::tail(1, usize::MAX, usize::MAX, artifact("a1-7"));
        assert_eq!(
            tail.shown,
            ShownRanges::Single {
                range: Range {
                    start: usize::MAX,
                    end: usize::MAX
                }
            }
        );
        assert!(tail.next_offset.is_none());

        // One line short of the boundary the exclusive end is representable
        // again and the windows cover exactly what was kept.
        let tail = Truncation::tail(1, usize::MAX - 1, usize::MAX, artifact("a1-7"));
        assert_eq!(
            tail.shown,
            ShownRanges::Single {
                range: Range {
                    start: usize::MAX - 1,
                    end: usize::MAX
                }
            }
        );
        let head = Truncation::middle(1, 1, usize::MAX, usize::MAX, artifact("a1-7"));
        assert_eq!(
            head.shown,
            ShownRanges::Split {
                head: Range { start: 1, end: 2 },
                tail: Range {
                    start: usize::MAX,
                    end: usize::MAX
                },
                elided_lines: usize::MAX - 2,
            }
        );

        let middle = Truncation::middle(
            usize::MAX / 2,
            usize::MAX / 2,
            usize::MAX,
            usize::MAX,
            artifact("a1-7"),
        );
        assert_eq!(middle.shown_lines, usize::MAX - 1);
    }

    /// `Range` is half-open: every constructor's window must cover exactly the
    /// number of lines it kept, including one-line windows, the empty window
    /// and the exact-fit window.
    #[test]
    fn half_open_range_agrees_with_shown_lines() {
        let whole = Truncation::tail(10, 10, 1, artifact("a"));
        assert_eq!(
            whole.shown,
            ShownRanges::Single {
                range: Range { start: 1, end: 11 }
            }
        );
        assert_eq!(whole.shown_summary(), "lines 1-10");
        let one_line_tail = Truncation::tail(1, 10, 1, artifact("a"));
        assert_eq!(
            one_line_tail.shown_summary(),
            "lines 10",
            "a one-line tail is shown, never `none`"
        );
        let one_line_middle = Truncation::middle(1, 1, 3, 1, artifact("a"));
        assert_eq!(
            one_line_middle.shown,
            ShownRanges::Split {
                head: Range { start: 1, end: 2 },
                tail: Range { start: 3, end: 4 },
                elided_lines: 1,
            }
        );
        assert_eq!(one_line_middle.shown_summary(), "lines 1 and 3");
        let empty_tail = Truncation::tail(0, 10, 1, artifact("a"));
        assert_eq!(empty_tail.shown_summary(), "lines none");
        assert!(empty_tail
            .shown
            .single_range()
            .is_some_and(|range| range.is_empty()));

        for (t, kept) in [
            (Truncation::head(4, 10, 1, artifact("a")), 4),
            (Truncation::head(1, 10, 1, artifact("a")), 1),
            (Truncation::head(0, 10, 1, artifact("a")), 0),
            (Truncation::head(10, 10, 1, artifact("a")), 10),
            (Truncation::tail(3, 10, 1, artifact("a")), 3),
            (Truncation::tail(10, 10, 1, artifact("a")), 10),
            (Truncation::tail(1, 10, 1, artifact("a")), 1),
            (Truncation::tail(0, 10, 1, artifact("a")), 0),
            (Truncation::middle(3, 2, 10, 1, artifact("a")), 5),
            (Truncation::middle(1, 1, 3, 1, artifact("a")), 2),
        ] {
            let covered = match &t.shown {
                ShownRanges::Single { range } => range.len(),
                ShownRanges::Split { head, tail, .. } => head.len() + tail.len(),
            };
            assert_eq!(covered, kept, "{t:?}");
            assert_eq!(covered, t.shown_lines, "{t:?}");
        }
    }

    #[test]
    fn unavailable_recovery_names_its_reason() {
        let t = Truncation::tail(
            2,
            5,
            50,
            Recovery::Unavailable {
                reason: RecoveryUnavailable::StoreUnavailable,
            },
        );
        assert_eq!(t.recovery.artifact_uri(), None);
        assert!(t
            .footer()
            .ends_with("; full output unavailable (store_unavailable)"));
    }

    #[test]
    fn capture_failure_is_separate_from_truncation() {
        let meta = OutputMeta::capture_failed("stdout_capped");
        assert!(!meta.complete);
        assert!(
            meta.truncation.is_none(),
            "capture failure is not a preview bound"
        );
        assert_eq!(
            meta.footer().as_deref(),
            Some("[output incomplete: the producer could not capture all of it (stdout_capped)]")
        );
        let details = meta.into_details(json!({"exit_code": 0}));
        assert_eq!(details["exit_code"], 0, "producer keys are preserved");
        assert_eq!(details["meta"]["complete"], false);
        assert_eq!(
            details["meta"]["capture_failure"]["reason"],
            "stdout_capped"
        );
        assert!(details["meta"]["truncation"].is_null());
    }

    #[test]
    fn complete_meta_serializes_minimally_and_has_no_footer() {
        let meta = OutputMeta::complete();
        assert!(meta.complete);
        assert_eq!(meta.footer(), None);
        assert_eq!(
            meta.clone().into_details(serde_json::Value::Null),
            json!({"meta": {"complete": true}})
        );
    }

    /// An absent optional key is omitted, never serialized as an explicit
    /// null: the wire carries only what is known.
    #[test]
    fn absent_optional_keys_are_omitted_not_nulled() {
        let truncated = OutputMeta::truncated(Truncation::head(4, 10, 100, artifact("a1-7")))
            .into_details(serde_json::Value::Null);
        assert!(truncated["meta"].get("truncation").is_some());
        assert!(truncated["meta"].get("capture_failure").is_none());

        let captured =
            OutputMeta::capture_failed("stdout_capped").into_details(serde_json::Value::Null);
        assert!(captured["meta"].get("truncation").is_none());
        assert!(captured["meta"].get("capture_failure").is_some());
    }

    #[test]
    fn into_details_preserves_non_object_details() {
        let meta = OutputMeta::capture_failed("x");
        let details = meta.into_details(json!("raw"));
        assert_eq!(details["value"], "raw");
        assert_eq!(details["meta"]["complete"], false);
    }

    #[test]
    fn wire_shape_is_stable() {
        let meta = OutputMeta::truncated(Truncation::middle(2, 1, 6, 60, artifact("a1-9")));
        assert_eq!(
            meta.into_details(serde_json::Value::Null),
            json!({
                "meta": {
                    "complete": false,
                    "truncation": {
                        "direction": "middle",
                        "unit": "lines",
                        "shown": {
                            "split": {
                                "head": {"start": 1, "end": 3},
                                "tail": {"start": 6, "end": 7},
                                "elided_lines": 3
                            }
                        },
                        "total_lines": 6,
                        "total_bytes": 60,
                        "shown_lines": 3,
                        "next_offset": null,
                        "recovery": {"status": "artifact", "id": "a1-9"}
                    }
                }
            })
        );
    }

    #[test]
    fn footer_fits_the_transcript_cap_for_every_shape() {
        let long_id = format!("a{}-{}", "f".repeat(32), u64::MAX);
        for meta in [
            OutputMeta::capture_failed(&"r".repeat(96)),
            OutputMeta::truncated(Truncation::head(
                usize::MAX,
                usize::MAX,
                usize::MAX,
                artifact(&long_id),
            )),
            OutputMeta::truncated(Truncation::middle(
                usize::MAX / 2,
                usize::MAX / 2,
                usize::MAX,
                usize::MAX,
                artifact(&long_id),
            )),
            OutputMeta::truncated(Truncation::tail(
                1,
                usize::MAX,
                usize::MAX,
                Recovery::Unavailable {
                    reason: RecoveryUnavailable::CaptureFailed,
                },
            )),
        ] {
            let footer = meta.footer().expect("bounded results carry a footer");
            assert!(
                footer.len() <= MAX_FOOTER_BYTES,
                "{} bytes exceeds the footer budget",
                footer.len()
            );
        }
    }
}
