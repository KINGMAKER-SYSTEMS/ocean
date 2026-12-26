use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde_json::{json, Value};

use crate::artifacts::SharedArtifacts;
use crate::output_meta::{CaptureFailure, OutputMeta};
use crate::types::{AgentTool, AgentToolResult};

/// Total wall-clock deadline for one fetch — connect + headers + body. The turn
/// timeout only bounds the provider stream, NOT tool execution, so without this
/// a hung server (or a tar-pit) froze the whole turn until a manual cancel.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Connect-phase deadline (DNS + TCP + TLS), tighter than the total.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Max response-body bytes buffered in memory. The body is streamed chunk by
/// chunk, stopping at the cap when overflow is known — a multi-GB file or an
/// endless stream can no longer grow daemon RAM without bound. 2 MiB is orders of
/// magnitude above the default 8 KB excerpt actually returned to the model.
const DEFAULT_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
// Leave room for both range/capture notes and the runtime metadata footer
// below the 32 KiB transcript cap.
const PREVIEW_BYTES: usize = 30 * 1024;
// Reqwest's historical default follows up to ten redirects, including
// relative Location values and changes of host or scheme. Legacy keeps it;
// public-document fetches permit five redirects and refuse the sixth before
// connecting to it.
const LEGACY_MAX_REDIRECTS: usize = 10;
const PUBLIC_MAX_REDIRECTS: usize = 5;

/// Fetch a URL and return a coarse text representation of the response body.
/// Very intentionally simple: strips HTML tags by removing `<...>` sequences,
/// collapses whitespace, and truncates to a sensible size. For richer parsing,
/// upstream callers can install a custom tool.
pub struct WebFetchTool {
    timeout: Duration,
    connect_timeout: Duration,
    max_body_bytes: usize,
    /// Session artifact store. When bound, a complete capture publishes the
    /// exact decoded body bytes as one retained `artifact://<id>`; when absent,
    /// behavior is byte-for-byte the pre-binding contract.
    artifacts: Option<SharedArtifacts>,
}

impl Default for WebFetchTool {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            artifacts: None,
        }
    }
}

impl WebFetchTool {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bind the session artifact store so a complete capture retains the exact
    /// decoded body bytes for `read artifact://<id>` (W3). No new request is
    /// made: the store receives the same GET's captured bytes unchanged.
    pub fn with_artifacts(mut self, artifacts: SharedArtifacts) -> Self {
        self.artifacts = Some(artifacts);
        self
    }

    /// Test seam: shrink the deadlines/cap so hang- and flood-scenarios run in
    /// milliseconds instead of the production 30s/2MiB.
    #[cfg(test)]
    fn with_limits(timeout: Duration, connect_timeout: Duration, max_body_bytes: usize) -> Self {
        Self {
            timeout,
            connect_timeout,
            max_body_bytes,
            artifacts: None,
        }
    }
}

#[async_trait]
impl AgentTool for WebFetchTool {
    fn name(&self) -> &str {
        "web_fetch"
    }
    fn concurrency(&self) -> crate::types::Concurrency {
        crate::types::Concurrency::Shared
    }
    fn description(&self) -> &str {
        "Fetch a URL via HTTPS and return a text-only excerpt of the response body. \
A complete capture also retains the exact decoded body bytes; read artifact://<id> \
with byte_offset (0 or a later offset) to page raw decoded bytes — never rendered text."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "Absolute URL to fetch"},
                "max_chars": {"type": "integer", "default": 8000}
            },
            "required": ["url"]
        })
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        let url = args
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or("missing 'url'")?
            .to_string();
        let max_chars = args
            .get("max_chars")
            .and_then(|v| v.as_u64())
            .unwrap_or(8000) as usize;

        let BoundedFetch {
            status,
            body,
            capture_status,
            ..
        } = fetch_bounded(
            &url,
            DestinationPolicy::Legacy,
            self.timeout,
            self.connect_timeout,
            self.max_body_bytes,
        )
        .await?;
        let capture_complete = capture_status == "complete";
        // Publish only a COMPLETE capture: the exact decoded body bytes of this
        // same GET, unchanged (never lossy UTF-8, stripped text or an excerpt)
        // and never a second request. Over-cap and interrupted captures keep
        // nothing: a partial prefix advertised as the full body would lie.
        let retained = capture_complete
            .then(|| {
                self.artifacts.as_ref().and_then(|store| {
                    store
                        .lock()
                        .ok()
                        .and_then(|mut store| store.put_capture("web_fetch", body.clone()))
                })
            })
            .flatten();
        let text = String::from_utf8_lossy(&body);
        let stripped = strip_html(&text);
        let shown_url = truncate_to_budget(&url, PREVIEW_BYTES - 128);
        let url_note = if shown_url.len() < url.len() {
            "..."
        } else {
            ""
        };
        let header = format!("GET {shown_url}{url_note} [{status}]\n");
        let excerpt = truncate_to_budget(&stripped, max_chars.min(PREVIEW_BYTES - header.len()));
        let shown = excerpt.len();
        let rendered = stripped.len();
        let captured = body.len();
        let reason = if capture_complete {
            "store_unavailable"
        } else {
            "capture_failed"
        };
        let recovery = match retained.as_deref() {
            Some(id) => {
                format!("full body: read artifact://{id} with byte_offset=0 (raw decoded bytes)")
            }
            None => format!("full body recovery unavailable ({reason})"),
        };
        let mut result = AgentToolResult::text(format!(
            "{header}{excerpt}\n[rendered text bytes 0..{shown} (end exclusive) of {rendered} \
             from captured prefix; decoded body: {captured} bytes captured ({capture_status}); \
             {recovery}]"
        ));
        // The generic metadata's truncation ranges count lines, not bytes.
        // Keep the rendered byte window separate from raw-body capture truth.
        result.details = json!({
            "body": {
                "captured_bytes": captured,
                "capture_status": capture_status,
                "recovery": match &retained {
                    Some(id) => json!({"status": "artifact", "id": id}),
                    None => json!({"status": "unavailable", "reason": reason}),
                },
            },
            "excerpt": {
                "unit": "rendered_text_bytes",
                "shown": {"start": 0, "end": shown},
                "total_bytes": rendered,
            }
        });
        Ok(result.with_output_meta(OutputMeta {
            complete: capture_complete && shown == rendered,
            truncation: None,
            capture_failure: (!capture_complete).then(|| CaptureFailure {
                reason: capture_status.into(),
            }),
        }))
    }
}

/// Compatibility policy for [bounded_fetch].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchPolicy {
    /// Existing runtime tool: up to ten redirects, system proxies and local destinations.
    Legacy,
    /// Direct HTTP(S) to public destinations, with redirects and DNS results checked.
    PublicDocument,
}

/// Compatibility result preserving the original input spelling of the requested URL.
pub struct FetchedBody {
    pub requested_url: String,
    pub final_url: reqwest::Url,
    pub status: reqwest::StatusCode,
    pub body: Vec<u8>,
    pub capture_status: &'static str,
}

/// Transport scope selected by the permission-gated caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DestinationPolicy {
    Legacy,
    PublicDocument,
}

/// Exact decoded response bytes with parsed URL metadata and capture status.
pub struct BoundedFetch {
    pub requested_url: reqwest::Url,
    pub final_url: reqwest::Url,
    pub status: reqwest::StatusCode,
    pub body: Vec<u8>,
    pub capture_status: &'static str,
}

/// Transport for public-document extraction callers. Like the legacy transport,
/// this must be called only after normal tool dispatch/approval. No new tool
/// registration or permission authority is introduced here.
pub async fn fetch_public_document(url: &str) -> Result<BoundedFetch, String> {
    fetch_bounded(
        url,
        DestinationPolicy::PublicDocument,
        DEFAULT_TIMEOUT,
        DEFAULT_CONNECT_TIMEOUT,
        DEFAULT_MAX_BODY_BYTES,
    )
    .await
}

