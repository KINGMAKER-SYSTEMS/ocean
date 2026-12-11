//! Record windows and exact, traversal-local recovery for filesystem tools.
use crate::artifacts::{SharedArtifacts, MAX_DURABLE_ENTRY_BYTES};
use crate::output_meta::{CaptureFailure, OutputMeta};
use crate::types::AgentToolResult;
use serde_json::json;

// Leave space for the metadata footer under the transcript cap.
const PREVIEW_BYTES: usize = 20_000;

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
        }
    }

    pub(super) fn fail(&mut self, reason: &'static str) {
        if self.failure.is_none() || reason == "walk_io" {
            self.failure = Some(reason);
        }
        self.capture = None;
    }

    pub(super) fn push(&mut self, raw: &str, preview: &str) {
        self.total += 1;
        if let Some(bytes) = &mut self.capture {
            if raw.len() <= MAX_DURABLE_ENTRY_BYTES - bytes.len() {
                bytes.extend_from_slice(raw.as_bytes());
            } else {
                self.fail("capture_quota");
            }
        }
        if self.total >= self.offset && self.shown < self.limit && !self.blocked {
            if preview.len() <= PREVIEW_BYTES - self.preview.len() {
                self.preview.push_str(preview);
                self.shown += 1;
                self.clipped |= raw != preview;
            } else {
                self.blocked = true;
            }
        }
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
