//! Record windows and exact, traversal-local recovery for filesystem tools.
use crate::artifacts::{SharedArtifacts, MAX_DURABLE_ENTRY_BYTES};
use crate::output_meta::{CaptureFailure, OutputMeta};
use crate::types::AgentToolResult;
use serde_json::json;

// Leave space for the metadata footer under the transcript cap.
pub(super) const PREVIEW_BYTES: usize = 20_000;

#[derive(Debug)]
pub(super) struct ResultWindow {
    // Records, not physical lines: paths may themselves contain newlines.
    // The artifact uses original rendered records, and read byte paging
    // recovers them without normalizing or splitting on those newlines.
    offset: usize,
    limit: usize,
    total: usize,
    shown: usize,
    preview: String,
    capture: Option<Vec<u8>>,
    clipped: bool,
    blocked: bool,
    failure: Option<&'static str>,
    notes: String,
}

impl ResultWindow {
    pub(super) fn new(offset: usize, limit: usize, artifacts: bool) -> Self {
        Self {
            offset: offset.max(1),
            limit,
            total: 0,
            shown: 0,
            preview: String::new(),
            capture: artifacts.then(Vec::new),
            clipped: false,
            blocked: false,
            failure: None,
            notes: String::new(),
        }
    }

    /// Add a line that goes below the records and their footer.
    pub(super) fn note(&mut self, note: &str) {
        self.notes.push('\n');
        self.notes.push_str(note);
    }

    pub(super) fn fail(&mut self, reason: &'static str) {
        if self.failure.is_none() || reason == "walk_io" {
            self.failure = Some(reason);
        }
        self.capture = None;
    }

    /// `raw` is kept for recovery, and `preview` goes on the page. A record that
    /// goes nowhere is only counted: a pattern can match millions of lines.
    pub(super) fn push<R: AsRef<str>, S: AsRef<str>>(
        &mut self,
        raw: impl FnOnce() -> R,
        preview: impl FnOnce() -> S,
    ) {
        self.total += 1;
        let on_page = self.total >= self.offset && self.shown < self.limit && !self.blocked;
        if !on_page && self.capture.is_none() {
            return;
        }
        let raw = raw();
        let raw = raw.as_ref();
        if let Some(bytes) = &mut self.capture {
            if raw.len() <= MAX_DURABLE_ENTRY_BYTES - bytes.len() {
                bytes.extend_from_slice(raw.as_bytes());
            } else {
                self.fail("capture_quota");
            }
        }
        if on_page {
            let preview = preview();
            let preview = preview.as_ref();
            if preview.len() <= PREVIEW_BYTES - self.preview.len() {
                self.preview.push_str(preview);
                self.shown += 1;
                self.clipped |= raw != preview;
            } else {
                self.blocked = true;
            }
        }
    }

    /// The records to come are neither shown nor saved.
    pub(super) fn only_counts(&self) -> bool {
        self.capture.is_none() && (self.blocked || self.shown >= self.limit)
    }

    /// Add records without writing them out, which is enough after `only_counts`.
    pub(super) fn count(&mut self, records: u64) {
        self.total = self
            .total
            .saturating_add(usize::try_from(records).unwrap_or(usize::MAX));
    }

