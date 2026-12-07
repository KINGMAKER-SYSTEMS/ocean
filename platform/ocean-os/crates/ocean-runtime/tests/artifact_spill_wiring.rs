//! End-to-end wiring test for W3 output-meta + artifact spill through the real
//! tool path: `BuiltinProvider` under an artifact-spill `SessionContext` →
//! `tools_for_session` wraps every tool in the spill decorator → a tool whose
//! output exceeds the threshold returns a truncated HEAD + notice while the full
//! output is spilled to the session store → `read artifact://<id>` reads it back.
//! Also proves the profile gate: with `artifacts: false`, output is byte-for-byte
//! unchanged and `artifact://` does not resolve.
//!
//! Durable recovery (issue #517): a registry built with a durable artifact root
//! writes every finalized spill through the real store, and a registry
//! recreated against the same state after all handles are gone recovers the
//! exact bytes — CRLF, trailing newlines and invalid UTF-8 included — while the
//! same URI in another session, a legacy id and an expired body are refused.

use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use ocean_runtime::capability::{
    BuiltinProvider, CapabilityRegistry, SessionContext, SPILL_HEAD_BYTES, SPILL_THRESHOLD_BYTES,
};
use ocean_runtime::tools::read::MAX_ARTIFACT_READ_BYTES;
use ocean_runtime::types::{AgentTool, AgentToolResult};
use serde_json::{json, Value};

fn body(r: &AgentToolResult) -> String {
    r.content
        .first()
        .and_then(|c| c.as_text())
        .unwrap_or("")
        .to_string()
}

/// A tool that echoes back a fixed body — lets us drive an over- or
/// under-threshold output deterministically through the decorator.
struct EchoTool {
    payload: String,
}
#[async_trait]
impl AgentTool for EchoTool {
    fn name(&self) -> &str {
        "echo"
    }
    fn description(&self) -> &str {
        "echo"
    }
    fn parameters(&self) -> Value {
        json!({ "type": "object" })
    }
    async fn execute(&self, _id: &str, _args: Value) -> Result<AgentToolResult, String> {
        Ok(AgentToolResult::text(self.payload.clone()))
    }
}

use ocean_runtime::capability::CapabilityProvider;

/// A provider offering the echo tool, so `tools_for_session` merges + decorates
/// it exactly like a real (MCP) provider's tool.
struct EchoProvider {
    payload: String,
}
#[async_trait]
impl CapabilityProvider for EchoProvider {
    fn id(&self) -> &str {
        "echo"
    }
    async fn tools(&self, _ctx: &SessionContext) -> Vec<Arc<dyn AgentTool>> {
        vec![Arc::new(EchoTool {
            payload: self.payload.clone(),
        })]
    }
}

/// A provider whose tool returns a text block from raw bytes, so a body that is
/// not valid UTF-8 can be driven through the spill decorator the way a lossy
/// decoder in a real tool would produce it.
struct RawProvider {
    payload: Vec<u8>,
}
#[async_trait]
impl CapabilityProvider for RawProvider {
    fn id(&self) -> &str {
        "raw"
    }
    async fn tools(&self, _ctx: &SessionContext) -> Vec<Arc<dyn AgentTool>> {
        struct Raw(Vec<u8>);
        #[async_trait]
        impl AgentTool for Raw {
            fn name(&self) -> &str {
                "raw"
            }
            fn description(&self) -> &str {
                "raw"
            }
            fn parameters(&self) -> Value {
                json!({ "type": "object" })
            }
            async fn execute(&self, _id: &str, _args: Value) -> Result<AgentToolResult, String> {
                Ok(AgentToolResult::text(
                    String::from_utf8_lossy(&self.0).to_string(),
                ))
            }
        }
        vec![Arc::new(Raw(self.payload.clone()))]
    }
}

fn spill_ctx(session: &str) -> SessionContext {
    SessionContext {
        cwd: std::env::temp_dir(),
        session_id: Some(session.into()),
        hashline: false,
        artifacts: true,
        code_intelligence: true,
        structural_edits: false,
        command_output_minimization: false,
        mutation_sink: None,
    }
}

