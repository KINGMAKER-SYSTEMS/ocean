use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ocean_hashline::SnapshotStore;
use serde_json::{json, Value};
use tokio::fs;

use crate::artifacts::SharedArtifacts;
use crate::tools::artifact_resource::registry_for;
use crate::tools::path::resolve_against_cwd;
use crate::tools::resource_uri::{
    classify, Reference, ResolvedResource, ResourceFailure, ResourceKind, ResourceOp,
    ResourceRegistry,
};
use crate::types::{AgentTool, AgentToolResult};
use base64::Engine as _;

/// Shared, session-scoped hashline snapshot store (W1). `read` records the
/// files it shows the model here; `hashline_edit` reads them back for
/// content-hash validation and recovery.
pub type SharedSnapshots = Arc<Mutex<SnapshotStore>>;

/// URI scheme for reading a spilled artifact back (W3 output-meta + spill).
const ARTIFACT_SCHEME: &str = "artifact://";

/// Model-facing error when a reference carries a resource scheme but no
/// resolver is registered for it this turn. Named per scheme so the model
/// learns which capability is off rather than seeing a missing-file error.
/// For `artifact` this is the exact pre-RS01 wording.
fn scheme_not_enabled(scheme: &str) -> String {
    format!("{scheme}:// reads are not enabled for this session")
}

/// Max bytes of a file loaded into memory per read. Pre-fix, `read_to_string`
/// loaded the ENTIRE file — a multi-GB log or build artifact ballooned daemon
/// RAM, and the full content then rode the `ToolExecutionEnd` event onto the
/// SSE bus (only the *transcript* copy is capped downstream). Reading stops at
/// the cap; the result says so and points at `offset`/`limit`.
const MAX_READ_BYTES: u64 = 8 * 1024 * 1024;

/// Lines returned when the model passes no `limit`. Pre-fix, no-limit meant the
/// whole file — a 200k-line file dumped in one result. Models paginate with
/// `offset`/`limit`; the result notes when more lines remain.
const DEFAULT_LINE_LIMIT: usize = 2000;

/// Max chars of a single line surfaced to the model. One minified-bundle line
/// could previously put 100 KB+ into a single result row.
const MAX_LINE_CHARS: usize = 2000;

/// Largest artifact body returned by one unwindowed `read artifact://` call.
/// Pre-fix, a full read returned the whole artifact and relied on the agent
/// loop's transcript cap to truncate it, so the model could never reach the
/// tail. Reads are now byte-bounded with an explicit continuation.
// Reserve metadata space and allow worst-case base64 expansion below the
// agent loop's 32-KiB transcript cap, including usize-sized range positions.
pub const MAX_ARTIFACT_READ_BYTES: usize = (32 * 1024 - 256) / 4 * 3;

/// Largest accepted byte range for one artifact read. The `limit` of a byte
/// range is capped here so a hostile request cannot make the tool copy an
/// unbounded slice; the continuation still covers the whole body.
pub const MAX_ARTIFACT_RANGE_BYTES: usize = MAX_ARTIFACT_READ_BYTES;

/// Alphabet of the reversible byte-slice encoding (`b64:` below).
const RANGE_ENCODING: &str = "base64";

pub struct ReadTool {
    cwd: Option<PathBuf>,
    /// When set (hashline harness profile), `read` emits a `[path#HASH]` tag and
    /// records a snapshot. `None` → the classic plain read, unchanged.
    snapshots: Option<SharedSnapshots>,
    /// Typed resource resolvers (RS01). When set, a `path` of the form
    /// `scheme://…` is classified here before any I/O: a declared resource
    /// type resolves through its registered resolver, an unknown scheme or a
    /// malformed reference is an error, and nothing resource-shaped ever
    /// falls through to the filesystem. `None` (no session store bound) keeps
    /// the classic behavior: `artifact://` is an ordinary, failing file read.
    resources: Option<ResourceRegistry>,
    /// Byte cap per read; [`MAX_READ_BYTES`] in production, shrinkable in tests.
    max_bytes: u64,
}