    pub(super) fn finish(
        self,
        tool: &str,
        artifacts: Option<&SharedArtifacts>,
        note: &str,
        empty: &str,
    ) -> AgentToolResult {
        let start = self.offset.min(self.total + 1);
        let end = start + self.shown;
        let overflow = end <= self.total;
        let bounded = start > 1 || overflow || self.clipped || self.failure.is_some();
        let mut text = format!("{note}{}", self.preview);
        let walk_complete = self.failure != Some("walk_io");
        if text.is_empty() && self.total == 0 && walk_complete {
            text.push_str(empty);
        }
        let id = if bounded {
            self.capture
                .and_then(|bytes| artifacts?.lock().ok()?.put_capture(tool, bytes))
        } else {
            None
        };
        // An empty requested window can resume at the same record with a
        // positive limit; a byte-budget-blocked first row cannot advance.
        let next =
            (overflow && walk_complete && (self.shown > 0 || self.limit == 0)).then_some(end);
        let total = walk_complete.then_some(self.total);
        let reason = if self.failure.is_some() {
            "capture_failed"
        } else {
            "store_unavailable"
        };
        if bounded {
            let recovery = id.as_ref().map_or_else(
                || {
                    if artifacts.is_none() && self.failure.is_none() {
                        "full output unavailable (artifacts disabled)".into()
                    } else {
                        format!("full output unavailable ({reason})")
                    }
                },
                |id| format!("full output: read artifact://{id}"),
            );
            text.push_str(&format!(
                "\n[records {start}..{end} (1-based, end exclusive) of {}; {recovery}{}{}{}]",
                total.map_or_else(|| format!("at least {}", self.total), |n| n.to_string()),
                next.map_or(String::new(), |n| format!(
                    "; repeat {tool} with offset={n}{}",
                    if self.limit == 0 {
                        " and a positive limit"
                    } else {
                        ""
                    }
                )),
                if self.clipped { "; rows clipped" } else { "" },
                self.failure
                    .map_or(String::new(), |r| format!("; capture incomplete ({r})")),
            ));
        }
        text.push_str(&self.notes);
        let mut result = AgentToolResult::text(text);
        result.details = json!({
            "records": {
                "unit": "records",
                "shown": {"start": start, "end": end},
                "total": total,
                "observed": self.total,
                "overflow": (walk_complete || overflow).then_some(overflow),
                "next_offset": next,
                "rows_clipped": self.clipped,
                "recovery": if !bounded {
                    json!(null)
                } else if let Some(id) = id {
                    json!({"status": "artifact", "id": id})
                } else {
                    json!({"status": "unavailable", "reason": reason})
                },
            }
        });
        result.with_output_meta(OutputMeta {
            complete: !bounded,
            truncation: None,
            capture_failure: self.failure.map(|reason| CaptureFailure {
                reason: reason.into(),
            }),
        })
    }
}