async fn tool_named(
    reg: &CapabilityRegistry,
    ctx: &SessionContext,
    name: &str,
) -> Arc<dyn AgentTool> {
    reg.tools_for_session(ctx)
        .await
        .into_iter()
        .find(|t| t.name() == name)
        .unwrap_or_else(|| panic!("tool {name} present"))
}

/// Issue #517 durable fixture: write through the real registry, destroy every
/// handle, recreate against the same state and recover exact bytes.
fn durable_registry(root: &std::path::Path, payload: &str) -> CapabilityRegistry {
    CapabilityRegistry::new(vec![
        Arc::new(BuiltinProvider::with_artifact_state(root)),
        Arc::new(EchoProvider {
            payload: payload.to_string(),
        }),
    ])
}

fn spill_path(shown: &str) -> String {
    format!(
        "artifact://{}",
        shown
            .rsplit_once("read artifact://")
            .and_then(|(_, rest)| rest.split(']').next())
            .expect("artifact id in notice")
    )
}

/// Decode one `[bytes …]` range result back to its exact bytes.
fn decode_range(shown: &str) -> (usize, Vec<u8>) {
    let (header, body) = shown.split_once('\n').expect("range header");
    let body = body
        .rsplit_once("[continue with byte_offset=")
        .map_or(body, |(body, _)| body);
    let start = header
        .trim_start_matches("[bytes ")
        .split('-')
        .next()
        .unwrap()
        .parse()
        .expect("range start");
    if header.contains("content_encoding: base64") {
        (
            start,
            base64::engine::general_purpose::STANDARD
                .decode(body.trim_end_matches('\n'))
                .expect("base64 body"),
        )
    } else {
        (start, body.as_bytes().to_vec())
    }
}

async fn read_bytes(read: &Arc<dyn AgentTool>, path: &str) -> Vec<u8> {
    // An explicit byte range always pages: follow the byte continuation until
    // the artifact ends.
    let mut out = Vec::new();
    let mut offset = 0u64;
    loop {
        let out_text = body(
            &read
                .execute(
                    "range",
                    json!({ "path": path, "byte_offset": offset, "byte_limit": 4096 }),
                )
                .await
                .expect("byte range read"),
        );
        let (start, bytes) = decode_range(&out_text);
        assert_eq!(start as u64, offset, "range starts where it was asked");
        out.extend_from_slice(&bytes);
        match out_text.rsplit_once("[continue with byte_offset=") {
            Some((_, rest)) => {
                offset = rest.trim_end_matches("]\n").parse().expect("next offset");
            }
            None => break,
        }
    }
    out
}