impl Default for ReadTool {
    fn default() -> Self {
        Self::new()
    }
}

impl ReadTool {
    pub fn new() -> Self {
        Self {
            cwd: None,
            snapshots: None,
            resources: None,
            max_bytes: MAX_READ_BYTES,
        }
    }

    pub fn for_cwd(cwd: PathBuf) -> Self {
        Self {
            cwd: Some(cwd),
            snapshots: None,
            resources: None,
            max_bytes: MAX_READ_BYTES,
        }
    }

    /// Hashline-enabled read: tags output with the file content hash and records
    /// a snapshot into the shared session store.
    pub fn for_cwd_with_snapshots(cwd: PathBuf, snapshots: SharedSnapshots) -> Self {
        Self {
            cwd: Some(cwd),
            snapshots: Some(snapshots),
            resources: None,
            max_bytes: MAX_READ_BYTES,
        }
    }

    /// Bind the session artifact store so `read artifact://<id>` resolves spilled
    /// tool outputs (W3) through the typed resource registry (RS01). Composable
    /// with the hashline constructors. A no-op when never called — the classic
    /// read is unchanged.
    pub fn with_artifacts(mut self, artifacts: SharedArtifacts) -> Self {
        self.resources = Some(registry_for(artifacts));
        self
    }

    /// Bind an explicit resource registry. Replaces any store bound by
    /// [`with_artifacts`](Self::with_artifacts).
    pub fn with_resources(mut self, resources: ResourceRegistry) -> Self {
        self.resources = Some(resources);
        self
    }

    /// Classify a model-supplied `path` for resource routing (RS01).
    ///
    /// Resolution of authority happens here, before any I/O:
    /// - [`Reference::Path`] → the caller proceeds to its ordinary path read.
    /// - [`Reference::Resource`] → resolved through the registered resolver for
    ///   its type; an unregistered type is "not enabled for this session".
    /// - [`Reference::Invalid`] → an error naming the scheme. An unknown or
    ///   malformed scheme is never a file read, in any profile.
    ///
    /// With no registry bound (`None`) the classic contract holds *only* for the
    /// artifact scheme, which is an ordinary failing file read; every other
    /// resource-shaped reference is still refused, so an unknown scheme never
    /// falls through to disk or a shell regardless of profile.
    fn route(&self, raw: &str) -> Result<Option<ResolvedResource>, String> {
        let reference = classify(raw);
        let (uri, is_artifact) = match reference {
            Reference::Path => return Ok(None),
            Reference::Invalid { reason, .. } => return Err(reason.to_string()),
            Reference::Resource(uri) => {
                let artifact = uri.kind == ResourceKind::Artifact;
                (uri, artifact)
            }
        };
        let Some(registry) = &self.resources else {
            if is_artifact {
                // No store bound: the classic contract treats this as a plain
                // (and failing) disk read, preserving pre-RS01 behavior.
                return Ok(None);
            }
            return Err(scheme_not_enabled(uri.kind.scheme()));
        };
        match registry.resolve(&uri, ResourceOp::Read) {
            Ok(resolved) => Ok(Some(resolved)),
            // An artifact miss keeps its legacy, test-asserted wording; every
            // other failure renders by kind.
            Err(ResourceFailure::Unregistered(ResourceKind::Artifact)) => {
                Err(scheme_not_enabled("artifact"))
            }
            Err(ResourceFailure::Resolver(
                uri,
                crate::tools::resource_uri::ResolveError::NotFound,
            )) if uri.kind == ResourceKind::Artifact => {
                Err(format!("artifact not found: {ARTIFACT_SCHEME}{}", uri.id))
            }
            Err(ResourceFailure::Resolver(
                uri,
                crate::tools::resource_uri::ResolveError::Expired,
            )) if uri.kind == ResourceKind::Artifact => Err(format!(
                "artifact expired: {ARTIFACT_SCHEME}{} (past its retention horizon)",
                uri.id
            )),
            Err(failure) => Err(failure.to_string()),
        }
    }