pub(super) fn number(args: &serde_json::Value, key: &str, default: usize) -> usize {
    args.get(key)
        .and_then(|v| v.as_u64())
        .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbounded_result_has_no_footer_or_recovery() {
        let mut window = ResultWindow::new(0, usize::MAX, false);
        window.push(|| "one\n", || "one\n");
        window.push(|| "two\n", || "two\n");

        let result = window.finish("ls", None, "", "empty");
        assert!(result.output_meta().unwrap().complete);
        assert_eq!(result.content[0].as_text().unwrap(), "one\ntwo\n");
        let records = &result.details["records"];
        assert_eq!(records["shown"], json!({"start": 1, "end": 3}));
        assert_eq!(records["overflow"], false);
        assert_eq!(records.get("recovery"), Some(&json!(null)));
    }

    #[test]
    fn overflowing_page_resumes_at_exclusive_end() {
        let mut window = ResultWindow::new(2, 2, false);
        for row in ["one\n", "two\n", "three\n", "four\n"] {
            window.push(|| row, || row);
        }

        let result = window.finish("grep", None, "", "empty");
        let records = &result.details["records"];
        assert_eq!(records["shown"], json!({"start": 2, "end": 4}));
        assert_eq!(records["total"], 4);
        assert_eq!(records["overflow"], true);
        assert_eq!(records["next_offset"], 4);
        let text = result.content[0].as_text().unwrap();
        assert!(text.starts_with("two\nthree\n\n[records 2..4 (1-based, end exclusive) of 4;"));
        assert!(text.contains("repeat grep with offset=4"));
    }

    #[test]
    fn notes_go_below_the_footer_or_the_empty_text() {
        let text = |rows: &[&str]| {
            let mut window = ResultWindow::new(1, 1, false);
            window.note("(first)");
            for row in rows {
                window.push(|| row, || row);
            }
            window.note("(second)");
            let result = window.finish("grep", None, "", "(no matches)");
            result.content[0].as_text().unwrap().to_owned()
        };
        assert!(text(&["one\n", "two\n"])
            .ends_with("(artifacts disabled); repeat grep with offset=2]\n(first)\n(second)"));
        assert_eq!(text(&["one\n"]), "one\n\n(first)\n(second)");
        assert_eq!(text(&[]), "(no matches)\n(first)\n(second)");
    }

    #[test]
    fn zero_limit_retries_same_record_with_positive_limit() {
        let mut window = ResultWindow::new(1, 0, false);
        window.push(|| "one", || "one");

        let result = window.finish("glob", None, "", "empty");
        let records = &result.details["records"];
        assert_eq!(records["shown"], json!({"start": 1, "end": 1}));
        assert_eq!(records["next_offset"], 1);
        assert!(result.content[0]
            .as_text()
            .unwrap()
            .contains("repeat glob with offset=1 and a positive limit"));
    }

    #[test]
    fn a_record_that_goes_nowhere_is_only_counted() {
        let before = || -> &str { panic!("before the page") };
        let after = || -> &str { panic!("after the page") };
        let mut window = ResultWindow::new(2, 1, false);
        window.push(before, before);
        window.push(|| "two\n", || "two\n");
        window.push(after, after);
        let result = window.finish("grep", None, "", "empty");
        let text = result.content[0].as_text().unwrap();
        assert!(text.starts_with("two\n\n[records 2..3 (1-based, end exclusive) of 3;"));
    }

    #[test]
    fn only_counts_once_no_record_can_be_shown_or_saved() {
        let large = "x".repeat(MAX_DURABLE_ENTRY_BYTES);
        let mut window = ResultWindow::new(2, 1, true);
        window.push(|| &large, || "one");
        window.push(|| "two\n", || "two\n");
        // The second did not fit into the capture.
        assert!(window.only_counts());
        window.count(3);
        let result = window.finish("grep", None, "", "empty");
        assert_eq!(result.details["records"]["total"], 5);
        assert_eq!(result.details["records"]["next_offset"], 3);

        let mut window = ResultWindow::new(2, 1, false);
        window.push(|| "one\n", || "one\n");
        assert!(!window.only_counts(), "the page is still to come");
        let mut window = ResultWindow::new(1, 1, true);
        window.push(|| "one\n", || "one\n");
        assert!(!window.only_counts(), "the capture has room");
    }

    #[test]
    fn oversized_first_record_blocks_later_rows_and_cannot_resume() {
        let mut window = ResultWindow::new(1, 2, false);
        let row = "x".repeat(PREVIEW_BYTES + 1);
        window.push(|| &row, || &row);
        assert!(window.blocked);
        window.push(|| "two", || "two");

        let result = window.finish("ls", None, "", "empty");
        let records = &result.details["records"];
        assert_eq!(records["shown"], json!({"start": 1, "end": 1}));
        assert_eq!(records.get("next_offset"), Some(&json!(null)));
        assert!(!result.content[0].as_text().unwrap().contains("repeat ls"));
    }

    #[test]
    fn walk_failure_reports_observed_count_as_lower_bound() {
        let mut window = ResultWindow::new(1, 1, true);
        window.push(|| "one", || "one");
        window.push(|| "two", || "two");
        window.fail("walk_io");

        let result = window.finish("ls", None, "", "empty");
        let records = &result.details["records"];
        assert_eq!(records.get("total"), Some(&json!(null)));
        assert_eq!(records["observed"], 2);
        assert_eq!(records.get("next_offset"), Some(&json!(null)));
        assert!(result.content[0]
            .as_text()
            .unwrap()
            .contains("of at least 2;"));
    }

    #[test]
    fn bounded_result_explains_disabled_artifacts() {
        let mut window = ResultWindow::new(2, 1, false);
        window.push(|| "one", || "one");
        window.push(|| "two", || "two");

        let result = window.finish("ls", None, "", "empty");
        assert!(!result.output_meta().unwrap().complete);
        assert!(result.content[0]
            .as_text()
            .unwrap()
            .contains("full output unavailable (artifacts disabled)"));
    }

    #[test]
    fn capture_quota_discards_partial_capture_even_outside_page() {
        let mut window = ResultWindow::new(1, 1, true);
        window.push(|| "x".repeat(MAX_DURABLE_ENTRY_BYTES), || "x");
        assert_eq!(
            window.capture.as_ref().unwrap().len(),
            MAX_DURABLE_ENTRY_BYTES
        );
        window.push(|| "y", || "y");
        assert!(window.capture.is_none());

        let result = window.finish("grep", None, "", "empty");
        let failure = result
            .output_meta()
            .unwrap()
            .capture_failure
            .as_ref()
            .unwrap();
        assert_eq!(failure.reason, "capture_quota");
        assert_eq!(result.details["records"]["total"], 2);
    }

    #[test]
    fn number_defaults_invalid_values_and_clamps_to_usize() {
        assert_eq!(number(&json!({}), "limit", 7), 7);
        assert_eq!(number(&json!({"limit": -1}), "limit", 7), 7);
        assert_eq!(number(&json!({"limit": 0}), "limit", 7), 0);
        assert_eq!(number(&json!({"limit": u64::MAX}), "limit", 7), usize::MAX);
    }
}