#[tokio::test]
async fn oversized_output_spills_and_reads_back() {
    // A payload comfortably over the threshold, with real line structure so the
    // notice's "lines 1-N of M" is meaningful.
    let line = "the quick brown fox jumps over the lazy dog"; // 43 bytes + \n
    let total_lines = (SPILL_THRESHOLD_BYTES / (line.len() + 1)) + 200;
    let payload: String = (0..total_lines).map(|i| format!("{i}: {line}\n")).collect();
    assert!(
        payload.len() > SPILL_THRESHOLD_BYTES,
        "payload must exceed threshold"
    );

    let registry = CapabilityRegistry::new(vec![
        Arc::new(BuiltinProvider::new()),
        Arc::new(EchoProvider {
            payload: payload.clone(),
        }),
    ]);
    let ctx = spill_ctx("s-spill");

    // The echo tool (an MCP-style provider tool) is wrapped by the decorator.
    let echo = tool_named(&registry, &ctx, "echo").await;
    let out = echo.execute("1", json!({})).await.expect("echo ok");
    let shown = body(&out);

    // The model sees a truncated HEAD + a notice, far smaller than the full body.
    assert!(
        shown.len() < payload.len(),
        "output truncated for the model"
    );
    assert!(
        shown.contains("[output truncated: showing lines 1-"),
        "truncation notice present, got tail: {:?}",
        &shown[shown.len().saturating_sub(160)..]
    );
    assert!(
        shown.contains("full output: read artifact://"),
        "notice carries the artifact handle"
    );
    // The HEAD is real content (the model can act on it).
    assert!(
        shown.starts_with("0: the quick brown fox"),
        "head is the real output start"
    );

    // Extract the artifact id from the notice.
    let id = shown
        .rsplit_once("read artifact://")
        .and_then(|(_, rest)| rest.split(']').next())
        .expect("artifact id in notice")
        .to_string();

    // read artifact://<id> resolves the FULL output back, byte-for-byte.
    let read = tool_named(&registry, &ctx, "read").await;
    assert_eq!(
        read_bytes(&read, &format!("artifact://{id}")).await,
        payload.as_bytes()
    );

    // Offset/limit window the artifact by lines.
    let windowed = read
        .execute(
            "3",
            json!({ "path": format!("artifact://{id}"), "offset": 1, "limit": 2 }),
        )
        .await
        .expect("windowed artifact read ok");
    assert_eq!(
        body(&windowed),
        format!("0: {line}\n1: {line}").trim_end(),
        "line window returns the selected lines"
    );
}

#[tokio::test]
async fn restarted_provider_rejects_old_spill_links_after_new_spills() {
    let ctx = spill_ctx("same-session-after-restart");
    let mut old_paths = Vec::new();
    {
        let registry = CapabilityRegistry::new(vec![
            Arc::new(BuiltinProvider::new()),
            Arc::new(EchoProvider {
                payload: "old output\n".repeat(SPILL_THRESHOLD_BYTES),
            }),
        ]);
        let echo = tool_named(&registry, &ctx, "echo").await;
        for _ in 0..3 {
            let shown = body(&echo.execute("old", json!({})).await.unwrap());
            let path = shown.rsplit_once("read ").unwrap().1.trim_end_matches(']');
            old_paths.push(path.to_string());
        }
    } // All old provider/store handles are gone, as after a daemon restart.

    let payload = "new output\n".repeat(SPILL_THRESHOLD_BYTES);
    let registry = CapabilityRegistry::new(vec![
        Arc::new(BuiltinProvider::new()),
        Arc::new(EchoProvider {
            payload: payload.clone(),
        }),
    ]);
    let read = tool_named(&registry, &ctx, "read").await;
    let assert_missing = async |path: &str| {
        let error = read
            .execute("stale", json!({ "path": path }))
            .await
            .unwrap_err();
        assert_eq!(error, format!("artifact not found: {path}"));
    };
    for path in &old_paths {
        assert_missing(path).await;
    }
    let echo = tool_named(&registry, &ctx, "echo").await;
    for _ in 0..3 {
        let shown = body(&echo.execute("new", json!({})).await.unwrap());
        let path = shown.rsplit_once("read ").unwrap().1.trim_end_matches(']');
        assert_eq!(
            read_bytes(&read, path).await,
            payload.as_bytes(),
            "current links still round-trip"
        );
    }
    for path in old_paths
        .iter()
        .map(String::as_str)
        .chain(["artifact://a1", "artifact://a3"])
    {
        assert_missing(path).await;
    }
}