    /// Resolve an `artifact://<id>` path against the session store.
    ///
    /// Two window shapes, selected by the arguments:
    ///
    /// - **Byte range** (`byte_offset`/`byte_limit`): returns the exact bytes
    ///   `[byte_offset, byte_offset + byte_limit)` of the artifact, losslessly,
    ///   with `total_bytes` and the next `byte_offset` when more remain. This is
    ///   the continuation path for large reads and the only shape that handles
    ///   binary or split UTF-8 correctly.
    /// - **Line window** (`offset`/`limit`, 1-based): legacy lines joined by
    ///   `\n`, no gutter. Oversized windows return a bounded exact byte page
    ///   from the selected starting line, with a byte continuation instead of
    ///   a truncated line. Non-UTF-8 line windows are refused with a pointer
    ///   to byte ranges, never silently corrupted.
    ///
    /// An unwindowed read is bounded at [`MAX_ARTIFACT_READ_BYTES`] with a
    /// continuation; the model pages through the body instead of receiving a
    /// transcript-capped blob whose tail it could never reach.
    fn read_artifact(
        bytes: &[u8],
        offset: Option<usize>,
        limit: Option<usize>,
        byte_offset: Option<u64>,
        byte_limit: Option<u64>,
    ) -> Result<AgentToolResult, String> {
        let total = bytes.len();
        if byte_offset.is_some() || byte_limit.is_some() {
            let start = byte_offset.unwrap_or(0).min(total as u64) as usize;
            let span = byte_limit
                .unwrap_or(MAX_ARTIFACT_RANGE_BYTES as u64)
                .min(MAX_ARTIFACT_RANGE_BYTES as u64) as usize;
            let end = start.saturating_add(span).min(total);
            return Ok(byte_range_result(&bytes[start..end], start, total));
        }
        let text = match std::str::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => {
                return Err(format!(
                    "artifact is not valid UTF-8; read it with byte_offset/byte_limit \
                     ({RANGE_ENCODING} encoded, reversible)"
                ))
            }
        };
        if offset.is_none() && limit.is_none() {
            if total <= MAX_ARTIFACT_READ_BYTES {
                // Small body: the exact spilled bytes, byte-for-byte.
                return Ok(AgentToolResult::text(text.to_string()));
            }
            // Large body: a bounded prefix plus the continuation.
            return Ok(byte_range_result(
                &bytes[..MAX_ARTIFACT_READ_BYTES],
                0,
                total,
            ));
        }

        let lines: Vec<&str> = text.lines().collect();
        let start = offset
            .map(|o| o.saturating_sub(1))
            .unwrap_or(0)
            .min(lines.len());
        let end = limit
            .map(|l| std::cmp::min(start.saturating_add(l), lines.len()))
            .unwrap_or(lines.len());
        let window = lines[start..end].join("\n");
        if window.len() > MAX_ARTIFACT_READ_BYTES {
            // Oversized legacy windows switch to exact bytes at the selected
            // line's original position, so a long line is never stranded.
            let byte_start = lines.get(start).map_or(total, |line| {
                line.as_ptr() as usize - text.as_ptr() as usize
            });
            let byte_end = byte_start
                .saturating_add(MAX_ARTIFACT_READ_BYTES)
                .min(total);
            return Ok(byte_range_result(
                &bytes[byte_start..byte_end],
                byte_start,
                total,
            ));
        }
        Ok(AgentToolResult::text(window))
    }
}