fn client_builder(
    policy: DestinationPolicy,
    timeout: Duration,
    connect_timeout: Duration,
) -> reqwest::ClientBuilder {
    // The client-level timeout is a TOTAL deadline: it keeps counting while
    // the body streams, so a slow-drip body can't extend the fetch forever.
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(connect_timeout)
        .redirect(reqwest::redirect::Policy::limited(LEGACY_MAX_REDIRECTS));
    if policy == DestinationPolicy::PublicDocument {
        builder = builder
            .referer(false)
            // A proxy could resolve or route the destination outside our control.
            .no_proxy()
            .dns_resolver(Arc::new(PublicResolver(SystemResolver)))
            .redirect(public_redirect_policy());
    }
    builder
}

/// Transport only; call behind the existing tool dispatch and approval gate.
pub async fn bounded_fetch(
    url: &str,
    policy: FetchPolicy,
    timeout: Duration,
    connect_timeout: Duration,
    max_body_bytes: usize,
) -> Result<FetchedBody, String> {
    let policy = match policy {
        FetchPolicy::Legacy => DestinationPolicy::Legacy,
        FetchPolicy::PublicDocument => DestinationPolicy::PublicDocument,
    };
    let capture = fetch_bounded(url, policy, timeout, connect_timeout, max_body_bytes).await?;
    Ok(FetchedBody {
        requested_url: url.to_owned(),
        final_url: capture.final_url,
        status: capture.status,
        body: capture.body,
        capture_status: capture.capture_status,
    })
}

async fn fetch_bounded(
    url: &str,
    policy: DestinationPolicy,
    timeout: Duration,
    connect_timeout: Duration,
    max_body_bytes: usize,
) -> Result<BoundedFetch, String> {
    if policy == DestinationPolicy::PublicDocument {
        validate_public_url(&reqwest::Url::parse(url).map_err(|e| e.to_string())?)?;
    }
    let client = client_builder(policy, timeout, connect_timeout)
        .build()
        .map_err(|e| format!("fetch {url}: building client: {e}"))?;
    fetch_with_client(&client, url, max_body_bytes).await
}

/// What the tool `web_fetch` would get from this address, for somebody who waits for it:
/// with the same limits and, like there, without a cookie or a login.
pub(crate) async fn fetch_as_tool(url: &str) -> Result<BoundedFetch, String> {
    fetch_bounded(
        url,
        DestinationPolicy::Legacy,
        DEFAULT_TIMEOUT,
        DEFAULT_CONNECT_TIMEOUT,
        DEFAULT_MAX_BODY_BYTES,
    )
    .await
}

/// Capture with a client and initial destination already approved by the caller.
async fn fetch_with_client(
    client: &reqwest::Client,
    url: &str,
    max_body_bytes: usize,
) -> Result<BoundedFetch, String> {
    let mut resp = client
        .get(url)
        .header("user-agent", "pi-coding-agent/1.0")
        .send()
        .await
        .map_err(|e| format!("fetch {url}: {e}"))?;
    // Reqwest has accepted the original URL. Parse it separately to retain
    // the initial URL across redirects and preserve Reqwest's request errors.
    let requested_url = reqwest::Url::parse(url).map_err(|e| format!("fetch {url}: {e}"))?;
    let status = resp.status();
    let final_url = resp.url().clone();

    // The decoded length may be unknown (e.g. chunked or decompressed).
    // At equality, a known oversized response needs no further read;
    // otherwise we must distinguish EOF, another byte and a read error.
    let known_oversize = resp
        .content_length()
        .is_some_and(|len| len > max_body_bytes as u64);
    let mut body: Vec<u8> = Vec::new();
    let capture_status = loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                let room = max_body_bytes - body.len();
                body.extend_from_slice(&chunk[..chunk.len().min(room)]);
                if chunk.len() > room || (known_oversize && body.len() == max_body_bytes) {
                    break "over_cap";
                }
            }
            Ok(None) => break "complete",
            Err(e) => {
                // Body errors after some bytes arrived (timeout mid-body,
                // reset): surface what we have rather than discarding it —
                // the model usually only needs the head anyway.
                if body.is_empty() {
                    return Err(format!("fetch {url}: reading body: {e}"));
                }
                break "interrupted";
            }
        }
    };
    drop(resp); // Do not drain an oversized response.
    Ok(BoundedFetch {
        requested_url,
        final_url,
        status,
        body,
        capture_status,
    })
}

fn public_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if let Err(error) = validate_public_url(attempt.url()) {
            return attempt.error(error);
        }
        // The first entry of `previous` is the initial URL, not a redirect.
        if attempt.previous().len() > PUBLIC_MAX_REDIRECTS {
            return attempt.error("too many redirects");
        }
        attempt.follow()
    })
}

fn validate_public_url(url: &reqwest::Url) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("public fetch requires HTTP(S) without URL credentials".into());
    }
    let host = url.host_str().ok_or("public fetch requires a host")?;
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    if name == "localhost" || name.ends_with(".localhost") || name.ends_with(".local") {
        return Err("public fetch requires a public host".into());
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        if !is_public_address(ip) {
            return Err("public fetch requires a public address".into());
        }
    }
    Ok(())
}

// Conservatively exclude special-purpose and non-unicast address space.
fn is_public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_documentation()
                || a == 0
                || a >= 224
                || (a == 100 && (64..=127).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 192 && b == 88 && c == 99)
                || (a == 198 && (18..=19).contains(&b)))
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            // Global unicast only; exclude special-purpose, documentation
            // and transition ranges rather than relying on unstable is_global.
            (segments[0] & 0xe000) == 0x2000
                && !(segments[0] == 0x2001 && segments[1] < 0x0200)
                && !(segments[0] == 0x2001 && segments[1] == 0x0db8)
                && segments[0] != 0x2002
                && segments[0] != 0x3fff
        }
    }
}

struct SystemResolver;

impl Resolve for SystemResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addresses: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// Validate the connector's actual lookup inside that lookup: an empty answer
/// or any nonpublic address, even beside public ones, fails the connection.
/// The connector receives exactly the checked addresses (no second lookup),
/// preserving the original hostname for TLS.
struct PublicResolver<R>(R);

impl<R: Resolve> Resolve for PublicResolver<R> {
    fn resolve(&self, name: Name) -> Resolving {
        let pending = self.0.resolve(name);
        Box::pin(async move {
            let addresses: Vec<SocketAddr> = pending.await?.collect();
            if addresses.is_empty() || addresses.iter().any(|addr| !is_public_address(addr.ip())) {
                return Err("public fetch requires exclusively public DNS addresses".into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    let mut last_ws = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                if !last_ws {
                    out.push(' ');
                    last_ws = true;
                }
            }
            c if in_tag => {
                let _ = c;
            }
            c if c.is_whitespace() => {
                if !last_ws {
                    out.push(' ');
                    last_ws = true;
                }
            }
            c => {
                out.push(c);
                last_ws = false;
            }
        }
    }
    out.trim().to_string()
}

// ---- web_extract ---------------------------------------------------------

/// Deadline for the whole extraction: every fetch, rewrite and adapter run.
const EXTRACT_DEADLINE: Duration = Duration::from_secs(45);
const EXTRACT_DEFAULT_CHARS: usize = 8000;
const EXTRACT_DEFAULT_LINES: usize = 200;
const EXTRACT_MAX_LINES: usize = 2000;

/// Network seam: production uses the shared public-document transport.
#[async_trait]
trait ExtractTransport: Send + Sync {
    async fn fetch(&self, url: &str) -> Result<BoundedFetch, String>;
}

struct PublicTransport;

#[async_trait]
impl ExtractTransport for PublicTransport {
    async fn fetch(&self, url: &str) -> Result<BoundedFetch, String> {
        fetch_public_document(url).await
    }
}

/// Which adapter handles a URL, after any rewrite. `fetch_url` is what is
/// actually requested (through the public-document policy); `anchor` is the
/// citation target for the extracted content.
enum Adapter {
    Arxiv,
    Github {
        range: Option<(usize, Option<usize>)>,
    },
}

struct ExtractPlan {
    adapter: Adapter,
    fetch_url: String,
    /// Hosts the final (post-redirect) URL may be on.
    hosts: &'static [&'static str],
    anchor: String,
}

fn valid_arxiv_id(id: &str) -> bool {
    let base = id.split_once('v').map_or(id, |(b, v)| {
        if !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()) {
            b
        } else {
            id
        }
    });
    let digits = |s: &str, n: std::ops::RangeInclusive<usize>| {
        n.contains(&s.len()) && s.bytes().all(|c| c.is_ascii_digit())
    };
    if let Some((ym, num)) = base.split_once('.') {
        return digits(ym, 4..=4) && digits(num, 4..=5);
    }
    base.split_once('/').is_some_and(|(arch, num)| {
        !arch.is_empty()
            && arch.bytes().all(|c| c.is_ascii_lowercase() || c == b'-')
            && digits(num, 7..=7)
    })
}