#[tokio::test]
async fn oversized_first_line_keeps_the_continuation_at_line_one() {
    // The first line alone exceeds both the 16,000-byte preview budget and the
    // 24,000-byte spill threshold (a payload under the threshold is never
    // bounded at all), then a second line follows. A prefix of line 1 is not
    // line 1: the continuation must stay at offset 1 so
    // `read artifact://<id> offset=1` lands on the start of the whole first
    // line, and nothing may claim lines were shown.
    let long_first = "x".repeat(SPILL_HEAD_BYTES.max(SPILL_THRESHOLD_BYTES) + 4_000);
    let payload = format!("{long_first}\nsecond line\n");
    assert!(
        payload.len() > SPILL_THRESHOLD_BYTES,
        "fixture must cross the spill threshold to be bounded"
    );
    // Past the artifact read cap, so the oversized line window below comes back
    // as a bounded byte page with a byte continuation instead of whole lines.
    assert!(
        payload.len() > MAX_ARTIFACT_READ_BYTES,
        "fixture must also exceed one artifact page"
    );
    let registry = CapabilityRegistry::new(vec![
        Arc::new(BuiltinProvider::new()),
        Arc::new(EchoProvider {
            payload: payload.clone(),
        }),
    ]);
    let ctx = spill_ctx("s-long-first-line");

    let echo = tool_named(&registry, &ctx, "echo").await;
    let out = echo.execute("1", json!({})).await.expect("echo ok");
    let shown = body(&out);
    assert!(
        shown.contains("showing nothing of 2"),
        "no line is claimed as shown, got: {shown}"
    );
    assert!(
        !shown.contains('x'),
        "a prefix of the over-budget first line is not a shown line, got: {shown}"
    );
    let meta = out
        .output_meta()
        .expect("spilled result carries output meta");
    let truncation = meta.truncation.as_ref().expect("preview was truncated");
    assert_eq!(truncation.shown_lines, 0);
    assert_eq!(
        truncation.next_offset,
        Some(1),
        "following the footer lands on the unseen first line"
    );
    assert_eq!(truncation.shown_summary(), "lines none");

    // The footer's offset is the real continuation: the artifact read at
    // offset 1 lands on the whole first line, not a remainder of it. The body
    // is larger than one artifact page, so the line window comes back as an
    // exact byte page starting at byte 0 — the start of line 1, which was
    // never shown — and pages forward by bytes from there.
    let footer = meta.footer().expect("truncated results carry a footer");
    assert!(footer.contains("continue with offset=1"), "{footer}");
    let id = shown
        .rsplit_once("read artifact://")
        .and_then(|(_, rest)| rest.split(']').next())
        .expect("artifact id in notice")
        .to_string();
    let read = tool_named(&registry, &ctx, "read").await;
    let continued = read
        .execute(
            "2",
            json!({ "path": format!("artifact://{id}"), "offset": 1 }),
        )
        .await
        .expect("continued artifact read ok");
    let shown = body(&continued);
    let (start, first_page) = decode_range(&shown);
    assert_eq!(
        start, 0,
        "offset 1 pages from byte 0: the first line was never shown, got: {shown:?}"
    );
    let next = shown
        .rsplit_once("[continue with byte_offset=")
        .map(|(_, rest)| {
            rest.trim_end_matches("]\n")
                .parse::<u64>()
                .expect("next offset")
        })
        .expect("a body over one page continues by bytes");
    assert_eq!(
        next as usize,
        first_page.len(),
        "the byte continuation resumes where the page ended"
    );
    assert_eq!(
        first_page.len(),
        MAX_ARTIFACT_READ_BYTES,
        "one full page is returned, no more"
    );
    assert!(
        long_first.as_bytes().starts_with(&first_page),
        "the page is the start of line 1"
    );
    assert!(
        !shown.contains("second line"),
        "the second line is past the first page"
    );

    // Follow the byte continuation to the end; the pages reconstruct the
    // exact spilled output, first line and second line alike.
    let mut recovered = first_page;
    let mut offset = next;
    loop {
        let text = body(
            &read
                .execute(
                    "3",
                    json!({ "path": format!("artifact://{id}"), "byte_offset": offset }),
                )
                .await
                .expect("byte continuation read"),
        );
        let (start, bytes) = decode_range(&text);
        assert_eq!(start as u64, offset, "page starts where it was asked");
        recovered.extend_from_slice(&bytes);
        match text.rsplit_once("[continue with byte_offset=") {
            Some((_, rest)) => offset = rest.trim_end_matches("]\n").parse().expect("next offset"),
            None => break,
        }
    }
    assert_eq!(
        recovered,
        payload.as_bytes(),
        "byte continuation reconstructs the exact spilled output, first line and all"
    );
}