/// Render one exact byte slice of an artifact with its position and the
/// continuation for the rest of the body.
///
/// Encoding, documented and reversible:
///
/// - A slice that is valid UTF-8 **and** carries no control characters other
///   than `\n`, `\t` is returned as text in a `[bytes START-END of TOTAL]`
///   envelope followed by `[continue with byte_offset=END]` when bytes remain.
/// - Any other slice — binary, or a UTF-8 range that splits a multibyte
///   character — is returned under `content_encoding: base64` as standard
///   base64 (RFC 4648, with padding) of exactly `END - START` bytes. Decode
///   with any base64 decoder to get the original bytes back; concatenating the
///   decoded bodies of consecutive ranges reconstructs the artifact exactly.
fn byte_range_result(slice: &[u8], start: usize, total: usize) -> AgentToolResult {
    let end = start + slice.len();
    let printable = std::str::from_utf8(slice).is_ok_and(|text| {
        text.chars()
            .all(|c| c == '\n' || c == '\t' || !c.is_control())
    });
    let mut buf = if printable {
        format!(
            "[bytes {start}-{end} of {total}]\n{}",
            std::str::from_utf8(slice).unwrap_or_default()
        )
    } else {
        format!(
            "[bytes {start}-{end} of {total} · content_encoding: {RANGE_ENCODING}]\n{}",
            base64::engine::general_purpose::STANDARD.encode(slice)
        )
    };
    if end < total {
        buf.push_str(&format!("[continue with byte_offset={end}]\n"));
    }
    AgentToolResult::text(buf)
}

#[async_trait]
impl AgentTool for ReadTool {
    fn execute_timeout(&self, _args: &Value) -> std::time::Duration {
        std::time::Duration::from_secs(120)
    }

    fn name(&self) -> &str {
        "read"
    }
    fn concurrency(&self) -> crate::types::Concurrency {
        crate::types::Concurrency::Shared
    }
    fn description(&self) -> &str {
        "Read the contents of a file from disk. Returns text content with optional line numbers."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Absolute or relative path to the file"},
                "offset": {"type": "integer", "description": "Line offset (1-based), optional"},
                "limit": {"type": "integer", "description": "Max number of lines, optional"},
                "byte_offset": {"type": "integer", "description": "Artifact reads only: exact byte offset of the range to return. Returns the raw bytes (base64 when not printable text) plus the next byte_offset; exclusive with offset/limit."},
                "byte_limit": {"type": "integer", "description": "Artifact reads only: max bytes in the returned range (default and cap 24384; encoded pages fit the transcript boundary)."}
            },
            "required": ["path"]
        })
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or("missing 'path'")?;
        let offset = args
            .get("offset")
            .and_then(|v| v.as_u64())
            .map(|v| v as usize);
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|v| v as usize);
        let byte_offset = args.get("byte_offset").and_then(|v| v.as_u64());
        let byte_limit = args.get("byte_limit").and_then(|v| v.as_u64());

        // Typed resource routing (RS01) precedes any I/O. A resource URI is
        // resolved by its registered authority here; a resource-shaped path is
        // never handed to the filesystem.
        if let Some(resolved) = self.route(path)? {
            if (byte_offset.is_some() || byte_limit.is_some())
                && (offset.is_some() || limit.is_some())
            {
                return Err("artifact read accepts a byte range or a line window, not both".into());
            }
            return Self::read_artifact(
                resolved.exact_bytes(),
                offset,
                limit,
                byte_offset,
                byte_limit,
            );
        }

        let display_path = path.to_string();
        let path = resolve_against_cwd(self.cwd.as_deref(), path);

        // Bounded read: load at most `max_bytes` — never the whole of an
        // arbitrarily large file. `read_to_string` before this loaded multi-GB
        // logs wholesale into daemon RAM (and the full content then rode the
        // ToolExecutionEnd event onto the SSE bus).
        let (text, file_len, byte_capped) = read_capped(&path, self.max_bytes)
            .await
            .map_err(|e| format!("read {display_path}: {e}"))?;
        let lines: Vec<&str> = text.lines().collect();
        // Clamp start to the line count: a model-supplied `offset` past EOF must
        // yield an empty read, not a `start > end` slice panic that tears down
        // the turn. `saturating_add` guards a huge `limit` from overflowing usize.
        let start = offset
            .map(|o| o.saturating_sub(1))
            .unwrap_or(0)
            .min(lines.len());
        // No explicit `limit` defaults to a bounded window, not the whole file.
        let end = std::cmp::min(
            start.saturating_add(limit.unwrap_or(DEFAULT_LINE_LIMIT)),
            lines.len(),
        );

        let mut buf = String::new();
        // Hashline harness: prefix a `[path#HASH]` content tag and record the
        // snapshot so `hashline_edit` can validate/recover against exactly what
        // the model saw. The hash is over the WHOLE file (not the shown slice);
        // `seen_lines` records the slice actually surfaced. A byte-capped read
        // did NOT see the whole file, so recording a whole-file snapshot would
        // be a lie the recovery path later trips over — skip it.
        if !byte_capped {
            if let Some(store) = &self.snapshots {
                if let Ok(mut store) = store.lock() {
                    // record() computes the hash; use it for the header too.
                    let hash =
                        store.record(&display_path, &text, [(start + 1, end.max(start + 1))]);
                    buf.push_str(&format!("[{display_path}#{hash}]\n"));
                }
            }
        }
        for (i, line) in lines[start..end].iter().enumerate() {
            let shown: std::borrow::Cow<'_, str> = clip_line(line);
            buf.push_str(&format!("{:>5}\t{}\n", start + i + 1, shown));
        }
        // Say when there is more than what was shown, so the model paginates
        // instead of concluding the file ends here.
        if end < lines.len() {
            buf.push_str(&format!(
                "[showing lines {}-{} of {}; continue with offset={}]\n",
                start + 1,
                end,
                lines.len(),
                end + 1
            ));
        }
        if byte_capped {
            buf.push_str(&format!(
                "[file read capped at {} of {} bytes; content beyond this point not shown]\n",
                self.max_bytes, file_len
            ));
        }
        Ok(AgentToolResult::text(buf))
    }
}