/// Parse `L10` / `L10-L20` into a 1-based inclusive range.
fn parse_line_fragment(fragment: Option<&str>) -> Option<(usize, Option<usize>)> {
    let rest = fragment?.strip_prefix('L')?;
    let (start, end) = match rest.split_once("-L") {
        Some((s, e)) => (s, Some(e.parse::<usize>().ok()?)),
        None => (rest, Some(rest.parse::<usize>().ok()?)),
    };
    let start = start.parse::<usize>().ok().filter(|s| *s >= 1)?;
    Some((start, end.filter(|e| *e >= start)))
}

fn plan_extract(raw: &str) -> Result<ExtractPlan, String> {
    let url = reqwest::Url::parse(raw).map_err(|e| format!("invalid url: {e}"))?;
    if url.scheme() != "https" {
        return Err("web_extract requires an HTTPS URL".into());
    }
    validate_public_url(&url)?;
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let segs: Vec<&str> = url.path_segments().map(|s| s.collect()).unwrap_or_default();
    match (host.as_str(), segs.as_slice()) {
        ("arxiv.org" | "www.arxiv.org", ["abs" | "pdf", id @ ..]) if !id.is_empty() => {
            // A /pdf/ link is rewritten to its abstract page; the PDF adapter
            // is a separate part of this feature.
            let id = id.join("/");
            let id = id.strip_suffix(".pdf").unwrap_or(&id);
            if !valid_arxiv_id(id) {
                return Err("unsupported arXiv identifier".into());
            }
            let abs = format!("https://arxiv.org/abs/{id}");
            Ok(ExtractPlan {
                adapter: Adapter::Arxiv,
                fetch_url: abs.clone(),
                hosts: &["arxiv.org", "www.arxiv.org"],
                anchor: abs,
            })
        }
        ("github.com", [owner, repo, "blob", git_ref, path @ ..])
        | ("raw.githubusercontent.com", [owner, repo, git_ref, path @ ..])
            if !path.is_empty() =>
        {
            let path = path.join("/");
            Ok(ExtractPlan {
                adapter: Adapter::Github {
                    range: parse_line_fragment(url.fragment()),
                },
                fetch_url: format!(
                    "https://raw.githubusercontent.com/{owner}/{repo}/{git_ref}/{path}"
                ),
                hosts: &["raw.githubusercontent.com"],
                anchor: format!("https://github.com/{owner}/{repo}/blob/{git_ref}/{path}"),
            })
        }
        _ => Err(
            "unsupported source: expected an arXiv abstract page or an HTTPS GitHub source file"
                .into(),
        ),
    }
}

fn decode_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// `content` attribute of every `<meta name="{name}" ...>` tag.
fn meta_values(html: &str, name: &str) -> Vec<String> {
    let needle = format!("name=\"{name}\"");
    let mut out = Vec::new();
    for (at, _) in html.match_indices(&needle) {
        let Some(open) = html[..at].rfind('<') else {
            continue;
        };
        let Some(close) = html[at..].find('>') else {
            continue;
        };
        let tag = &html[open..at + close];
        if let Some(c) = tag.find("content=\"") {
            let rest = &tag[c + 9..];
            if let Some(end) = rest.find('"') {
                out.push(decode_entities(rest[..end].trim()));
            }
        }
    }
    out
}

fn extract_arxiv(html: &str) -> Result<String, String> {
    let title = meta_values(html, "citation_title").into_iter().next();
    let Some(title) = title else {
        return Err("arXiv page has no citation_title metadata".into());
    };
    let abstract_text = meta_values(html, "citation_abstract")
        .into_iter()
        .next()
        .ok_or("arXiv page has no abstract")?;
    let authors = meta_values(html, "citation_author").join("; ");
    Ok(format!(
        "Title: {title}\nAuthors: {authors}\nAbstract: {}",
        abstract_text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    ))
}

/// Number the selected lines `start..` within a byte budget. Returns the text
/// and the last line included.
fn window_lines(lines: &[&str], start: usize, end: usize, max_bytes: usize) -> (String, usize) {
    let mut out = String::new();
    let mut last = start - 1;
    for (i, line) in lines[start - 1..end].iter().enumerate() {
        let row = format!("{}: {line}\n", start + i);
        if out.len() + row.len() > max_bytes {
            break;
        }
        out.push_str(&row);
        last = start + i;
    }
    (out, last)
}

/// Extract bounded, anchored text from public documents: arXiv abstract pages
/// and HTTPS GitHub source files. Requires explicit approval; every request
/// (including URL rewrites) goes through the public-document fetch policy.
pub struct WebExtractTool {
    transport: Arc<dyn ExtractTransport>,
    deadline: Duration,
}

impl Default for WebExtractTool {
    fn default() -> Self {
        Self {
            transport: Arc::new(PublicTransport),
            deadline: EXTRACT_DEADLINE,
        }
    }
}

impl WebExtractTool {
    pub fn new() -> Self {
        Self::default()
    }

    async fn run(
        &self,
        requested: &str,
        max_chars: usize,
        max_lines: usize,
    ) -> Result<AgentToolResult, String> {
        let plan = plan_extract(requested)?;
        let fetched = self.transport.fetch(&plan.fetch_url).await?;
        // A redirect may have left the rewritten source: re-apply the policy.
        validate_public_url(&fetched.final_url)?;
        let final_host = fetched
            .final_url
            .host_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if fetched.final_url.scheme() != "https" || !plan.hosts.contains(&final_host.as_str()) {
            return Err(format!(
                "redirected outside the supported source to {final_host}"
            ));
        }
        if !fetched.status.is_success() {
            return Err(format!("source returned HTTP {}", fetched.status));
        }
        match fetched.capture_status {
            "complete" => {}
            "over_cap" => return Err("input exceeds the document size budget".into()),
            other => return Err(format!("incomplete capture of the source ({other})")),
        }
        let text = std::str::from_utf8(&fetched.body).map_err(|_| "source is not UTF-8 text")?;
        let budget = max_chars.min(PREVIEW_BYTES - 1024);
        let (anchor, body, complete, unit) = match plan.adapter {
            Adapter::Arxiv => {
                let doc = extract_arxiv(text)?;
                let shown = truncate_to_budget(&doc, budget);
                let done = shown.len() == doc.len();
                let marker = if done {
                    String::new()
                } else {
                    format!(
                        "\n[truncated: {} of {} bytes shown]",
                        shown.len(),
                        doc.len()
                    )
                };
                (
                    plan.anchor.clone(),
                    format!("{shown}{marker}"),
                    done,
                    json!({"unit": "bytes", "shown": shown.len(), "total": doc.len()}),
                )
            }
            Adapter::Github { range } => {
                let lines: Vec<&str> = text.lines().collect();
                let total = lines.len();
                let (start, req_end) = range.unwrap_or((1, None));
                if total == 0 || start > total {
                    return Err(format!("line range starts beyond the file ({total} lines)"));
                }
                let end = req_end
                    .unwrap_or(start + max_lines - 1)
                    .min(start + max_lines - 1)
                    .min(total);
                let (shown, last) = window_lines(&lines, start, end, budget);
                if last < start {
                    return Err("first requested line exceeds the output budget".into());
                }
                let anchor = format!("{}#L{start}-L{last}", plan.anchor);
                let done = last == req_end.unwrap_or(total).min(total);
                let marker = if done {
                    String::new()
                } else {
                    format!("[truncated: lines {start}-{last} of {total} shown]\n")
                };
                (
                    anchor,
                    format!("{shown}{marker}"),
                    done,
                    json!({"unit": "lines", "start": start, "end": last, "total": total}),
                )
            }
        };
        let citation = super::citation::SourceCitation::from_url(&anchor)
            .ok_or("could not form a source citation")?;
        let mut result = AgentToolResult::text(format!("SOURCE {}\n{body}", citation.url()));
        result.details = json!({
            "requested_url": requested,
            "final_url": fetched.final_url.as_str(),
            "citations": [citation],
            "extent": unit,
            "truncated": !complete,
        });
        Ok(result.with_output_meta(OutputMeta {
            complete,
            truncation: None,
            capture_failure: None,
        }))
    }
}