#[tokio::test]
async fn under_threshold_output_is_untouched() {
    let payload = "small output".to_string();
    let registry = CapabilityRegistry::new(vec![
        Arc::new(BuiltinProvider::new()),
        Arc::new(EchoProvider {
            payload: payload.clone(),
        }),
    ]);
    let ctx = spill_ctx("s-small");

    let echo = tool_named(&registry, &ctx, "echo").await;
    let out = echo.execute("1", json!({})).await.expect("echo ok");
    assert_eq!(
        body(&out),
        payload,
        "under-threshold output passes through verbatim"
    );
}

#[tokio::test]
async fn profile_off_is_byte_identical_and_no_artifact_scheme() {
    // Same oversized payload, but artifacts OFF: the decorator is not applied, so
    // output is byte-for-byte the raw tool result and `artifact://` does not
    // resolve (it falls through to a failing disk read).
    let payload: String = "x".repeat(SPILL_THRESHOLD_BYTES * 2);
    let registry = CapabilityRegistry::new(vec![
        Arc::new(BuiltinProvider::new()),
        Arc::new(EchoProvider {
            payload: payload.clone(),
        }),
    ]);
    let ctx = SessionContext {
        cwd: std::env::temp_dir(),
        session_id: Some("s-off".into()),
        hashline: false,
        artifacts: false,
        code_intelligence: true,
        structural_edits: false,
        command_output_minimization: false,
        mutation_sink: None,
    };

    let echo = tool_named(&registry, &ctx, "echo").await;
    let out = echo.execute("1", json!({})).await.expect("echo ok");
    assert_eq!(
        body(&out),
        payload,
        "off-profile output is unchanged (no truncation)"
    );

    // read of an artifact:// path with the profile off is a plain (failing) read,
    // not a store resolution.
    let read = tool_named(&registry, &ctx, "read").await;
    let err = read
        .execute("2", json!({ "path": "artifact://a1" }))
        .await
        .expect_err("artifact:// is not a store lookup when the profile is off");
    assert!(
        !err.contains("artifact not found"),
        "off-profile must not consult the store, got: {err}"
    );
}

// ---- issue #517: durable recovery across runtime restarts --------------------

fn durable_ctx(session: &str) -> SessionContext {
    spill_ctx(session)
}

#[tokio::test]
async fn finalized_spills_recover_exact_bytes_after_restart() {
    let state = tempfile::tempdir().unwrap();
    let root = state.path().join("state");
    std::fs::create_dir_all(&root).unwrap();
    let ctx = durable_ctx("session-a");

    // CRLF, a trailing newline and plain lines: every byte must survive.
    let crlf = format!(
        "row one\r\nrow two\r\n{}",
        "z".repeat(SPILL_THRESHOLD_BYTES)
    );
    let trailing = format!("{}\n\n\n", "t".repeat(SPILL_THRESHOLD_BYTES + 10));
    let mut paths = Vec::new();
    {
        let registry = durable_registry(&root, &crlf);
        let echo = tool_named(&registry, &ctx, "echo").await;
        let shown = body(&echo.execute("1", json!({})).await.unwrap());
        paths.push(spill_path(&shown));
        drop(registry);
        let registry = durable_registry(&root, &trailing);
        let echo = tool_named(&registry, &ctx, "echo").await;
        let shown = body(&echo.execute("2", json!({})).await.unwrap());
        paths.push(spill_path(&shown));
    } // Every provider, store and tool handle is gone: the restart boundary.

    let registry = durable_registry(&root, "unused after restart");
    let read = tool_named(&registry, &ctx, "read").await;
    assert_eq!(
        read_bytes(&read, &paths[0]).await,
        crlf.as_bytes(),
        "CRLF body is exact"
    );
    assert_eq!(
        read_bytes(&read, &paths[1]).await,
        trailing.as_bytes(),
        "trailing newlines are exact"
    );
    // The legacy full read (no window) still returns the exact text.
    let back = read
        .execute("3", json!({ "path": &paths[0] }))
        .await
        .unwrap();
    assert_eq!(body(&back).as_bytes(), crlf.as_bytes());

    // New spills after the restart still round-trip and never alias old ids.
    let fresh_payload = "fresh after restart\n".repeat(SPILL_THRESHOLD_BYTES);
    let registry = durable_registry(&root, &fresh_payload);
    let echo = tool_named(&registry, &ctx, "echo").await;
    let shown = body(&echo.execute("4", json!({})).await.unwrap());
    let fresh = spill_path(&shown);
    assert!(!paths.contains(&fresh), "a new spill gets a new id");
    let read = tool_named(&registry, &ctx, "read").await;
    assert_eq!(read_bytes(&read, &fresh).await, fresh_payload.as_bytes());
}