/// Read at most `max_bytes` of the file at `path`. Returns the decoded text,
/// the file's TOTAL length on disk, and whether the read stopped at the cap.
///
/// A capped read can cut mid-way through a multibyte UTF-8 char; the partial
/// trailing char is dropped. An *uncapped* read of invalid UTF-8 stays an error
/// (same contract as the old `read_to_string`).
async fn read_capped(
    path: &std::path::Path,
    max_bytes: u64,
) -> Result<(String, u64, bool), String> {
    use tokio::io::AsyncReadExt;
    let meta = fs::metadata(path).await.map_err(|e| e.to_string())?;
    let file_len = meta.len();
    let file = fs::File::open(path).await.map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(std::cmp::min(file_len, max_bytes) as usize);
    file.take(max_bytes)
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| e.to_string())?;
    let capped = file_len > max_bytes;
    let text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(e) if capped => {
            // The cap split a multibyte char at the very end — drop the partial.
            let valid = e.utf8_error().valid_up_to();
            let mut bytes = e.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).map_err(|_| "file is not valid UTF-8".to_string())?
        }
        Err(_) => return Err("stream did not contain valid UTF-8".to_string()),
    };
    Ok((text, file_len, capped))
}

/// Clip a single line to [`MAX_LINE_CHARS`] chars with an explicit marker, so
/// one minified-bundle line can't put 100 KB into a single result row.
fn clip_line(line: &str) -> std::borrow::Cow<'_, str> {
    match line.char_indices().nth(MAX_LINE_CHARS) {
        Some((cut, _)) => std::borrow::Cow::Owned(format!("{}… [line clipped]", &line[..cut])),
        None => std::borrow::Cow::Borrowed(line),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pull the first text block out of a tool result.
    fn body(r: &AgentToolResult) -> &str {
        r.content.first().and_then(|c| c.as_text()).unwrap_or("")
    }

    /// Regression: a model-supplied `offset` past EOF must return an empty read,
    /// not a `start > end` slice panic that tears the turn down.
    #[tokio::test]
    async fn offset_past_eof_is_empty_not_panic() {
        let dir = std::env::temp_dir().join(format!("ocean-read-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir).await;
        let file = dir.join("three.txt");
        fs::write(&file, "a\nb\nc\n").await.unwrap();
        let tool = ReadTool::new();

        // offset way past the 3 lines, no limit
        let r = tool
            .execute(
                "1",
                json!({ "path": file.to_string_lossy(), "offset": 100 }),
            )
            .await
            .expect("must not error");
        assert_eq!(body(&r).trim(), "", "past-EOF offset → empty");

        // offset past EOF WITH a limit (end clamps below start without the fix)
        let r = tool
            .execute(
                "2",
                json!({ "path": file.to_string_lossy(), "offset": 100, "limit": 5 }),
            )
            .await
            .expect("must not error");
        assert_eq!(body(&r).trim(), "", "past-EOF offset+limit → empty");

        // sanity: a normal in-range read still works
        let r = tool
            .execute("3", json!({ "path": file.to_string_lossy(), "offset": 2 }))
            .await
            .unwrap();
        assert!(body(&r).contains("b") && body(&r).contains("c"));
        let _ = fs::remove_dir_all(&dir).await;
    }

    fn tmp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ocean-read-{tag}-{}", std::process::id()))
    }

    /// With no `limit`, only DEFAULT_LINE_LIMIT lines return, plus a note that
    /// more remain. Pre-fix, no-limit dumped the whole file.
    #[tokio::test]
    async fn no_limit_defaults_to_bounded_window_with_note() {
        let dir = tmp_dir("deflimit");
        let _ = fs::create_dir_all(&dir).await;
        let file = dir.join("big.txt");
        let content: String = (1..=DEFAULT_LINE_LIMIT + 500)
            .map(|i| format!("line{i}\n"))
            .collect();
        fs::write(&file, content).await.unwrap();

        let r = ReadTool::new()
            .execute("1", json!({ "path": file.to_string_lossy() }))
            .await
            .unwrap();
        let text = body(&r);
        assert!(
            text.contains(&format!("line{DEFAULT_LINE_LIMIT}")),
            "last in-window line shown"
        );
        assert!(
            !text.contains(&format!("line{}\n", DEFAULT_LINE_LIMIT + 1)),
            "beyond-window line must not be shown"
        );
        assert!(
            text.contains(&format!("continue with offset={}", DEFAULT_LINE_LIMIT + 1)),
            "pagination note present: …{}",
            &text[text.len().saturating_sub(200)..]
        );
        let _ = fs::remove_dir_all(&dir).await;
    }

    /// A file larger than the byte cap is read only up to the cap, with an
    /// explicit note. Pre-fix, the whole file was loaded into memory.
    #[tokio::test]
    async fn oversized_file_is_byte_capped_with_note() {
        let dir = tmp_dir("bytecap");
        let _ = fs::create_dir_all(&dir).await;
        let file = dir.join("huge.txt");
        // 64 KiB of lines against a 16 KiB cap (test-shrunk).
        let content: String = (1..=4096)
            .map(|i| format!("row-{i:05}-padding\n"))
            .collect();
        fs::write(&file, &content).await.unwrap();

        let mut tool = ReadTool::new();
        tool.max_bytes = 16 * 1024;
        let r = tool
            .execute("1", json!({ "path": file.to_string_lossy() }))
            .await
            .expect("capped read succeeds");
        let text = body(&r);
        assert!(
            text.contains("file read capped at 16384"),
            "cap note present: …{}",
            &text[text.len().saturating_sub(200)..]
        );
        assert!(text.contains("row-00001"), "head of file shown");
        assert!(!text.contains("row-04096"), "tail beyond cap not shown");
        let _ = fs::remove_dir_all(&dir).await;
    }

    /// One giant line is clipped at MAX_LINE_CHARS with a marker — a minified
    /// bundle line can't put 100 KB into a single result row.
    #[tokio::test]
    async fn giant_single_line_is_clipped() {
        let dir = tmp_dir("clip");
        let _ = fs::create_dir_all(&dir).await;
        let file = dir.join("minified.js");
        let giant = "x".repeat(10_000);
        fs::write(&file, format!("short\n{giant}\n")).await.unwrap();

        let r = ReadTool::new()
            .execute("1", json!({ "path": file.to_string_lossy() }))
            .await
            .unwrap();
        let text = body(&r);
        assert!(text.contains("[line clipped]"), "clip marker present");
        assert!(
            text.len() < 5_000,
            "clipped output stays small, got {} bytes",
            text.len()
        );
        let _ = fs::remove_dir_all(&dir).await;
    }

    // ---- RS01: typed resource routing -------------------------------------

    fn artifact_tool(body: &str) -> (ReadTool, String) {
        let store = crate::artifacts::new_shared();
        let id = store.lock().unwrap().put("bash", body);
        (ReadTool::new().with_artifacts(store), id)
    }

    #[test]
    fn artifact_pages_fit_transcript_and_reconstruct_exactly() {
        for bytes in [
            "x".repeat(100_000).into_bytes(),
            "line\r\n".repeat(20_000).into_bytes(),
            "€".repeat(40_000).into_bytes(),
            vec![0xff; 100_000],
        ] {
            for unwindowed in [false, true] {
                if unwindowed && std::str::from_utf8(&bytes).is_err() {
                    continue;
                }
                let mut recovered = Vec::new();
                while recovered.len() < bytes.len() {
                    let start = recovered.len();
                    let result = ReadTool::read_artifact(
                        &bytes,
                        None,
                        None,
                        (!unwindowed || start != 0).then_some(start as u64),
                        (!unwindowed || start != 0).then_some(u64::MAX),
                    )
                    .unwrap();
                    let shown = result.content[0].as_text().unwrap();
                    assert!(shown.len() < 32 * 1024, "encoded page fits transcript");
                    let (header, payload) = shown.split_once('\n').unwrap();
                    let payload = payload
                        .rsplit_once("[continue with byte_offset=")
                        .map_or(payload, |(payload, _)| payload);
                    let page = if header.contains("content_encoding: base64") {
                        base64::engine::general_purpose::STANDARD
                            .decode(payload)
                            .unwrap()
                    } else {
                        payload.as_bytes().to_vec()
                    };
                    assert!(!page.is_empty());
                    recovered.extend_from_slice(&page);
                    if recovered.len() < bytes.len() {
                        assert!(shown.ends_with(&format!(
                            "[continue with byte_offset={}]\n",
                            recovered.len()
                        )));
                    }
                }
                assert_eq!(recovered, bytes);
            }
            if std::str::from_utf8(&bytes).is_ok() {
                let result =
                    ReadTool::read_artifact(&bytes, Some(1), Some(100_000), None, None).unwrap();
                let shown = result.content[0].as_text().unwrap();
                assert!(shown.len() < 32 * 1024);
                assert!(shown.contains("[continue with byte_offset="));
            }
        }
    }

    /// Existing `artifact://<id>` references keep working through the typed
    /// resolver: full read, line window, and the exact legacy miss wording.
    #[tokio::test]
    async fn artifact_references_resolve_through_the_registry() {
        let (tool, id) = artifact_tool("l1\nl2\nl3\n");
        let r = tool
            .execute("1", json!({ "path": format!("artifact://{id}") }))
            .await
            .unwrap();
        assert_eq!(body(&r), "l1\nl2\nl3\n", "full read is byte-exact");

        let r = tool
            .execute(
                "2",
                json!({ "path": format!("artifact://{id}"), "offset": 2, "limit": 1 }),
            )
            .await
            .unwrap();
        assert_eq!(body(&r), "l2", "line window preserved");

        let err = tool
            .execute("3", json!({ "path": "artifact://missing-1" }))
            .await
            .unwrap_err();
        assert_eq!(err, "artifact not found: artifact://missing-1");
    }

    /// Malformed, encoded, traversal and deep artifact references are refused
    /// with an error instead of reaching the store or the filesystem.
    #[tokio::test]
    async fn malformed_artifact_references_are_refused_not_read_from_disk() {
        let dir = tmp_dir("rs01-malformed");
        let _ = fs::create_dir_all(&dir).await;
        // A real file that a traversal-ish reference could otherwise reach.
        fs::write(dir.join("a1"), "on disk").await.unwrap();
        let store = crate::artifacts::new_shared();
        store.lock().unwrap().put("bash", "in store");
        let tool = ReadTool::for_cwd(dir.clone()).with_artifacts(store);
        for bad in [
            "artifact://../a1",
            "artifact://a1/..",
            "artifact://%2e%2e%2fa1",
            "artifact://a1%2Fdiff",
            "artifact://a1/diff",
            "artifact://",
            "artifact://a1/",
        ] {
            let err = tool.execute("x", json!({ "path": bad })).await.unwrap_err();
            assert!(
                !err.contains("on disk") && !err.contains("No such file"),
                "{bad} must not become a disk read, got: {err}"
            );
            assert!(
                err.starts_with("resource URI") || err.starts_with("unknown resource scheme"),
                "{bad} should be a URI error, got: {err}"
            );
        }
        let _ = fs::remove_dir_all(&dir).await;
    }

    /// An unknown scheme never falls through to a path or shell: with a store
    /// bound or without one, and even when a same-named file exists on disk.
    /// The on-disk collision fixtures are Unix-only; the refusal assertions
    /// run on every platform.
    #[tokio::test]
    async fn unknown_schemes_never_fall_through_to_paths() {
        let dir = tmp_dir("rs01-unknown");
        let _ = fs::create_dir_all(&dir).await;
        // Literal files whose names are URI-shaped relative paths. If an
        // unknown scheme were treated as a path, these reads would succeed.
        // `dir.join("skill://x")` is `dir/skill:/x`, so the `scheme:` parent
        // directory has to exist before the fixture file is written. A `:` is
        // not a valid name character on Windows, so these fixtures cannot be
        // created there. The refusal assertions below still hold without
        // them: a fall-through would surface as a disk-read error instead of
        // a URI error.
        #[cfg(unix)]
        for raw in ["skill://x", "https://x", "rule://name"] {
            let file = dir.join(raw);
            fs::create_dir_all(file.parent().unwrap()).await.unwrap();
            fs::write(&file, "leaked").await.unwrap();
        }

        let store = crate::artifacts::new_shared();
        let bound = ReadTool::for_cwd(dir.clone()).with_artifacts(store);
        let unbound = ReadTool::for_cwd(dir.clone());

        for scheme in [
            "skill", "session", "worker", "pr", "https", "file", "rule", "local",
        ] {
            let raw = if scheme == "rule" {
                "rule://name".to_string()
            } else {
                format!("{scheme}://x")
            };
            let err = bound
                .execute("b", json!({ "path": raw }))
                .await
                .unwrap_err();
            assert!(
                err.starts_with("unknown resource scheme")
                    || err.ends_with("not enabled for this session"),
                "bound {raw} → {err}"
            );
            assert!(!err.contains("leaked"));
            let err = unbound
                .execute("u", json!({ "path": raw }))
                .await
                .unwrap_err();
            assert!(
                err.starts_with("unknown resource scheme")
                    || err.ends_with("not enabled for this session"),
                "unbound {raw} → {err}"
            );
            assert!(!err.contains("leaked"), "{raw} was read from disk");
        }
        // A plain relative path still reads normally.
        fs::write(dir.join("plain.txt"), "fine").await.unwrap();
        let r = bound
            .execute("p", json!({ "path": "plain.txt" }))
            .await
            .unwrap();
        assert!(body(&r).contains("fine"));
        let _ = fs::remove_dir_all(&dir).await;
    }

    /// With no store bound, `artifact://` keeps the classic contract: an
    /// ordinary (failing) file read — but only for that scheme.
    #[tokio::test]
    async fn unbound_artifact_scheme_keeps_the_classic_failing_read() {
        let tool = ReadTool::for_cwd(tmp_dir("rs01-unbound-none"));
        let err = tool
            .execute("1", json!({ "path": "artifact://a1" }))
            .await
            .unwrap_err();
        assert!(
            err.starts_with("read artifact://a1:"),
            "classic contract is a failing disk read naming the path, got: {err}"
        );
        assert!(!err.contains("artifact not found"));
    }
}
