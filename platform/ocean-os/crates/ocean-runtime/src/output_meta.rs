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

/// A closed line range as a model reads it: `start-end`, or `start` when it is
/// one line, or `none` when empty.
impl std::fmt::Display for Range {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_empty() {
            write!(f, "none")
        } else if self.len() == 1 {
            write!(f, "{}", self.start)
        } else {
            write!(f, "{}-{}", self.start, self.end.saturating_sub(1))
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
    /// The artifact store was unavailable (poisoned lock) at spill time.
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
    /// Shown line range, 1-based inclusive. `Head` and `Tail` have one range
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

/// The exact ranges shown, indexed in [`Truncation::unit`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum ShownRanges {
    /// One contiguous range (`Head`, `Tail`).
    Single {
        /// 1-based inclusive line range.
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

/// Structured output metadata attached to a tool result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutputMeta {
    /// `false` whenever anything was omitted — preview truncation or capture
    /// failure. `true` only for an untouched, fully captured result.
    pub complete: bool,
    /// Preview truncation applied by the runtime. `None` for a small result
    /// and for a result that is bounded only because capture failed.
    pub truncation: Option<Truncation>,
    /// Bytes the producer could not capture. Reported separately from
    /// [`OutputMeta::truncation`]: nothing can recover these.
    pub capture_failure: Option<CaptureFailure>,
}

/// Output the producer itself could not capture in full.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaptureFailure {
    /// Stable reason code, from the producer.
    pub reason: String,
}

impl OutputMeta {
    /// Metadata for an untouched, fully captured result. It serializes to
    /// `{"complete": true}` so clients can rely on the key always being set.
    pub fn complete() -> Self {
        Self {
            complete: true,
            truncation: None,
            capture_failure: None,
        }
    }

    /// Metadata for a result whose preview was bounded by `truncation`.
    pub fn truncated(truncation: Truncation) -> Self {
        Self {
            complete: false,
            truncation: Some(truncation),
            capture_failure: None,
        }
    }

    /// Metadata for a result the producer could not capture in full.
    pub fn capture_failed(reason: impl Into<String>) -> Self {
        Self {
            complete: false,
            truncation: None,
            capture_failure: Some(CaptureFailure {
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
    /// transcript cap; `None` when the result is complete and has nothing to
    /// say.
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
        (!parts.is_empty()).then(|| format!("[{}]", parts.join("; ")))
    }
}

impl Truncation {
    /// Build the head-window truncation record for `text` split into lines.
    /// `next_offset` is `Some` only while lines remain after the window.
    pub fn head(
        shown_end_line: usize,
        total_lines: usize,
        total_bytes: usize,
        recovery: Recovery,
    ) -> Self {
        Self {
            direction: Direction::Head,
            unit: Unit::Lines,
            shown: ShownRanges::Single {
                range: Range {
                    start: 1,
                    end: shown_end_line,
                },
            },
            total_lines: Some(total_lines),
            total_bytes: Some(total_bytes),
            shown_lines: shown_end_line,
            next_offset: (shown_end_line < total_lines).then_some(shown_end_line + 1),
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
        Self {
            direction: Direction::Tail,
            unit: Unit::Lines,
            shown: ShownRanges::Single {
                range: Range {
                    start: total_lines.saturating_sub(shown_lines) + 1,
                    end: total_lines + 1,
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
        let elided = total_lines.saturating_sub(head_lines + tail_lines);
        Self {
            direction: Direction::Middle,
            unit: Unit::Lines,
            shown: ShownRanges::Split {
                head: Range {
                    start: 1,
                    end: head_lines + 1,
                },
                tail: Range {
                    start: total_lines.saturating_sub(tail_lines) + 1,
                    end: total_lines + 1,
                },
                elided_lines: elided,
            },
            total_lines: Some(total_lines),
            total_bytes: Some(total_bytes),
            shown_lines: head_lines + tail_lines,
            next_offset: None,
            recovery,
        }
    }

    /// The exact shown ranges as a model reads them, with unit and indexing.
    pub fn shown_summary(&self) -> String {
        match &self.shown {
            ShownRanges::Single { range } => range.to_string(),
            ShownRanges::Split { head, tail, .. } => {
                format!("{head} and {tail}")
            }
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
        let mut text = match &self.shown {
            ShownRanges::Single { .. } => {
                format!("showing {} (1-based) of {totals}", self.shown_summary())
            }
            ShownRanges::Split { elided_lines, .. } => format!(
                "showing lines {} (1-based) of {totals}; {elided_lines} middle lines elided",
                self.shown_summary()
            ),
        };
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
                range: Range { start: 1, end: 4 }
            }
        );
        assert_eq!(t.shown_summary(), "1-3");
        assert_eq!(t.next_offset, Some(5));
        assert_eq!(
            t.footer(),
            "showing lines 1-3 (1-based) of 10 lines, 100 bytes; \
             continue with offset=5; full output: artifact://a1-7"
        );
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
        assert_eq!(t.shown_summary(), "8-10");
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
        assert_eq!(fits.shown_summary(), "1-9");
        assert!(fits.footer().contains("full output: artifact://a1-7"));

        let empty = Truncation::head(0, 10, 100, artifact("a1-7"));
        assert!(matches!(
            empty.shown,
            ShownRanges::Single { ref range } if range.is_empty()
        ));
        assert_eq!(empty.shown_summary(), "none");
        assert_eq!(empty.next_offset, Some(1), "an empty head restarts at 1");
        assert!(empty
            .footer()
            .starts_with("showing none (1-based) of 10 lines"));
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
                    },
                    "capture_failure": null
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