#[tokio::test]
async fn same_uri_in_another_session_is_refused_without_existence_leak() {
    let state = tempfile::tempdir().unwrap();
    let root = state.path().join("state");
    let payload = "private session body\n".repeat(SPILL_THRESHOLD_BYTES / 10);
    let path = {
        let registry = durable_registry(&root, &payload);
        let ctx = durable_ctx("owner-session");
        let echo = tool_named(&registry, &ctx, "echo").await;
        spill_path(&body(&echo.execute("1", json!({})).await.unwrap()))
    };

    // Another session in a fresh runtime shares the durable root but may not
    // read the owner's artifact: same wording as any missing id.
    let registry = durable_registry(&root, "x");
    let other = durable_ctx("other-session");
    let read = tool_named(&registry, &other, "read").await;
    let error = read
        .execute("2", json!({ "path": &path }))
        .await
        .unwrap_err();
    assert_eq!(error, format!("artifact not found: {path}"));
    // Byte-range reads fail identically: no oracle through the range path.
    let error = read
        .execute(
            "3",
            json!({ "path": &path, "byte_offset": 0, "byte_limit": 16 }),
        )
        .await
        .unwrap_err();
    assert_eq!(error, format!("artifact not found: {path}"));

    // The owning session still recovers it.
    let read = tool_named(&registry, &durable_ctx("owner-session"), "read").await;
    assert_eq!(read_bytes(&read, &path).await, payload.as_bytes());
}

#[tokio::test]
async fn legacy_ids_and_garbage_never_resolve_and_never_touch_disk() {
    let state = tempfile::tempdir().unwrap();
    let root = state.path().join("state");
    let registry = durable_registry(&root, "x");
    let read = tool_named(&registry, &durable_ctx("s-legacy"), "read").await;
    for path in [
        "artifact://a1",
        "artifact://a2",
        "artifact://a3",
        "artifact://1",
        "artifact://-",
    ] {
        let error = read
            .execute("l", json!({ "path": path }))
            .await
            .unwrap_err();
        assert_eq!(error, format!("artifact not found: {path}"));
    }
    // Traversal-shaped ids are URI errors before any path is built.
    for bad in [
        "artifact://../a1",
        "artifact://a1/..",
        "artifact://a1%2Fdiff",
    ] {
        let error = read.execute("t", json!({ "path": bad })).await.unwrap_err();
        assert!(error.starts_with("resource URI"), "{bad} → {error}");
    }
    assert_eq!(
        std::fs::read_dir(root.join("artifacts"))
            .map(|d| d.count())
            .unwrap_or(0),
        0,
        "refused references create no durable state"
    );
}