#[async_trait]
impl AgentTool for WebExtractTool {
    fn name(&self) -> &str {
        "web_extract"
    }
    fn concurrency(&self) -> crate::types::Concurrency {
        crate::types::Concurrency::Shared
    }
    fn requires_permission(&self) -> bool {
        true
    }
    fn description(&self) -> &str {
        "Extract bounded text with a stable source anchor from a public arXiv abstract page \
(https://arxiv.org/abs/<id>) or an HTTPS GitHub source file (github.com/<owner>/<repo>/blob/<ref>/<path>, \
optional #L10-L20 line range). Output is truncated with an explicit marker; unsupported or oversized \
sources return an error."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "Absolute HTTPS URL of a supported document"},
                "max_chars": {"type": "integer", "default": EXTRACT_DEFAULT_CHARS},
                "max_lines": {"type": "integer", "default": EXTRACT_DEFAULT_LINES}
            },
            "required": ["url"]
        })
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        let url = args
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or("missing 'url'")?;
        let num = |key: &str, default: usize| {
            args.get(key)
                .and_then(|v| v.as_u64())
                .map_or(default, |n| n as usize)
        };
        let max_chars = num("max_chars", EXTRACT_DEFAULT_CHARS).max(1);
        let max_lines = num("max_lines", EXTRACT_DEFAULT_LINES).clamp(1, EXTRACT_MAX_LINES);
        tokio::time::timeout(self.deadline, self.run(url, max_chars, max_lines))
            .await
            .map_err(|_| {
                format!(
                    "web_extract exceeded its {}s operation deadline",
                    self.deadline.as_secs()
                )
            })?
    }
}

