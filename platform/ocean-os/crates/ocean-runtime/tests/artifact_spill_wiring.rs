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
//! exact UTF-8 text bytes — NUL, multibyte characters, CRLF and trailing newlines
//! included — while the same URI in another session, a legacy id and an expired
//! body are refused. Echo fixtures cover text spills; registered web-fetch
//! fixtures additionally retain arbitrary bytes. Ranges may split UTF-8
//! characters and are reversibly base64-encoded.

use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use ocean_runtime::capability::{
    BuiltinProvider, CapabilityRegistry, SessionContext, SPILL_HEAD_BYTES, SPILL_THRESHOLD_BYTES,
};
use ocean_runtime::tools::grep::SearchEngine;
use ocean_runtime::tools::read::{MAX_ARTIFACT_RANGE_BYTES, MAX_ARTIFACT_READ_BYTES};
use ocean_runtime::types::{AgentTool, AgentToolResult};
use ocean_runtime::ToolFile;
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

fn spill_ctx(session: &str) -> SessionContext {
    SessionContext {
        cwd: std::env::temp_dir(),
        session_id: Some(session.into()),
        hashline: false,
        artifacts: true,
        code_intelligence: true,
        structural_edits: false,
        command_output_minimization: false,
        context_window: None,
        local_only: false,
        resources: Default::default(),
        jobs: None,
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

/// The built-in tools alone, once for each engine behind `grep`.
fn search_registries(root: &std::path::Path) -> [CapabilityRegistry; 2] {
    [SearchEngine::Classic, SearchEngine::Native].map(|engine| {
        let builtin = BuiltinProvider::with_artifact_state(root).with_search_engine(engine);
        CapabilityRegistry::new(vec![Arc::new(builtin)])
    })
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
        assert!(
            out_text.len() < 32 * 1024,
            "encoded page fits the transcript"
        );
        assert!(
            !out_text.contains("full output: read artifact://"),
            "artifact reads must never re-spill"
        );
        let (start, bytes) = decode_range(&out_text);
        assert_eq!(start as u64, offset, "range starts where it was asked");
        out.extend_from_slice(&bytes);
        match out_text.rsplit_once("[continue with byte_offset=") {
            Some((_, rest)) => {
                let next = rest.trim_end_matches("]\n").parse().expect("next offset");
                assert!(!bytes.is_empty(), "continuation makes progress");
                assert_eq!(next, offset + bytes.len() as u64, "exact continuation");
                offset = next;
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
        context_window: None,
        local_only: false,
        resources: Default::default(),
        jobs: None,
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
async fn registered_text_byte_ranges_survive_restart_and_reconstruct_exactly() {
    let state = tempfile::tempdir().unwrap();
    let root = state.path().join("state");
    // Valid UTF-8 text only: the spill store has no arbitrary-byte insertion API.
    // NUL forces base64 for the oversized first page, exercising its encoded cap.
    let payload = format!(
        "\0prefix €\r\n{}\n",
        "b".repeat(SPILL_THRESHOLD_BYTES.max(MAX_ARTIFACT_RANGE_BYTES) + 100)
    );
    assert!(payload.len() > SPILL_THRESHOLD_BYTES);
    assert!(payload.len() > MAX_ARTIFACT_READ_BYTES);
    let euro = payload.find('€').unwrap();
    assert_eq!(&payload.as_bytes()[euro..euro + 3], &[0xe2, 0x82, 0xac]);
    let ctx = durable_ctx("s-text-ranges");
    let mut path = String::new();

    for restarted in [false, true] {
        let registry = durable_registry(&root, &payload);
        if !restarted {
            let echo = tool_named(&registry, &ctx, "echo").await;
            path = spill_path(&body(&echo.execute("spill", json!({})).await.unwrap()));
        }
        let read = tool_named(&registry, &ctx, "read").await;
        assert_eq!(
            read_bytes(&read, &path).await,
            payload.as_bytes(),
            "full continuation reconstruction, restarted={restarted}"
        );

        // Adjacent boundaries lie inside the actual three-byte Euro sign.
        // Each partial character is invalid UTF-8, so every slice must use
        // base64 and decode back to precisely its requested bytes.
        let boundaries = [euro, euro + 1, euro + 2, euro + 3];
        let mut joined = Vec::new();
        for pair in boundaries.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            let shown = body(
                &read
                    .execute(
                        "adjacent",
                        json!({ "path": &path, "byte_offset": start, "byte_limit": end - start }),
                    )
                    .await
                    .unwrap(),
            );
            assert!(shown.contains("content_encoding: base64"), "{shown}");
            let (actual_start, bytes) = decode_range(&shown);
            assert_eq!(actual_start, start);
            assert_eq!(bytes, payload.as_bytes()[start..end]);
            assert!(shown.ends_with(&format!("[continue with byte_offset={end}]\n")));
            assert!(!shown.contains("full output: read artifact://"));
            joined.extend_from_slice(&bytes);
        }
        assert_eq!(joined, "€".as_bytes());

        let shown = body(
            &read
                .execute(
                    "oversized",
                    json!({ "path": &path, "byte_offset": 0, "byte_limit": u64::MAX }),
                )
                .await
                .unwrap(),
        );
        assert!(shown.contains("content_encoding: base64"), "{shown}");
        assert!(
            shown.len() < 32 * 1024,
            "encoded response fits the transcript"
        );
        assert!(
            !shown.contains("full output: read artifact://"),
            "even the largest artifact range must never re-spill"
        );
        let (start, bytes) = decode_range(&shown);
        assert_eq!(start, 0);
        assert_eq!(
            bytes.len(),
            MAX_ARTIFACT_RANGE_BYTES,
            "requested limit is clamped"
        );
        assert_eq!(bytes, payload.as_bytes()[..MAX_ARTIFACT_RANGE_BYTES]);
        assert!(shown.ends_with(&format!(
            "[continue with byte_offset={MAX_ARTIFACT_RANGE_BYTES}]\n"
        )));
    } // Every registry, provider, tool and store handle drops before recreation.
}

/// Returns two files, beside text of the given length.
struct FileTool {
    text: String,
}
#[async_trait]
impl AgentTool for FileTool {
    fn name(&self) -> &str {
        "export"
    }
    fn description(&self) -> &str {
        "export"
    }
    fn parameters(&self) -> Value {
        json!({ "type": "object" })
    }
    async fn execute(&self, _id: &str, _args: Value) -> Result<AgentToolResult, String> {
        let file = |name: &str, bytes: &[u8]| ToolFile {
            name: name.into(),
            mime_type: "application/octet-stream".into(),
            bytes: bytes.to_vec(),
        };
        Ok(AgentToolResult {
            files: vec![file("a.bin", b"\0\xff\xfe"), file("b.csv", b"x,y\n1,2\n")],
            ..AgentToolResult::text(self.text.clone())
        })
    }
}
#[async_trait]
impl CapabilityProvider for FileTool {
    fn id(&self) -> &str {
        "export"
    }
    async fn tools(&self, _ctx: &SessionContext) -> Vec<Arc<dyn AgentTool>> {
        vec![Arc::new(FileTool {
            text: self.text.clone(),
        })]
    }
}

#[tokio::test]
async fn files_beside_a_result_can_be_read_at_the_address_it_names() {
    // With short text, and with text that is spilled itself.
    for text in [
        "exported".to_string(),
        "line\n".repeat(SPILL_THRESHOLD_BYTES),
    ] {
        let registry = CapabilityRegistry::new(vec![
            Arc::new(BuiltinProvider::default()),
            Arc::new(FileTool { text }),
        ]);
        let ctx = spill_ctx("files");
        let export = tool_named(&registry, &ctx, "export").await;
        let result = export.execute("export", json!({})).await.unwrap();
        assert!(result.files.is_empty());
        let notice = result.content.last().unwrap().as_text().unwrap();
        let read = tool_named(&registry, &ctx, "read").await;
        let expected = [("a.bin", &b"\0\xff\xfe"[..]), ("b.csv", b"x,y\n1,2\n")];
        assert_eq!(notice.lines().count(), expected.len(), "{notice}");
        for (line, (name, bytes)) in notice.lines().zip(expected) {
            assert!(line.contains(name), "{line}");
            assert_eq!(read_bytes(&read, &spill_path(line)).await, bytes);
        }
    }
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

#[tokio::test]
async fn bash_recovers_separate_exact_streams_after_restart() {
    let state = tempfile::tempdir().unwrap();
    let ctx = spill_ctx("bash-recovery");
    let (stdout, stderr) = {
        let registry = durable_registry(state.path(), "");
        let bash = tool_named(&registry, &ctx, "bash").await;
        let result = bash.execute("capture", json!({
            "command": "head -c 2200000 /dev/zero; printf '\\377'; printf '\\342\\202\\254\\000\\377' >&2; exit 7"
        })).await.unwrap();
        // On macOS a program that a parallel test starts at this moment can inherit the
        // pipes and keep them open. The note then goes on after the code.
        let shown = body(&result);
        assert!(shown.contains("\n[exit 7"), "{shown}");
        assert!(shown.len() < 24000);
        let streams = &result.details["streams"];
        assert_eq!(streams["stdout"]["total_bytes"], 2200001);
        assert_eq!(streams["stderr"]["total_bytes"], 5);
        let uri = |name: &str| {
            format!(
                "artifact://{}",
                streams[name]["recovery"]["id"].as_str().unwrap()
            )
        };
        (uri("stdout"), uri("stderr"))
    };
    let registry = durable_registry(state.path(), "");
    let read = tool_named(&registry, &ctx, "read").await;
    let mut expected = vec![0; 2200000];
    expected.push(255);
    assert_eq!(read_bytes(&read, &stdout).await, expected);
    assert_eq!(read_bytes(&read, &stderr).await, b"\xe2\x82\xac\0\xff");
}

#[tokio::test]
async fn bash_storage_failure_never_promises_recovery() {
    let state = tempfile::tempdir().unwrap();
    std::fs::write(state.path().join("artifacts"), b"not a directory").unwrap();
    let registry = durable_registry(state.path(), "");
    let bash = tool_named(&registry, &spill_ctx("bash-failure"), "bash").await;
    let result = bash
        .execute(
            "capture",
            json!({
                "command": "printf '\\377'; printf '\\377' >&2"
            }),
        )
        .await
        .unwrap();
    for stream in ["stdout", "stderr"] {
        assert_eq!(
            result.details["streams"][stream]["recovery"]["status"],
            "unavailable"
        );
    }
    assert!(!body(&result).contains("artifact://"));
    assert!(body(&result).contains("[exit 0]"));
}

#[tokio::test]
async fn bash_preview_split_and_quota_failure_are_explicit() {
    let state = tempfile::tempdir().unwrap();
    let registry = durable_registry(state.path(), "");
    let bash = tool_named(&registry, &spill_ctx("bash-quota"), "bash").await;
    let result = bash.execute("capture", json!({
        "command": "head -c 8388609 /dev/zero; head -c 2999 /dev/zero | tr '\\0' x >&2; printf '\\342\\202\\254' >&2; head -c 15000 /dev/zero | tr '\\0' y >&2"
    })).await.unwrap();
    let streams = &result.details["streams"];
    assert_eq!(streams["stdout"]["total_bytes"], 8388609);
    assert_eq!(streams["stdout"]["capture_complete"], false);
    assert_eq!(streams["stdout"]["recovery"]["status"], "unavailable");
    assert_eq!(streams["stderr"]["shown"]["end"], 2999);
    assert_eq!(streams["stderr"]["next_offset"], 2999);
    assert_eq!(streams["stderr"]["capture_complete"], true);
    assert!(result.output_meta().unwrap().capture_failure.is_some());
    assert!(!body(&result).contains('\u{fffd}'));
}

/// 1,250 lines of 32 bytes.
const LONG_OUTPUT: &str = "printf 'line %026d\\n' $(seq 1 1250)";

fn long_output(lines: std::ops::RangeInclusive<usize>) -> String {
    lines.map(|line| format!("line {line:026}\n")).collect()
}

/// The end of an output usually says how the command went.
#[tokio::test]
async fn bash_shows_both_ends_of_a_long_output() {
    let state = tempfile::tempdir().unwrap();
    let registry = durable_registry(state.path(), "");
    let ctx = spill_ctx("bash-failed");
    let bash = tool_named(&registry, &ctx, "bash").await;
    let read = tool_named(&registry, &ctx, "read").await;
    let run =
        |after: &str| bash.execute("c", json!({"command": format!("{LONG_OUTPUT}; {after}")}));

    let failed = run("exit 1").await.unwrap();
    let stdout = &failed.details["streams"]["stdout"];
    let id = stdout["recovery"]["id"].as_str().unwrap();
    let stderr_id = failed.details["streams"]["stderr"]["recovery"]["id"]
        .as_str()
        .unwrap();
    assert_eq!(
        body(&failed),
        format!(
            "[stdout]\n{}[... 30048 bytes not shown ...]\n{}\n[stderr]\n\n\n\
             [stdout: bytes 0..2976 and 33024..40000 of 40000; read artifact://{id}; \
             next byte_offset 2976]\n\
             [stderr: bytes 0..0 of 0; read artifact://{stderr_id}]\n[exit 1]",
            long_output(1..=93),
            long_output(1033..=1250),
        )
    );
    assert_eq!(stdout["shown"], json!({"start": 0, "end": 2976}));
    assert_eq!(stdout["shown_tail"], json!({"start": 33024, "end": 40000}));
    assert_eq!(stdout["next_offset"], 2976);
    assert_eq!(failed.details["exit_code"], 1);
    let exact = long_output(1..=1250).into_bytes();
    assert_eq!(read_bytes(&read, &format!("artifact://{id}")).await, exact);

    // A command that worked shows the same.
    let worked = run("exit 0").await.unwrap();
    let shown = |result: &AgentToolResult| {
        body(result)
            .split_once("read artifact://")
            .unwrap()
            .0
            .to_owned()
    };
    assert_eq!(shown(&worked), shown(&failed));
    let streams = &worked.details["streams"];
    assert_eq!(streams["stdout"]["shown_tail"], stdout["shown_tail"]);

    // So does one long line, such as JSON.
    let one_line = bash
        .execute(
            "c",
            json!({"command": format!("{LONG_OUTPUT} | tr '\\n' ' '")}),
        )
        .await
        .unwrap();
    let line = long_output(1..=1250).replace('\n', " ");
    let (head, tail) = (&line[..3_000], &line[33_000..]);
    let text = body(&one_line);
    assert!(
        text.starts_with(&format!(
            "[stdout]\n{head}\n[... 30000 bytes not shown ...]\n{tail}\n[stderr]\n"
        )),
        "{text}"
    );

    // A stream that is not text shows its beginning.
    let binary = run("printf '\\0'; exit 1").await.unwrap();
    assert!(body(&binary).contains("[stdout: bytes 0..10000 of 40001; "));
}

/// It does so too when the exit code hides the failure, which only bash 5.2 or
/// later tells Ocean.
#[cfg(unix)]
#[tokio::test]
async fn bash_shows_both_ends_of_a_long_output_with_a_hidden_failure() {
    let is_old = r#"[ "${BASH_VERSINFO[0]}${BASH_VERSINFO[1]}" -lt 52 ]"#;
    let mut version = std::process::Command::new("bash");
    if version.args(["-c", is_old]).status().unwrap().success() {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let registry = durable_registry(state.path(), "");
    let bash = tool_named(&registry, &spill_ctx("bash-hidden"), "bash").await;
    let command = format!("({LONG_OUTPUT}; exit 1) | cat");
    let result = bash
        .execute("c", json!({ "command": command }))
        .await
        .unwrap();
    let text = body(&result);
    let (head, tail) = (long_output(1..=93), long_output(1033..=1250));
    let shown = format!("[stdout]\n{head}[... 30048 bytes not shown ...]\n{tail}\n[stderr]\n");
    assert!(text.starts_with(&shown), "{text}");
    let end = "]\n[exit 0; pipeline stages exited 1 0]";
    assert!(text.ends_with(end), "{text}");
}

/// An error result is not spilled by the wrapper, so it must be short already.
/// A command that is stopped can leave half a character at the end.
#[tokio::test]
async fn bash_shows_both_ends_of_a_long_timed_out_output() {
    let state = tempfile::tempdir().unwrap();
    let registry = durable_registry(state.path(), "");
    let ctx = spill_ctx("bash-timeout");
    let bash = tool_named(&registry, &ctx, "bash").await;
    let read = tool_named(&registry, &ctx, "read").await;
    // Login files can take seconds on a hosted runner.
    for limit in [500, 2_000, 8_000, 20_000] {
        let error = bash
            .execute(
                "c",
                json!({
                    "command": format!("{LONG_OUTPUT}; printf '\\303'; sleep 60"),
                    "timeout_ms": limit
                }),
            )
            .await
            .unwrap_err();
        let record = "[stdout: bytes 0..2976 and 33024..40000 of 40001; read artifact://";
        let Some((shown, rest)) = error.split_once(record) else {
            continue;
        };
        assert!(shown.starts_with(&format!(
            "command timed out after {limit}ms\n[stdout]\n{}[... ",
            long_output(1..=93)
        )));
        assert!(shown.contains(&long_output(1033..=1250)));
        assert!(!error.contains("[exit "), "{rest}");
        assert!(error.ends_with(&format!("]\n[timed out after {limit}ms]")));
        assert!(error.len() < SPILL_THRESHOLD_BYTES);
        let id = rest.split(';').next().unwrap();
        let mut exact = long_output(1..=1250).into_bytes();
        exact.push(0o303);
        assert_eq!(read_bytes(&read, &format!("artifact://{id}")).await, exact);
        return;
    }
    panic!("the command never printed its output in time");
}

/// The end of a result says what is still running, and is what the wrapper would
/// cut off if the result were too long.
#[cfg(unix)]
#[tokio::test]
async fn bash_does_not_lose_the_note_on_a_background_process() {
    let state = tempfile::tempdir().unwrap();
    let registry = durable_registry(state.path(), "");
    let ctx = spill_ctx("bash-background");
    let bash = tool_named(&registry, &ctx, "bash").await;
    let read = tool_named(&registry, &ctx, "read").await;
    for size in [SPILL_THRESHOLD_BYTES - 100, 40_000] {
        let command = format!("head -c {size} /dev/zero | tr '\\0' x; sleep 60 &");
        let result = bash
            .execute("c", json!({ "command": command }))
            .await
            .unwrap();
        let text = body(&result);
        let (_, note) = text
            .rsplit_once("\n[exit 0; a background process is still running; stop it with: ")
            .unwrap_or_else(|| panic!("no note at the end: {}", &text[text.len() - 300..]));
        let (stop, log) = note
            .split_once("; any further output goes to ")
            .expect("the note names the log");
        let stopped = std::process::Command::new("bash")
            .args(["-c", stop])
            .status();
        assert!(stopped.unwrap().success(), "{stop}");
        assert!(text.len() <= SPILL_THRESHOLD_BYTES);

        let stdout = &result.details["streams"]["stdout"];
        assert_eq!(stdout["capture_complete"], true);
        let id = stdout["recovery"]["id"].as_str().unwrap();
        let exact = vec![b'x'; size];
        assert_eq!(read_bytes(&read, &format!("artifact://{id}")).await, exact);
        std::fs::remove_file(log.trim_end_matches(']')).unwrap();
    }
}

#[tokio::test]
async fn filesystem_record_windows_recover_exact_order_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let long = format!("needle {}", "€".repeat(10_000));
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    std::fs::write(&a, format!("needle first\n{long}\n")).unwrap();
    std::fs::write(&b, "other\n").unwrap();
    std::fs::create_dir(dir.path().join("zdir")).unwrap();
    let mut ctx = spill_ctx("filesystem-records");
    ctx.cwd = dir.path().to_owned();
    let mut pending = Vec::new();
    // `native` shows a path in the session folder relative to it.
    let shown_by_grep = [a.to_str().unwrap(), "a.txt"];
    for (reg, shown) in std::iter::zip(search_registries(state.path()), shown_by_grep) {
        for (name, args, limit, expected) in [
            (
                "grep",
                json!({"pattern":"needle", "path":"a.txt"}),
                "max_matches",
                format!("{shown}:1:needle first\n{shown}:2:{long}\n"),
            ),
            (
                "glob",
                json!({"pattern":"*.txt"}),
                "max",
                format!("{}\n{}\n", a.display(), b.display()),
            ),
            (
                "ls",
                json!({"path":"."}),
                "max",
                "dir\tzdir\nfile\ta.txt\nfile\tb.txt\n".into(),
            ),
        ] {
            let tool = tool_named(&reg, &ctx, name).await;
            let total = if name == "ls" { 3 } else { 2 };
            for (max, offset, shown, overflow, next) in [
                (total, 1, total, false, None),
                (total - 1, 1, total - 1, true, Some(total)),
                (0, 1, 0, true, Some(1)),
                (total, total + 5, 0, false, None),
                (1, total, 1, false, None),
            ] {
                let mut args = args.clone();
                args[limit] = json!(max);
                args["offset"] = json!(offset);
                let result = tool.execute("records", args).await.unwrap();
                let records = &result.details["records"];
                let start = offset.min(total + 1);
                assert_eq!(
                    records["shown"],
                    json!({"start": start, "end": start + shown}),
                    "{name}"
                );
                assert_eq!(records["total"], json!(total), "{name}");
                assert_eq!(records["overflow"], json!(overflow), "{name}");
                assert_eq!(records["next_offset"], json!(next), "{name}");
                if let Some(id) = records["recovery"]["id"].as_str() {
                    pending.push((format!("artifact://{id}"), expected.clone()));
                } else {
                    assert!(result.output_meta().unwrap().complete, "{name}");
                    assert_eq!(body(&result), expected);
                }
            }
        }
    }
    // Change all source paths: recovery must not repeat a filesystem traversal.
    std::fs::remove_file(a).unwrap();
    std::fs::remove_file(b).unwrap();
    let reg = durable_registry(state.path(), "");
    let read = tool_named(&reg, &ctx, "read").await;
    assert!(!pending.is_empty());
    for (path, expected) in pending {
        assert_eq!(read_bytes(&read, &path).await, expected.as_bytes());
    }
}

#[tokio::test]
async fn filesystem_record_windows_refuse_partial_capture() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let long = format!("needle {}\n", "x".repeat(3 * 1024 * 1024));
    for name in ["a", "b", "c"] {
        std::fs::write(dir.path().join(name), &long).unwrap();
    }
    let mut ctx = spill_ctx("filesystem-quota");
    ctx.cwd = dir.path().into();
    for reg in search_registries(state.path()) {
        let grep = tool_named(&reg, &ctx, "grep").await;
        let result = grep
            .execute("quota", json!({"pattern":"needle", "max_matches":1}))
            .await
            .unwrap();
        assert_eq!(result.details["records"]["total"], 3);
        assert_eq!(result.details["records"]["overflow"], true);
        assert_eq!(
            result
                .output_meta()
                .unwrap()
                .capture_failure
                .as_ref()
                .unwrap()
                .reason,
            "capture_quota"
        );
        assert!(body(&result).contains("capture incomplete"));
        assert!(!body(&result).contains("artifact://"));
    }
}

async fn registered_web_fetch(
    registry: &CapabilityRegistry,
    ctx: &SessionContext,
    bytes: &[u8],
) -> AgentToolResult {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(&mut socket);
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        socket
            .write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", bytes.len()).as_bytes(),
            )
            .await
            .unwrap();
        socket.write_all(bytes).await.unwrap();
    };
    let fetch = tool_named(registry, ctx, "web_fetch").await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let (_, result) = tokio::join!(
            server,
            fetch.execute("fetch", json!({"url": url, "max_chars": usize::MAX}))
        );
        result.unwrap()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn web_fetch_exact_body_roundtrips_registered_read_after_restart() {
    let state = tempfile::tempdir().unwrap();
    let ctx = spill_ctx("web-body");
    let bytes = b"\xff\0<p>a\xe2\x82\xac</p>\r\n".repeat(4096);
    let registry = durable_registry(state.path(), "");
    let result = registered_web_fetch(&registry, &ctx, &bytes).await;
    assert_eq!(result.details["body"]["capture_status"], "complete");
    assert_eq!(result.details["body"]["recovery"]["status"], "artifact");
    let id = result.details["body"]["recovery"]["id"]
        .as_str()
        .expect("retained body id");
    let uri = format!("artifact://{id}");
    assert!(body(&result).contains(&format!("read {uri} with byte_offset=0")));
    assert!(body(&result).contains("raw decoded bytes"));
    assert!(body(&result).len() > SPILL_THRESHOLD_BYTES);
    assert!(body(&result).len() < 32 * 1024);
    assert!(!body(&result).contains("full output: read artifact://"));
    let read = tool_named(&registry, &ctx, "read").await;
    assert_eq!(read_bytes(&read, &uri).await, bytes);
    drop(read);
    drop(registry);
    let restarted = durable_registry(state.path(), "");
    let read = tool_named(&restarted, &ctx, "read").await;
    assert_eq!(read_bytes(&read, &uri).await, bytes);
    for offset in [0, 1, 7] {
        let page = read
            .execute(
                "page",
                json!({"path": uri, "byte_offset": offset, "byte_limit": 7}),
            )
            .await
            .unwrap();
        let text = body(&page);
        assert!(text.contains("content_encoding: base64"));
        assert_eq!(
            decode_range(&text),
            (offset, bytes[offset..offset + 7].to_vec())
        );
    }
}

#[tokio::test]
async fn web_fetch_disabled_unbound_and_unavailable_stores_never_claim_recovery() {
    let state = tempfile::tempdir().unwrap();
    let blocker = state.path().join("file");
    std::fs::write(&blocker, b"not a directory").unwrap();
    for (enabled, bound, root) in [
        (false, true, state.path()),
        (true, false, state.path()),
        (true, true, blocker.as_path()),
    ] {
        let registry = durable_registry(root, "");
        let mut ctx = spill_ctx("unavailable-web-body");
        ctx.artifacts = enabled;
        if !bound {
            ctx.session_id = None;
        }
        let result = registered_web_fetch(&registry, &ctx, b"complete").await;
        assert_eq!(result.details["body"]["recovery"]["status"], "unavailable");
        assert!(!body(&result).contains("artifact://"));
    }
}

// Fixture requests have a bounded header reader; callers bound the whole exchange.
async fn web_fetch_response(listener: &tokio::net::TcpListener, path: &str, response: &[u8]) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new((&mut socket).take(16 * 1024));
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert!(line.starts_with(&format!("GET {path} ")));
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
    }
    socket.write_all(response).await.unwrap();
}

#[tokio::test]
async fn web_fetch_legacy_redirect_retains_exact_body() {
    use std::time::Duration;
    use tokio::net::TcpListener;

    let root = tempfile::tempdir().unwrap();
    let registry = CapabilityRegistry::new(vec![Arc::new(BuiltinProvider::with_artifact_state(
        root.path(),
    ))]);
    let ctx = spill_ctx("web-fetch-legacy-retention");
    let fetch = tool_named(&registry, &ctx, "web_fetch").await;
    let read = tool_named(&registry, &ctx, "read").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/start", listener.local_addr().unwrap());
    let raw = b"<p>redirect\r\n\xff\0exact</p>".repeat(500);

    let server = async {
        for path in ["/start", "/body"] {
            let response = if path == "/start" {
                b"HTTP/1.1 302 Found\r\nLocation: /body\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            } else {
                let mut response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    raw.len()
                )
                .into_bytes();
                response.extend_from_slice(&raw);
                response
            };
            web_fetch_response(&listener, path, &response).await;
        }
    };
    let (_, result) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            server,
            fetch.execute("redirect", json!({"url": url, "max_chars": 2}))
        )
    })
    .await
    .unwrap();
    let result = result.unwrap();
    assert_eq!(result.details["body"]["capture_status"], "complete");
    assert_eq!(result.details["body"]["captured_bytes"], raw.len());
    assert_eq!(result.details["excerpt"]["shown"]["end"], 2);
    assert_eq!(result.details["body"]["recovery"]["status"], "artifact");
    let id = result.details["body"]["recovery"]["id"].as_str().unwrap();
    let uri = format!("artifact://{id}");
    assert!(body(&result).contains(&format!("read {uri}")));
    drop(listener); // Recovery must not issue another GET.
    tokio::time::timeout(Duration::from_secs(5), async {
        assert_eq!(read_bytes(&read, &uri).await, raw);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn web_fetch_legacy_redirects_keep_ten_hop_limit() {
    use std::time::Duration;
    use tokio::net::TcpListener;

    for redirects in [10, 11] {
        let state = tempfile::tempdir().unwrap();
        let registry = CapabilityRegistry::new(vec![Arc::new(
            BuiltinProvider::with_artifact_state(state.path()),
        )]);
        let ctx = spill_ctx("web-fetch-redirect-limit");
        let fetch = tool_named(&registry, &ctx, "web_fetch").await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/0", listener.local_addr().unwrap());
        let server = async {
            for hop in 0..=redirects.min(10) {
                let response = if hop < redirects {
                    format!("HTTP/1.1 302 Found\r\nLocation: /{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", hop + 1)
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\ndocument"
                        .into()
                };
                web_fetch_response(&listener, &format!("/{hop}"), response.as_bytes()).await;
            }
        };
        let (_, result) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(server, fetch.execute("hops", json!({"url": url})))
        })
        .await
        .expect("bounded redirect chain");
        if redirects == 10 {
            let result = result.unwrap();
            assert!(body(&result).starts_with(&format!("GET {url} [200 OK]\ndocument")));
            assert_eq!(result.details["body"]["capture_status"], "complete");
            assert_eq!(result.details["body"]["captured_bytes"], 8);
            assert_eq!(result.details["body"]["recovery"]["status"], "artifact");
            let id = result.details["body"]["recovery"]["id"].as_str().unwrap();
            assert!(body(&result).contains(&format!("read artifact://{id}")));
        } else {
            assert!(result.is_err(), "eleventh redirect must fail");
            assert!(
                tokio::time::timeout(Duration::from_millis(200), listener.accept())
                    .await
                    .is_err(),
                "no connection to the eleventh target"
            );
        }
    }
}