#[tokio::test]
async fn expired_and_missing_bodies_are_explicit() {
    let state = tempfile::tempdir().unwrap();
    let root = state.path().join("state");
    let payload = "expiring body\n".repeat(SPILL_THRESHOLD_BYTES / 5);
    let path = {
        let registry = durable_registry(&root, &payload);
        let ctx = durable_ctx("s-expire");
        let echo = tool_named(&registry, &ctx, "echo").await;
        spill_path(&body(&echo.execute("1", json!({})).await.unwrap()))
    };

    // A body past its retention horizon reports expired, not found.
    let file = std::fs::read_dir(root.join("artifacts").join("s-expire"))
        .unwrap()
        .filter_map(Result::ok)
        .find(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(path.strip_prefix("artifact://").unwrap())
        })
        .expect("durable body on disk")
        .path();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * 60 * 24 * 3);
    let stamped = std::fs::File::options().write(true).open(&file).unwrap();
    stamped.set_modified(old).unwrap();
    drop(stamped);

    let retained = "retained body\n".repeat(SPILL_THRESHOLD_BYTES);
    let retained_path = {
        let registry = durable_registry(&root, &retained);
        let echo = tool_named(&registry, &durable_ctx("s-expire"), "echo").await;
        spill_path(&body(&echo.execute("retained", json!({})).await.unwrap()))
    };
    let registry = durable_registry(&root, "x");
    let read = tool_named(&registry, &durable_ctx("s-expire"), "read").await;
    assert_eq!(read_bytes(&read, &retained_path).await, retained.as_bytes());
    assert_eq!(
        std::fs::metadata(&file).unwrap().len(),
        0,
        "expired payload removed"
    );
    let error = read
        .execute("2", json!({ "path": &path }))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        format!("artifact expired: {path} (past its retention horizon)")
    );

    // A deleted body is missing, explicitly.
    let missing = "artifact://a0b1c2d3e4f5-999";
    let error = read
        .execute("3", json!({ "path": missing }))
        .await
        .unwrap_err();
    assert_eq!(error, format!("artifact not found: {missing}"));
}

#[tokio::test]
async fn binary_bytes_and_adjacent_ranges_reconstruct_exactly() {
    let state = tempfile::tempdir().unwrap();
    let root = state.path().join("state");
    // Binary bytes, including NUL and a split multibyte UTF-8 char, padded over
    // the threshold so the decorator spills it.
    let mut raw_bytes: Vec<u8> = vec![0x00, 0xff, 0xfe, b'\n', 0xe2, 0x82, 0xac]; // €
    raw_bytes.extend(std::iter::repeat_n(b'b', SPILL_THRESHOLD_BYTES + 100));
    raw_bytes.extend_from_slice(b"\r\n\x7f");
    let ctx = durable_ctx("s-binary");

    let path = {
        let registry = CapabilityRegistry::new(vec![
            Arc::new(BuiltinProvider::with_artifact_state(&root)),
            Arc::new(RawProvider {
                payload: raw_bytes.clone(),
            }),
        ]);
        let raw = tool_named(&registry, &ctx, "raw").await;
        let shown = body(&raw.execute("1", json!({})).await.unwrap());
        spill_path(&shown)
    };
    // The spill is the lossy text a real tool would have produced: the € is
    // intact, the invalid bytes became U+FFFD. That text is what must round-trip.
    let spilled = String::from_utf8_lossy(&raw_bytes).to_string();

    let registry = durable_registry(&root, "x");
    let read = tool_named(&registry, &ctx, "read").await;
    assert_eq!(read_bytes(&read, &path).await, spilled.as_bytes());

    // Adjacent byte ranges reconstruct the whole body with no gap or overlap,
    // and a range splitting the multibyte character comes back base64-encoded
    // and reversible.
    let (a, b) = (7usize, 11usize);
    let first = decode_range(&body(
        &read
            .execute(
                "2",
                json!({ "path": &path, "byte_offset": 4, "byte_limit": a }),
            )
            .await
            .unwrap(),
    ));
    let second = decode_range(&body(
        &read
            .execute(
                "3",
                json!({ "path": &path, "byte_offset": 4 + a as u64, "byte_limit": b }),
            )
            .await
            .unwrap(),
    ));
    let mut joined = first.1.clone();
    joined.extend_from_slice(&second.1);
    assert_eq!(&spilled.as_bytes()[4..4 + a + b], &joined[..]);
    assert_eq!(first.0, 4);
    assert_eq!(second.0, 4 + a);

    // The split-character range is base64 and decodes to the exact bytes.
    let shown = body(
        &read
            .execute(
                "4",
                json!({ "path": &path, "byte_offset": 4, "byte_limit": 2 }),
            )
            .await
            .unwrap(),
    );
    assert!(shown.contains("content_encoding: base64"), "{shown}");
    let (_, bytes) = decode_range(&shown);
    assert_eq!(&bytes, &spilled.as_bytes()[4..6]);

    // An artifact read is never re-spilled, and a range read of this large
    // artifact does not mint a nested artifact either.
    let registry = durable_registry(&root, "x");
    let read = tool_named(&registry, &ctx, "read").await;
    let shown = body(
        &read
            .execute(
                "5",
                json!({ "path": &path, "byte_offset": 0, "byte_limit": 1000 }),
            )
            .await
            .unwrap(),
    );
    assert!(
        !shown.contains("full output: read artifact://"),
        "a range read is never re-spilled"
    );
}