/// Interpret `max_chars` as a byte budget, backing up to a UTF-8 boundary.
fn truncate_to_budget(s: &str, max_chars: usize) -> &str {
    let mut cut = max_chars.min(s.len());
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    &s[..cut]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    #[test]
    fn valid_arxiv_id_accepts_modern_and_legacy_ids() {
        for id in [
            "2401.1234",
            "2401.12345",
            "2401.12345v3",
            "hep-th/9901001",
            "math-ph/0101001v2",
        ] {
            assert!(valid_arxiv_id(id), "expected to accept {id:?}");
        }
    }

    #[test]
    fn valid_arxiv_id_rejects_malformed_ids() {
        for id in [
            "240.1234",
            "2401.123",
            "2401.123456",
            "2401.1234v",
            "2401.1234vx",
            "HEP-TH/9901001",
            "/9901001",
            "hep-th/990100",
            "",
        ] {
            assert!(!valid_arxiv_id(id), "expected to reject {id:?}");
        }
    }

    #[test]
    fn decode_entities_decodes_supported_entities_once() {
        for (encoded, decoded) in [
            ("&lt;", "<"),
            ("&gt;", ">"),
            ("&quot;", "\""),
            ("&#39;", "'"),
            ("&amp;", "&"),
            ("&amp;lt;", "&lt;"),
        ] {
            assert_eq!(decode_entities(encoded), decoded, "input: {encoded:?}");
        }
    }

    #[test]
    fn public_document_url_and_resolution_policy() {
        for url in [
            "http://localhost/",
            "http://127.0.0.1/",
            "http://10.0.0.1/",
            "http://192.168.1.1/",
            "http://169.254.1.1/",
            "http://[::1]/",
            "http://[fc00::1]/",
            "http://[fe80::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://localhost./",
            "http://name.local/",
            "https://user:secret@example.com/",
            "file:///document",
        ] {
            assert!(
                validate_public_url(&reqwest::Url::parse(url).unwrap()).is_err(),
                "{url}"
            );
        }
        let start = reqwest::Url::parse("https://example.com/docs/start").unwrap();
        for location in ["../next", "https://example.org/next"] {
            assert!(validate_public_url(&start.join(location).unwrap()).is_ok());
        }
        for url in [
            "https://8.8.8.8/",
            "https://[2606:4700::1111]/",
            "https://[2001:4860:4860::8888]/",
        ] {
            assert!(
                validate_public_url(&reqwest::Url::parse(url).unwrap()).is_ok(),
                "{url}"
            );
        }
        for public in [
            "8.8.8.8",
            "1.1.1.1",
            "2606:4700::1111",
            "2001:4860:4860::8888",
        ] {
            assert!(is_public_address(public.parse().unwrap()), "{public}");
        }
        for nonpublic in [
            "0.0.0.0",
            "100.64.0.1",
            "172.16.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "203.0.113.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::ffff:127.0.0.1",
            "2001::1",
            "2001:db8::1",
            "2002::1",
            "3fff::1",
            "ff02::1",
        ] {
            assert!(
                !is_public_address(nonpublic.parse().unwrap()),
                "{nonpublic}"
            );
        }
    }

    /// Scripted answer; records that the connector actually asked for a name.
    struct FixtureResolver(Vec<SocketAddr>, Arc<std::sync::atomic::AtomicBool>);

    impl Resolve for FixtureResolver {
        fn resolve(&self, name: Name) -> Resolving {
            if name.as_str() == "example.invalid" {
                self.1.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            let addresses = self.0.clone();
            Box::pin(async move { Ok(Box::new(addresses.into_iter()) as Addrs) })
        }
    }

    #[tokio::test]
    async fn public_resolver_returns_exactly_the_checked_complete_answer() {
        let public: Vec<SocketAddr> = ["8.8.8.8:0", "[2606:4700::1111]:0"]
            .iter()
            .map(|addr| addr.parse().unwrap())
            .collect();
        let name = || "documents.example".parse::<Name>().unwrap();
        let resolver = FixtureResolver(public.clone(), Arc::default());
        let resolved: Vec<SocketAddr> = PublicResolver(resolver)
            .resolve(name())
            .await
            .unwrap()
            .collect();
        assert_eq!(resolved, public);
        for nonpublic in ["127.0.0.1:0", "10.0.0.1:0", "[::1]:0", "[fc00::1]:0"] {
            let addr = nonpublic.parse().unwrap();
            let mut mixed = public.clone();
            mixed.push(addr);
            // Complete, mixed and private-only answers.
            for answer in [mixed, vec![addr]] {
                assert!(PublicResolver(FixtureResolver(answer, Arc::default()))
                    .resolve(name())
                    .await
                    .is_err());
            }
        }
        assert!(PublicResolver(FixtureResolver(vec![], Arc::default()))
            .resolve(name())
            .await
            .is_err());
    }

    async fn fixture_response(listener: &TcpListener, response: &str) {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        assert!(
            !String::from_utf8_lossy(&request)
                .to_ascii_lowercase()
                .contains("\r\nreferer:"),
            "public redirects must not forward Referer"
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    }

    const REDIRECT: &str =
        "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\ndocument";

    /// Test-only stand-in for a public origin: the real public client has no DNS
    /// overrides, and every name but `documents.example` still passes through
    /// the production validating resolver over a fixture lookup.
    fn public_fixture_client(nonpublic: SocketAddr, initial: SocketAddr) -> reqwest::Client {
        client_builder(
            DestinationPolicy::PublicDocument,
            Duration::from_secs(1),
            Duration::from_secs(1),
        )
        .resolve("documents.example", initial)
        .dns_resolver(Arc::new(PublicResolver(FixtureResolver(
            vec![nonpublic],
            Arc::default(),
        ))))
        .build()
        .unwrap()
    }

    #[tokio::test]
    async fn public_document_refuses_direct_and_redirected_local_destinations() {
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target.local_addr().unwrap();
        let private = format!("http://private.example:{}/", target_addr.port());
        // Direct requests: the production entry refuses a literal by URL
        // validation before any client exists; the validating resolver refuses
        // a name whose only answer is the loopback target.
        assert!(tokio::time::timeout(
            Duration::from_secs(2),
            fetch_public_document(&format!("http://{target_addr}/")),
        )
        .await
        .expect("direct loopback must be rejected immediately")
        .is_err());
        let client = public_fixture_client(target_addr, target_addr);
        assert!(fetch_with_client(&client, &private, 16).await.is_err());
        // Redirects to either refused destination.
        for destination in [format!("http://{target_addr}/"), private] {
            let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client = public_fixture_client(target_addr, source.local_addr().unwrap());
            let initial = format!(
                "http://documents.example:{}/",
                source.local_addr().unwrap().port()
            );
            let response = format!("HTTP/1.1 302 Found\r\nLocation: {destination}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let (_, result) = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::join!(
                    fixture_response(&source, &response),
                    fetch_with_client(&client, &initial, 16)
                )
            })
            .await
            .unwrap();
            assert!(result.is_err());
        }
        // No refused destination ever accepted a connection.
        assert!(
            tokio::time::timeout(Duration::from_millis(50), target.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn public_document_safe_redirect_keeps_urls_and_body_cap() {
        let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = source.local_addr().unwrap();
        let final_addr = target.local_addr().unwrap();
        // Both fixture origins stand in for public hosts; no external socket
        // or system DNS is contacted by this test.
        let client = client_builder(
            DestinationPolicy::PublicDocument,
            Duration::from_secs(2),
            Duration::from_secs(1),
        )
        .resolve("documents.example", addr)
        .resolve("other.example", final_addr)
        .build()
        .unwrap();
        let url = format!("http://documents.example:{}/start", addr.port());
        let final_url = format!("http://other.example:{}/document", final_addr.port());
        let redirect = format!("HTTP/1.1 302 Found\r\nLocation: {final_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let server = async {
            fixture_response(&source, REDIRECT).await;
            fixture_response(&source, &redirect).await;
            fixture_response(&target, OK).await;
        };
        let (_, result) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(server, fetch_with_client(&client, &url, 4))
        })
        .await
        .unwrap();
        let result = result.unwrap();
        assert_eq!(result.requested_url.as_str(), url);
        assert_eq!(result.final_url.as_str(), final_url);
        assert_eq!(result.body, b"docu");
        assert_eq!(result.capture_status, "over_cap");
        assert_eq!(result.status, reqwest::StatusCode::OK);
    }

    #[tokio::test]
    async fn public_document_redirect_chain_uses_one_deadline() {
        let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = source.local_addr().unwrap();
        let client = client_builder(
            DestinationPolicy::PublicDocument,
            Duration::from_millis(400),
            Duration::from_secs(1),
        )
        .resolve("documents.example", addr)
        .build()
        .unwrap();
        let url = format!("http://documents.example:{}/start", addr.port());
        let server = async {
            tokio::time::sleep(Duration::from_millis(250)).await;
            fixture_response(&source, REDIRECT).await;
            tokio::time::sleep(Duration::from_millis(250)).await;
            // The second request may already have timed out; don't require a
            // successful write to that closed connection.
            let (mut socket, _) = source.accept().await.unwrap();
            let _ = socket.write_all(OK.as_bytes()).await;
            std::future::pending::<()>().await;
        };
        // On a stalled machine the first deadline ends the fetch before the redirect,
        // and no second request comes.
        let result = tokio::select! {
            result = fetch_with_client(&client, &url, 16) => result,
            () = server => unreachable!(),
        };
        assert!(
            result.is_err(),
            "redirect must not reset the fetch deadline"
        );
    }

    #[tokio::test]
    async fn public_document_allows_five_redirects_and_refuses_the_sixth() {
        for redirects in [5, 6] {
            let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = source.local_addr().unwrap();
            let url = format!("http://documents.example:{}/start", addr.port());
            let client = public_fixture_client(addr, addr);
            let server = async {
                for _ in 0..redirects {
                    fixture_response(&source, REDIRECT).await;
                }
                if redirects == 5 {
                    fixture_response(&source, OK).await;
                }
            };
            let (_, result) = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::join!(server, fetch_with_client(&client, &url, 16))
            })
            .await
            .expect("redirect rejection must not open a seventh connection");
            if redirects == 5 {
                let result = result.unwrap();
                assert_eq!(result.body, b"document");
                assert_eq!(result.capture_status, "complete");
            } else {
                assert!(result.is_err(), "sixth redirect must be refused");
                assert!(
                    tokio::time::timeout(Duration::from_millis(50), source.accept())
                        .await
                        .is_err(),
                    "refused redirect must not connect"
                );
            }
        }
    }

    async fn reply(listener: &TcpListener, response: &str) {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(&mut socket);
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        socket.write_all(response.as_bytes()).await.unwrap();
    }

    #[tokio::test]
    async fn public_document_redirect_omits_referrer_while_legacy_preserves_it() {
        async fn capture_and_reply(listener: &TcpListener, response: &str) -> Vec<String> {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut lines = Vec::new();
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                lines.push(line.trim_end().to_owned());
            }
            socket.write_all(response.as_bytes()).await.unwrap();
            lines
        }

        fn header<'a>(lines: &'a [String], name: &str) -> Option<&'a str> {
            lines.iter().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then_some(value.trim())
            })
        }

        // Distinct origins and synthetic query credentials only. Keep the actual
        // policy builder/redirect callback; override DNS for these fixture names
        // only, so no public network or production destination exception is used.
        for policy in [DestinationPolicy::Legacy, DestinationPolicy::PublicDocument] {
            let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let destination = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let source_addr = source.local_addr().unwrap();
            let destination_addr = destination.local_addr().unwrap();
            let url = format!(
                "http://source.invalid:{}/private/document?access_token=synthetic-only",
                source_addr.port()
            );
            let final_url = format!(
                "http://destination.invalid:{}/document",
                destination_addr.port()
            );
            let client = client_builder(policy, Duration::from_secs(2), Duration::from_secs(1))
                .no_proxy() // Keep Legacy's fixture independent of the host environment.
                .resolve("source.invalid", source_addr)
                .resolve("destination.invalid", destination_addr)
                .build()
                .unwrap();
            let redirect = format!(
                "HTTP/1.1 302 Found\r\nLocation: {final_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let ((initial, redirected), response) =
                tokio::time::timeout(Duration::from_secs(5), async {
                    tokio::join!(
                        async {
                            let initial = capture_and_reply(&source, &redirect).await;
                            let redirected = capture_and_reply(
                                &destination,
                                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                            )
                            .await;
                            (initial, redirected)
                        },
                        fetch_with_client(&client, &url, 2)
                    )
                })
                .await
                .expect("both fixture servers and the redirect must finish");
            let response = response.unwrap();
            assert_eq!(response.requested_url.as_str(), url);
            assert_eq!(response.status, reqwest::StatusCode::OK);
            assert_eq!(response.final_url.as_str(), final_url);
            assert_eq!(response.body, b"ok");
            assert_eq!(response.capture_status, "complete");
            assert_eq!(
                initial[0],
                "GET /private/document?access_token=synthetic-only HTTP/1.1"
            );
            assert_eq!(header(&initial, "referer"), None);
            assert_eq!(redirected[0], "GET /document HTTP/1.1");
            assert_eq!(
                header(&redirected, "host"),
                Some(format!("destination.invalid:{}", destination_addr.port()).as_str())
            );
            let expected = (policy == DestinationPolicy::Legacy).then_some(url.as_str());
            assert_eq!(header(&redirected, "referer"), expected, "{policy:?}");
        }
    }

    #[tokio::test]
    async fn legacy_redirect_preserves_final_url_and_body_cap() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("HTTP://{}/start", listener.local_addr().unwrap());
        let server = async {
            reply(&listener, "HTTP/1.1 302 Found\r\nLocation: /end\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
            reply(
                &listener,
                "HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nabcdefgh",
            )
            .await;
        };
        let (_, result) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                server,
                bounded_fetch(
                    &url,
                    FetchPolicy::Legacy,
                    Duration::from_secs(2),
                    Duration::from_secs(1),
                    4
                )
            )
        })
        .await
        .unwrap();
        let result = result.unwrap();
        assert_eq!(result.requested_url, url);
        assert_eq!(result.final_url.path(), "/end");
        assert_eq!(result.body, b"abcd");
        assert_eq!(result.capture_status, "over_cap");
    }

    #[tokio::test]
    async fn redirect_chain_uses_one_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/start", listener.local_addr().unwrap());
        let server = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            reply(&listener, "HTTP/1.1 302 Found\r\nLocation: /end\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
            let (_socket, _) = listener.accept().await.unwrap();
            // Later than the deadline, and earlier than one that began anew here.
            tokio::time::sleep(Duration::from_millis(900)).await;
        };
        let fetch = bounded_fetch(
            &url,
            FetchPolicy::Legacy,
            Duration::from_secs(1),
            Duration::from_secs(2),
            16,
        );
        // On a stalled machine both can be due at once, and the deadline was first.
        tokio::select! {
            biased;
            result = fetch => assert!(result.is_err()),
            () = server => panic!("fetch exceeded its deadline"),
        }
    }

    #[tokio::test]
    async fn public_redirect_policy_refuses_non_public_location() {
        // Exercise the actual Reqwest redirect callback in isolation. The
        // fixture's initial socket is local; production additionally checks
        // the initial URL before constructing a request.
        for location in ["/end", "http://10.0.0.1/end"] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/start", listener.local_addr().unwrap());
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(2))
                .redirect(public_redirect_policy())
                .build()
                .unwrap();
            let response = format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let (_, result) = tokio::join!(reply(&listener, &response), client.get(url).send());
            assert!(result.unwrap_err().is_redirect());
        }
    }

    #[tokio::test]
    async fn public_redirect_reaches_resolver_for_public_hostname() {
        // Stop at the DNS boundary, without contacting an external host.
        let looked_up = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/start", listener.local_addr().unwrap());
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .dns_resolver(Arc::new(PublicResolver(FixtureResolver(
                vec!["10.0.0.1:0".parse().unwrap()],
                looked_up.clone(),
            ))))
            .redirect(public_redirect_policy())
            .build()
            .unwrap();
        let (_, result) = tokio::join!(
            reply(&listener, "HTTP/1.1 302 Found\r\nLocation: http://example.invalid/end\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
            client.get(url).send()
        );
        assert!(result.is_err());
        assert!(looked_up.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn truncate_never_splits_a_utf8_char() {
        // 20 bytes of 'é' (2 bytes each); a byte budget of 5 lands mid-char.
        // Pre-fix this panicked; now it walks back to byte 4.
        let s = "é".repeat(10);
        assert_eq!(truncate_to_budget(&s, 5), "éé");
        // under budget → returned untouched
        assert_eq!(truncate_to_budget("hi", 100), "hi");
        // ASCII at an exact boundary still works
        assert_eq!(truncate_to_budget("abcdef", 3), "abc");
    }

    /// A server that accepts and then never responds must NOT hang the turn:
    /// the fetch errors out within the tool's own deadline. Pre-fix, the
    /// default reqwest client had NO timeout and this hung forever (the turn
    /// timeout only bounds the provider stream, not tools).
    #[tokio::test]
    async fn hung_server_times_out_instead_of_hanging_the_turn() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Accept connections but never write a byte.
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    break;
                };
                // Hold the socket open, silent, far longer than the test.
                tokio::spawn(async move {
                    let _sock = sock;
                    tokio::time::sleep(Duration::from_secs(60)).await;
                });
            }
        });

        let tool = WebFetchTool::with_limits(
            Duration::from_millis(300),
            Duration::from_millis(300),
            DEFAULT_MAX_BODY_BYTES,
        );
        let start = Instant::now();
        let err = tool
            .execute("t", json!({ "url": format!("http://{addr}/") }))
            .await
            .expect_err("a silent server must produce a fetch error, not hang");
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "fetch must fail within the tool deadline, took {:?}",
            start.elapsed()
        );
        assert!(err.contains("fetch"), "error names the fetch: {err}");
    }

    /// A response body larger than the cap is read only up to the cap — memory
    /// stays bounded and the result carries an explicit cap note. Pre-fix,
    /// `resp.text().await` buffered the ENTIRE body (a multi-GB download or an
    /// endless stream grew daemon RAM without bound).
    #[tokio::test]
    async fn oversized_body_is_capped_not_buffered_whole() {
        assert_early_stop(false, true).await;
        assert_early_stop(false, false).await; // Known overflow without another byte.
        assert_early_stop(true, true).await;
    }

    async fn assert_early_stop(chunked: bool, send_sentinel: bool) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cap = 16 * 1024;
        let prefix = "0123456789abcdef".repeat(cap / 16);
        let sentinel = "OVER_CAP_SENTINEL_MUST_NOT_BE_RETAINED";
        let url = format!("http://{addr}/big");
        let fetch_timeout = Duration::from_secs(5);
        let tool = WebFetchTool::with_limits(fetch_timeout, fetch_timeout, cap);
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();

        let server = async {
            let (mut sock, _) = listener.accept().await.unwrap();
            // Leave one advertised byte (or the terminating chunk) unsent:
            // even a reader that discards excess bytes cannot reach EOF.
            let response = if chunked {
                format!(
                    "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n{cap:x}\r\n{prefix}\r\n{:x}\r\n{sentinel}\r\n",
                    sentinel.len()
                )
            } else {
                let body = if send_sentinel {
                    format!("{prefix}{sentinel}")
                } else {
                    prefix.clone()
                };
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\ncontent-type: text/plain\r\n\r\n{body}",
                    body.len() + 1
                )
            };
            sock.write_all(response.as_bytes()).await.unwrap();
            ready_tx.send(()).unwrap();
            // Keep the response incomplete until the fetch has returned.
            let _ = release_rx.await;
        };
        let fetch = async {
            let (result, ready) = tokio::join!(
                tool.execute("t", json!({ "url": url, "max_chars": cap * 2 })),
                ready_rx,
            );
            ready.expect("server must supply the cap-sized prefix");
            release_tx.send(()).unwrap();
            result
        };
        // Bound the entire fixture, including accept/write/synchronization and
        // cleanup. Both futures are dropped on timeout, so no server is leaked.
        let (_, result) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(server, fetch)
        })
        .await
        .expect("fetch must stop at the cap, before its five-second timeout or EOF");
        let res = result.expect("a capped download must still succeed");
        let text = res.content[0].as_text().unwrap();
        assert!(
            !text.contains(sentinel),
            "over-cap bytes must not be retained"
        );
        assert!(text.starts_with(&format!("GET {url} [200 OK]\n")));
        assert_preview(&res, "over_cap", cap, cap, &prefix);
    }

    fn assert_preview(
        res: &AgentToolResult,
        status: &str,
        captured: usize,
        rendered: usize,
        excerpt: &str,
    ) {
        let shown = excerpt.len();
        let complete = status == "complete";
        let reason = if complete {
            "store_unavailable"
        } else {
            "capture_failed"
        };
        let text = res.content[0].as_text().unwrap();
        assert_eq!(
            text.split_once('\n').unwrap().1,
            format!(
                "{excerpt}\n[rendered text bytes 0..{shown} (end exclusive) of {rendered} \
                 from captured prefix; decoded body: {captured} bytes captured ({status}); \
                 full body recovery unavailable ({reason})]"
            )
        );
        assert_eq!(
            res.details["body"],
            json!({
                "captured_bytes": captured,
                "capture_status": status,
                "recovery": {"status": "unavailable", "reason": reason}
            })
        );
        assert_eq!(
            res.details["excerpt"],
            json!({
                "unit": "rendered_text_bytes",
                "shown": {"start": 0, "end": shown},
                "total_bytes": rendered
            })
        );
        assert!(res.is_bounded_by_producer());
        let meta = res.output_meta().unwrap();
        assert_eq!(meta.complete, complete && shown == rendered);
        assert_eq!(
            meta.capture_failure
                .as_ref()
                .map(|failure| failure.reason.as_str()),
            (!complete).then_some(status)
        );
        assert!(meta.truncation.is_none(), "not a line-based window");
        assert!(text.len() + meta.footer().map_or(0, |s| s.len() + 2) <= 32 * 1024);
    }

    async fn fetch_response(
        framing: &str,
        body: &[u8],
        cap: usize,
        max_chars: usize,
        hang: bool,
    ) -> Result<AgentToolResult, String> {
        fetch_response_with_store(framing, body, cap, max_chars, hang, None).await
    }

    async fn fetch_response_with_store(
        framing: &str,
        body: &[u8],
        cap: usize,
        max_chars: usize,
        hang: bool,
        artifacts: Option<SharedArtifacts>,
    ) -> Result<AgentToolResult, String> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let timeout = if hang {
            Duration::from_millis(300)
        } else {
            Duration::from_secs(5)
        };
        let mut tool = WebFetchTool::with_limits(timeout, timeout, cap);
        tool.artifacts = artifacts;
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let server = async {
            let (mut sock, _) = listener.accept().await.unwrap();
            // Read the GET headers so closing a short response produces EOF.
            let mut reader = BufReader::new(&mut sock);
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            sock.write_all(format!("HTTP/1.1 200 OK\r\n{framing}\r\n\r\n").as_bytes())
                .await
                .unwrap();
            sock.write_all(body).await.unwrap();
            if hang {
                let _ = release_rx.await;
            }
        };
        let fetch = async {
            let result = tool
                .execute("t", json!({"url": url, "max_chars": max_chars}))
                .await;
            let _ = release_tx.send(());
            result
        };
        let (_, result) = tokio::time::timeout(Duration::from_secs(6), async {
            tokio::join!(server, fetch)
        })
        .await
        .unwrap();
        result
    }

    #[tokio::test]
    async fn exact_cap_is_complete_for_known_length_and_chunked() {
        for (framing, body) in [
            ("content-length: 4", &b"abcd"[..]),
            ("transfer-encoding: chunked", &b"4\r\nabcd\r\n0\r\n\r\n"[..]),
        ] {
            let result = fetch_response(framing, body, 4, 8, false).await.unwrap();
            assert_preview(&result, "complete", 4, 4, "abcd");
        }
    }

    #[tokio::test]
    async fn interrupted_body_retains_partial_prefix() {
        for (framing, body) in [
            ("content-length: 8", &b"abc"[..]),
            ("transfer-encoding: chunked", &b"3\r\nabc\r\n"[..]),
        ] {
            let result = fetch_response(framing, body, 4, 8, false).await.unwrap();
            assert_preview(&result, "interrupted", 3, 3, "abc");
        }
        // No body bytes means an ordinary tool error, not a partial result.
        let err = fetch_response("content-length: 8", b"", 4, 8, false)
            .await
            .unwrap_err();
        assert!(err.contains("reading body"), "{err}");
    }

    #[tokio::test]
    async fn interrupted_chunked_body_at_equality() {
        for hang in [false, true] {
            let result = fetch_response("transfer-encoding: chunked", b"4\r\nabcd\r\n", 4, 8, hang)
                .await
                .unwrap();
            assert_preview(&result, "interrupted", 4, 4, "abcd");
        }
    }

    #[tokio::test]
    async fn unicode_html_ranges_count_rendered_bytes_not_body_bytes() {
        let body = b"<p>  a\xc3\xa9\xe2\x82\xac  \xff </p>";
        let result = fetch_response(
            &format!("content-length: {}", body.len()),
            body,
            body.len(),
            4,
            false,
        )
        .await
        .unwrap();
        // Rendered: "aé€ �" (10 bytes). The requested byte 4 splits '€'.
        assert_preview(&result, "complete", body.len(), 10, "aé");
        let result = fetch_response("content-length: 999", body, body.len(), 4, false)
            .await
            .unwrap();
        assert_preview(&result, "over_cap", body.len(), 10, "aé");
    }

    #[tokio::test]
    async fn large_excerpt_leaves_room_for_metadata() {
        let body = "a".repeat(64 * 1024);
        let res = fetch_response(
            &format!("content-length: {}", body.len()),
            body.as_bytes(),
            body.len(),
            usize::MAX,
            false,
        )
        .await
        .unwrap();
        let shown = res.details["excerpt"]["shown"]["end"].as_u64().unwrap() as usize;
        assert!(shown > 0 && shown < body.len());
        assert_preview(&res, "complete", body.len(), body.len(), &body[..shown]);
    }

    #[tokio::test]
    async fn complete_bodies_are_retained_exactly_and_eviction_refuses_stale_uri() {
        for (framing, wire, expected) in [
            ("content-length: 4", &b"\xff\0<>"[..], &b"\xff\0<>"[..]),
            (
                "transfer-encoding: chunked",
                &b"4\r\nabcd\r\n0\r\n\r\n"[..],
                &b"abcd"[..],
            ),
            ("content-length: 0", &b""[..], &b""[..]),
        ] {
            let store = std::sync::Arc::new(std::sync::Mutex::new(
                crate::artifacts::ArtifactStore::new(8, 1),
            ));
            let result = fetch_response_with_store(framing, wire, 4, 2, false, Some(store.clone()))
                .await
                .unwrap();
            assert_eq!(result.details["body"]["recovery"]["status"], "artifact");
            let id = result.details["body"]["recovery"]["id"].as_str().unwrap();
            let uri = format!("artifact://{id}");
            assert!(result.content[0].as_text().unwrap().contains(&uri));
            assert!(result.is_bounded_by_producer());
            assert_eq!(
                store
                    .lock()
                    .unwrap()
                    .get(uri.strip_prefix("artifact://").unwrap())
                    .unwrap()
                    .bytes,
                expected
            );
            store
                .lock()
                .unwrap()
                .put_bytes("replacement", b"later".to_vec());
            let read = crate::tools::read::ReadTool::new().with_artifacts(store);
            assert!(read
                .execute("read", json!({"path": uri, "byte_offset": 0}))
                .await
                .is_err());
        }
    }

    #[tokio::test]
    async fn incomplete_and_unretained_bodies_never_advertise_artifacts() {
        for (framing, wire, budget, entries, status) in [
            ("content-length: 5", &b"abcde"[..], 8, 1, "over_cap"),
            ("content-length: 5", &b"abc"[..], 8, 1, "interrupted"),
            (
                "transfer-encoding: chunked",
                &b"4\r\nabcd\r\n"[..],
                8,
                1,
                "interrupted",
            ),
            ("content-length: 4", &b"abcd"[..], 3, 1, "complete"),
            ("content-length: 0", &b""[..], 8, 0, "complete"),
        ] {
            let store = std::sync::Arc::new(std::sync::Mutex::new(
                crate::artifacts::ArtifactStore::new(budget, entries),
            ));
            let result = fetch_response_with_store(framing, wire, 4, 4, false, Some(store.clone()))
                .await
                .unwrap();
            assert_eq!(result.details["body"]["capture_status"], status);
            assert_eq!(result.details["body"]["recovery"]["status"], "unavailable");
            assert!(!result.content[0].as_text().unwrap().contains("artifact://"));
            assert!(store.lock().unwrap().is_empty());
        }
    }

    // ---- web_extract ----
    struct FakeTransport {
        responses: std::collections::HashMap<String, (String, Vec<u8>, &'static str)>,
        seen: std::sync::Mutex<Vec<String>>,
        delay: Duration,
    }

    impl FakeTransport {
        fn with(url: &str, final_url: &str, body: &[u8], capture: &'static str) -> Self {
            let mut responses = std::collections::HashMap::new();
            responses.insert(
                url.to_owned(),
                (final_url.to_owned(), body.to_vec(), capture),
            );
            Self {
                responses,
                seen: Default::default(),
                delay: Duration::ZERO,
            }
        }
    }

    #[async_trait]
    impl ExtractTransport for FakeTransport {
        async fn fetch(&self, url: &str) -> Result<BoundedFetch, String> {
            self.seen.lock().unwrap().push(url.to_owned());
            tokio::time::sleep(self.delay).await;
            let (final_url, body, capture) = self
                .responses
                .get(url)
                .cloned()
                .ok_or_else(|| format!("no fixture for {url}"))?;
            Ok(BoundedFetch {
                requested_url: reqwest::Url::parse(url).unwrap(),
                final_url: reqwest::Url::parse(&final_url).unwrap(),
                status: reqwest::StatusCode::OK,
                body,
                capture_status: capture,
            })
        }
    }

    fn extract_tool(t: &Arc<FakeTransport>) -> WebExtractTool {
        WebExtractTool {
            transport: t.clone(),
            deadline: Duration::from_secs(5),
        }
    }

    const ARXIV_HTML: &str = r#"<html><head>
<meta name="citation_title" content="Attention &amp; Scale" />
<meta name="citation_author" content="Doe, Jane" />
<meta name="citation_author" content="Roe, Rich" />
<meta name="citation_abstract" content="We study   scaling.
Second line." />
</head></html>"#;

    #[test]
    fn web_extract_is_registered_and_requires_approval() {
        let tools = crate::tools::default_tools();
        let tool = tools
            .iter()
            .find(|t| t.name() == "web_extract")
            .expect("registered");
        assert!(tool.requires_permission());
        assert!(!WebFetchTool::new().requires_permission());
    }

    #[tokio::test]
    async fn web_extract_denies_unsupported_and_nonpublic_sources_without_fetching() {
        let t = Arc::new(FakeTransport::with(
            "x",
            "https://arxiv.org/",
            b"",
            "complete",
        ));
        let tool = extract_tool(&t);
        for url in [
            "https://example.com/doc",
            "http://arxiv.org/abs/2401.00001",
            "https://127.0.0.1/abs/2401.00001",
            "https://arxiv.org/abs/not-an-id",
            "https://github.com/o/r/tree/main/src",
            "https://user:pw@github.com/o/r/blob/main/a.rs",
        ] {
            assert!(
                tool.execute("t", json!({"url": url})).await.is_err(),
                "{url}"
            );
        }
        assert!(t.seen.lock().unwrap().is_empty());
        assert!(tool.execute("t", json!({})).await.is_err());
    }

    #[tokio::test]
    async fn arxiv_abstract_keeps_abs_anchor_and_rewrites_pdf_links() {
        let abs = "https://arxiv.org/abs/2401.00001v2";
        let t = Arc::new(FakeTransport::with(
            abs,
            abs,
            ARXIV_HTML.as_bytes(),
            "complete",
        ));
        let tool = extract_tool(&t);
        for url in [abs, "https://arxiv.org/pdf/2401.00001v2.pdf?download=1"] {
            let r = tool.execute("t", json!({"url": url})).await.unwrap();
            let text = r.content[0].as_text().unwrap();
            assert!(text.starts_with(&format!("SOURCE {abs}\n")), "{text}");
            assert!(text.contains("Title: Attention & Scale"));
            assert!(text.contains("Authors: Doe, Jane; Roe, Rich"));
            assert!(text.contains("Abstract: We study scaling. Second line."));
            assert_eq!(r.details["citations"][0]["url"], abs);
            assert_eq!(r.details["requested_url"], url);
            assert_eq!(r.details["truncated"], false);
        }
        assert_eq!(*t.seen.lock().unwrap(), vec![abs, abs]);
        let r = tool
            .execute("t", json!({"url": abs, "max_chars": 20}))
            .await
            .unwrap();
        assert_eq!(r.details["truncated"], true);
        assert!(r.content[0].as_text().unwrap().contains("[truncated:"));
    }

    #[tokio::test]
    async fn github_blob_is_rewritten_to_raw_with_line_anchors() {
        let raw = "https://raw.githubusercontent.com/o/r/abc123/src/lib.rs";
        let body: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        let t = Arc::new(FakeTransport::with(raw, raw, body.as_bytes(), "complete"));
        let tool = extract_tool(&t);
        let blob = "https://github.com/o/r/blob/abc123/src/lib.rs";

        let r = tool
            .execute("t", json!({"url": format!("{blob}#L10-L12")}))
            .await
            .unwrap();
        let text = r.content[0].as_text().unwrap();
        assert!(text.starts_with(&format!(
            "SOURCE {blob}#L10-L12\n10: line 10\n11: line 11\n12: line 12\n"
        )));
        assert_eq!(r.details["truncated"], false);
        assert_eq!(*t.seen.lock().unwrap(), vec![raw]);

        let r = tool
            .execute("t", json!({"url": format!("{blob}#L7")}))
            .await
            .unwrap();
        assert_eq!(r.details["citations"][0]["url"], format!("{blob}#L7-L7"));

        // No range: bounded by max_lines with an explicit marker.
        let r = tool
            .execute("t", json!({"url": blob, "max_lines": 5}))
            .await
            .unwrap();
        assert_eq!(r.details["citations"][0]["url"], format!("{blob}#L1-L5"));
        assert_eq!(r.details["truncated"], true);
        assert!(r.content[0]
            .as_text()
            .unwrap()
            .contains("[truncated: lines 1-5 of 30 shown]"));

        // Raw URLs map to the same blob anchor; whole short files are complete.
        let r = tool
            .execute("t", json!({"url": raw, "max_lines": 100}))
            .await
            .unwrap();
        assert_eq!(r.details["citations"][0]["url"], format!("{blob}#L1-L30"));
        assert_eq!(r.details["truncated"], false);

        let err = tool
            .execute("t", json!({"url": format!("{blob}#L99")}))
            .await
            .unwrap_err();
        assert!(err.contains("beyond the file"), "{err}");
    }

    #[tokio::test]
    async fn redirects_after_rewrites_are_denied() {
        let raw = "https://raw.githubusercontent.com/o/r/main/a.rs";
        let blob = "https://github.com/o/r/blob/main/a.rs";
        for landing in [
            "https://127.0.0.1/a.rs",
            "http://raw.githubusercontent.com/o/r/main/a.rs",
            "https://evil.example.com/a.rs",
        ] {
            let t = Arc::new(FakeTransport::with(
                raw,
                landing,
                b"fn main() {}\n",
                "complete",
            ));
            let err = extract_tool(&t)
                .execute("t", json!({"url": blob}))
                .await
                .unwrap_err();
            assert!(!err.is_empty(), "{landing}");
        }
        // The real transport refuses to follow a redirect to a nonpublic host.
        assert!(
            validate_public_url(&reqwest::Url::parse("https://169.254.169.254/").unwrap()).is_err()
        );
    }

    #[tokio::test]
    async fn over_budget_corrupt_and_slow_inputs_return_errors() {
        let abs = "https://arxiv.org/abs/2401.00001";
        for (body, capture, expect) in [
            (&b"<html>"[..], "over_cap", "size budget"),
            (b"<html>", "interrupted", "incomplete"),
            (b"\xff\xfe\x00", "complete", "UTF-8"),
            (b"<html></html>", "complete", "no citation_title"),
        ] {
            let t = Arc::new(FakeTransport::with(abs, abs, body, capture));
            let err = extract_tool(&t)
                .execute("t", json!({"url": abs}))
                .await
                .unwrap_err();
            assert!(err.contains(expect), "{err}");
        }

        let mut slow = FakeTransport::with(abs, abs, ARXIV_HTML.as_bytes(), "complete");
        slow.delay = Duration::from_secs(2);
        let tool = WebExtractTool {
            transport: Arc::new(slow),
            deadline: Duration::from_millis(50),
        };
        let err = tool.execute("t", json!({"url": abs})).await.unwrap_err();
        assert!(err.contains("deadline"), "{err}");
    }
}