#[tokio::test]
async fn direct_binary_artifacts_survive_registry_and_store_recovery() {
    let state = tempfile::tempdir().unwrap();
    let ctx = spill_ctx("direct-binary");
    let mut bytes = b"\0\xff\xe2\x82\xac\r\n".to_vec();
    bytes.extend(std::iter::repeat_n(b'p', SPILL_THRESHOLD_BYTES + 100));
    bytes.push(b'\n');
    for durable in [false, true] {
        let path = {
            let provider = Arc::new(if durable {
                BuiltinProvider::with_artifact_state(state.path())
            } else {
                BuiltinProvider::default()
            });
            let store = provider.artifacts_store("direct-binary").unwrap();
            let id = store.lock().unwrap().put_bytes("fixture", bytes.clone());
            let path = format!("artifact://{id}");
            let registry = CapabilityRegistry::new(vec![provider]);
            let read = tool_named(&registry, &ctx, "read").await;
            assert_eq!(read_bytes(&read, &path).await, bytes);
            let mut joined = Vec::new();
            for (offset, limit) in [(2, 1), (3, 2)] {
                let shown = body(
                    &read
                        .execute(
                            "split",
                            json!({
                                "path": path, "byte_offset": offset, "byte_limit": limit
                            }),
                        )
                        .await
                        .unwrap(),
                );
                assert!(shown.contains("content_encoding: base64"));
                let (start, slice) = decode_range(&shown);
                assert_eq!(start, offset);
                joined.extend(slice);
            }
            assert_eq!(joined, bytes[2..5]);
            for window in [json!({}), json!({"offset": 1, "limit": 2})] {
                let mut args = window;
                args["path"] = json!(path);
                assert!(read
                    .execute("line", args)
                    .await
                    .unwrap_err()
                    .contains("not valid UTF-8"));
            }
            let foreign = tool_named(&registry, &spill_ctx("foreign-binary"), "read").await;
            for window in [json!({}), json!({"byte_offset": 0, "byte_limit": 8})] {
                let mut args = window;
                args["path"] = json!(path);
                assert_eq!(
                    foreign.execute("foreign", args).await.unwrap_err(),
                    format!("artifact not found: {path}")
                );
            }
            path
        }; // Every provider, store, registry and read handle is dropped here.
        if durable {
            let provider = Arc::new(BuiltinProvider::with_artifact_state(state.path()));
            let store = provider.artifacts_store("direct-binary").unwrap();
            let id = path.strip_prefix("artifact://").unwrap();
            {
                let store = store.lock().unwrap();
                assert_eq!(store.get(id).unwrap().bytes, bytes);
                assert_eq!(store.total_bytes(), bytes.len());
            }
            let registry = CapabilityRegistry::new(vec![provider]);
            let read = tool_named(&registry, &ctx, "read").await;
            assert_eq!(read_bytes(&read, &path).await, bytes);
        }
    }
}
