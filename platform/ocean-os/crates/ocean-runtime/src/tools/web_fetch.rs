use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{redirect, Client, StatusCode, Url};

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::types::{AgentTool, AgentToolResult};

/// Total wall-clock deadline for one fetch — connect + headers + body. The turn
/// timeout only bounds the provider stream, NOT tool execution, so without this
/// a hung server (or a tar-pit) froze the whole turn until a manual cancel.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Connect-phase deadline (DNS + TCP + TLS), tighter than the total.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Max response-body bytes buffered in memory. The body is streamed chunk by
/// chunk and reading STOPS at the cap — a multi-GB file or an endless streaming
/// endpoint can no longer grow daemon RAM without bound. 2 MiB is orders of
/// magnitude above the default 8 KB excerpt actually returned to the model.
const DEFAULT_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

// Reqwest's historical default follows up to ten HTTP(S) redirects, including
// relative Location values and changes of host or scheme. Keep that limit
// explicit for both scopes; legacy also retains system proxy/DNS behavior.
const MAX_REDIRECTS: usize = 10;

#[derive(Clone, Copy)]
enum DestinationPolicy {
    Legacy,
    PublicDocument,
}

/// Raw transport result. Use SourceCitation to project URL metadata into
/// user-visible citations (rather than exposing query credentials).
#[derive(Debug)]
pub struct BoundedFetch {
    pub requested_url: Url,
    pub final_url: Url,
    pub status: StatusCode,
    pub body: Vec<u8>,
    pub capped: bool,
}

/// Transport for future public-document extraction tools. Like the legacy
/// transport, this must be called only after normal tool dispatch/approval.
/// No new tool registration or permission authority is introduced here.
pub async fn fetch_public_document(url: &str) -> Result<BoundedFetch, String> {
    fetch_bounded(
        url,
        DestinationPolicy::PublicDocument,
        &WebFetchTool::default(),
    )
    .await
}

fn validate_public_url(url: &Url) -> Result<(), &'static str> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err("public document URL must use HTTP or HTTPS");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("public document URL must not contain credentials");
    }
    let host = url
        .host_str()
        .ok_or("public document URL must name a host")?;
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    if name == "localhost" || name.ends_with(".localhost") || name.ends_with(".local") {
        return Err("public document destination is not public");
    }
    // URL parsing canonicalizes IPv4 literals and brackets IPv6 literals.
    // Reqwest may connect to literal IPs without invoking the DNS resolver.
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        if !is_public_address(ip) {
            return Err("public document destination is not public");
        }
    }
    Ok(())
}

// Conservative global-unicast policy: exclude special-use, shared, reserved,
// documentation, local and transition ranges. In particular neither mapped
// IPv4 nor other IPv6 address-translation prefixes qualify as public IPv6.
fn is_public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !matches!(
                (a, b, c),
                (0 | 10 | 127 | 224..=255, _, _)
                    | (100, 64..=127, _)
                    | (169, 254, _)
                    | (172, 16..=31, _)
                    | (192, 0, 0 | 2)
                    | (192, 88, 99)
                    | (192, 168, _)
                    | (198, 18 | 19, _)
                    | (198, 51, 100)
                    | (203, 0, 113)
            )
        }
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            (0x2000..=0x3fff).contains(&a)
                && !matches!((a, b), (0x2001, 0..=0x1ff | 0xdb8) | (0x2002 | 0x3fff, _))
        }
    }
}

struct SystemResolver;

impl Resolve for SystemResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((host, 0)).await?;
            Ok(Box::new(addresses) as Addrs)
        })
    }
}

/// Validate the complete DNS answer inside Reqwest's actual connector instead
/// of doing a separate preflight lookup. No unverified address is returned to
/// the connector, even when the answer mixes public and nonpublic addresses.
struct PublicResolver<R>(R);

impl<R: Resolve> Resolve for PublicResolver<R> {
    fn resolve(&self, name: Name) -> Resolving {
        let pending = self.0.resolve(name);
        Box::pin(async move {
            let addresses: Vec<SocketAddr> = pending.await?.collect();
            if addresses.is_empty() || addresses.iter().any(|addr| !is_public_address(addr.ip())) {
                return Err(
                    "public document DNS answer is empty or contains a nonpublic address".into(),
                );
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

fn client_builder(policy: DestinationPolicy, limits: &WebFetchTool) -> reqwest::ClientBuilder {
    let builder = Client::builder()
        // Reqwest's total timeout wraps the redirect chain and response body.
        .timeout(limits.timeout)
        .connect_timeout(limits.connect_timeout);
    match policy {
        DestinationPolicy::Legacy => builder.redirect(redirect::Policy::limited(MAX_REDIRECTS)),
        DestinationPolicy::PublicDocument => builder
            // A proxy could resolve or route destinations outside our control.
            .no_proxy()
            .referer(false)
            .dns_resolver(Arc::new(PublicResolver(SystemResolver)))
            .redirect(redirect::Policy::custom(|attempt| {
                if let Err(error) = validate_public_url(attempt.url()) {
                    return attempt.error(error);
                }
                redirect::Policy::limited(MAX_REDIRECTS).redirect(attempt)
            })),
    }
}

async fn fetch_bounded(
    url: &str,
    policy: DestinationPolicy,
    limits: &WebFetchTool,
) -> Result<BoundedFetch, String> {
    let client = client_builder(policy, limits)
        .build()
        .map_err(|e| format!("fetch {url}: building client: {e}"))?;
    fetch_with_client(url, policy, limits.max_body_bytes, client).await
}

async fn fetch_with_client(
    url: &str,
    policy: DestinationPolicy,
    max_body_bytes: usize,
    client: Client,
) -> Result<BoundedFetch, String> {
    let requested_url = Url::parse(url).map_err(|e| format!("fetch {url}: {e}"))?;
    if matches!(policy, DestinationPolicy::PublicDocument) {
        validate_public_url(&requested_url).map_err(|e| format!("fetch {url}: {e}"))?;
    }
    let mut resp = client
        .get(requested_url.clone())
        .header("user-agent", "pi-coding-agent/1.0")
        .send()
        .await
        .map_err(|e| format!("fetch {url}: {e}"))?;
    let status = resp.status();
    let final_url = resp.url().clone();

    // Only the terminal response body is read; intermediate redirects are
    // handled by Reqwest without accumulating their bodies in our buffer.
    let mut body = Vec::new();
    let mut capped = false;
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                let room = max_body_bytes - body.len();
                if chunk.len() >= room {
                    body.extend_from_slice(&chunk[..room]);
                    capped = true;
                    break;
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(e) => {
                // Retain the historical partial-body behavior on timeout/reset.
                if body.is_empty() {
                    return Err(format!("fetch {url}: reading body: {e}"));
                }
                capped = true;
                break;
            }
        }
    }
    Ok(BoundedFetch {
        requested_url,
        final_url,
        status,
        body,
        capped,
    })
}

/// Fetch a URL and return a coarse text representation of the response body.
/// Very intentionally simple: strips HTML tags by removing `<...>` sequences,
/// collapses whitespace, and truncates to a sensible size. For richer parsing,
/// upstream callers can install a custom tool.
pub struct WebFetchTool {
    timeout: Duration,
    connect_timeout: Duration,
    max_body_bytes: usize,
}

impl Default for WebFetchTool {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
        }
    }
}

impl WebFetchTool {
    pub fn new() -> Self {
        Self::default()
    }

    /// Test seam: shrink the deadlines/cap so hang- and flood-scenarios run in
    /// milliseconds instead of the production 30s/2MiB.
    #[cfg(test)]
    fn with_limits(timeout: Duration, connect_timeout: Duration, max_body_bytes: usize) -> Self {
        Self {
            timeout,
            connect_timeout,
            max_body_bytes,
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
        "Fetch a URL via HTTPS and return a text-only excerpt of the response body. Use for documentation pages, GitHub READMEs, status checks, etc."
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

        let fetched = fetch_bounded(&url, DestinationPolicy::Legacy, self).await?;
        let status = fetched.status;
        let capped = fetched.capped;
        let text = String::from_utf8_lossy(&fetched.body);
        let stripped = strip_html(&text);
        let truncated = truncate_to_budget(stripped, max_chars);
        let cap_note = if capped {
            format!(
                "\n...(body capped at {} bytes; page continues)",
                self.max_body_bytes
            )
        } else {
            String::new()
        };
        Ok(AgentToolResult::text(format!(
            "GET {url} [{status}]\n{truncated}{cap_note}"
        )))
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

/// Truncate `s` to roughly `max_chars` BYTES, appending a "(truncated, N chars
/// total)" note. `max_chars` is a byte budget but `&str[..n]` panics if `n`
/// splits a multibyte UTF-8 char — common on any non-ASCII page — so we walk
/// back to the nearest char boundary at or below the budget.
fn truncate_to_budget(s: String, max_chars: usize) -> String {
    if s.len() <= max_chars {
        return s;
    }
    let mut cut = max_chars;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n...(truncated, {} chars total)", &s[..cut], s.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn public_url_policy_accepts_only_public_http_destinations() {
        for url in [
            "http://127.0.0.1/",
            "http://10.0.0.1/",
            "https://192.168.1.1/",
            "http://169.254.1.1/",
            "http://100.64.0.1/",
            "http://0.0.0.0/",
            "http://172.16.0.1/",
            "http://192.0.2.1/",
            "http://198.18.0.1/",
            "http://224.0.0.1/",
            "http://255.255.255.255/",
            "http://[::1]/",
            "http://[fc00::1]/",
            "http://[fe80::1]/",
            "http://[::]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[2001:db8::1]/",
            "http://[ff02::1]/",
            "http://localhost./",
            "http://name.local/",
            "file:///document",
            "https://user:password@example.com/",
        ] {
            assert!(
                validate_public_url(&Url::parse(url).unwrap()).is_err(),
                "{url}"
            );
        }
        for url in [
            "http://example.com/",
            "https://example.com/docs#section",
            "https://8.8.8.8/",
            "https://[2606:4700::1111]/",
        ] {
            assert!(
                validate_public_url(&Url::parse(url).unwrap()).is_ok(),
                "{url}"
            );
        }
    }

    struct FixtureResolver(Vec<SocketAddr>);

    impl Resolve for FixtureResolver {
        fn resolve(&self, _: Name) -> Resolving {
            let addresses = self.0.clone();
            Box::pin(async move { Ok(Box::new(addresses.into_iter()) as Addrs) })
        }
    }

    #[tokio::test]
    async fn public_resolver_returns_only_the_verified_complete_answer() {
        let public: Vec<SocketAddr> = ["8.8.8.8:0", "[2606:4700::1111]:0"]
            .iter()
            .map(|addr| addr.parse().unwrap())
            .collect();
        let name = || "documents.example".parse::<Name>().unwrap();
        let resolved: Vec<_> = PublicResolver(FixtureResolver(public.clone()))
            .resolve(name())
            .await
            .unwrap()
            .collect();
        assert_eq!(resolved, public);
        for local in ["127.0.0.1:0", "10.0.0.1:0", "[::1]:0", "[fc00::1]:0"] {
            let addr = local.parse::<SocketAddr>().unwrap();
            let mut mixed = public.clone();
            mixed.push(addr);
            for answer in [mixed, vec![addr]] {
                assert!(PublicResolver(FixtureResolver(answer))
                    .resolve(name())
                    .await
                    .is_err());
            }
        }
        assert!(PublicResolver(FixtureResolver(vec![]))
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
        socket.write_all(response.as_bytes()).await.unwrap();
    }

    const REDIRECT: &str =
        "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\ndocument";

    // The socket is a test-only stand-in for the initial public origin.
    // The real public client has no DNS overrides; every other name below
    // passes through the same validating resolver used in production.
    fn public_fixture_client(
        limits: &WebFetchTool,
        initial: SocketAddr,
        nonpublic: SocketAddr,
    ) -> Client {
        client_builder(DestinationPolicy::PublicDocument, limits)
            .resolve("documents.example", initial)
            .dns_resolver(Arc::new(PublicResolver(FixtureResolver(vec![nonpublic]))))
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn public_policy_refuses_direct_and_redirected_nonpublic_destinations() {
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target.local_addr().unwrap();
        let limits = WebFetchTool::with_limits(Duration::from_secs(1), Duration::from_secs(1), 16);
        assert!(tokio::time::timeout(
            Duration::from_secs(2),
            fetch_public_document(&format!("http://{target_addr}/")),
        )
        .await
        .expect("direct loopback must be rejected immediately")
        .is_err());
        for destination in [
            format!("http://{target_addr}/"),
            format!("http://private.example:{}/", target_addr.port()),
        ] {
            let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client = public_fixture_client(&limits, source.local_addr().unwrap(), target_addr);
            let initial = format!(
                "http://documents.example:{}/",
                source.local_addr().unwrap().port()
            );
            let response = format!("HTTP/1.1 302 Found\r\nLocation: {destination}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            assert!(fetch_with_client(
                &destination,
                DestinationPolicy::PublicDocument,
                16,
                client.clone()
            )
            .await
            .is_err());
            let (_, result) = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::join!(
                    fixture_response(&source, &response),
                    fetch_with_client(&initial, DestinationPolicy::PublicDocument, 16, client),
                )
            })
            .await
            .unwrap();
            assert!(result.is_err());
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(50), target.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn safe_redirect_retains_requested_and_final_urls_and_caps_body() {
        let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = source.local_addr().unwrap();
        let final_addr = target.local_addr().unwrap();
        let limits = WebFetchTool::default();
        // Both fixture origins stand in for public hosts; no external socket
        // or system DNS is contacted by this test.
        let client = client_builder(DestinationPolicy::PublicDocument, &limits)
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
            tokio::join!(
                server,
                fetch_with_client(&url, DestinationPolicy::PublicDocument, 4, client)
            )
        })
        .await
        .unwrap();
        let result = result.unwrap();
        assert_eq!(result.requested_url.as_str(), url);
        assert_eq!(result.final_url.as_str(), final_url);
        assert_eq!(result.body, b"docu");
        assert!(result.capped);
        assert_eq!(result.status, StatusCode::OK);
    }

    #[tokio::test]
    async fn redirect_chain_shares_one_deadline() {
        let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = source.local_addr().unwrap();
        let limits =
            WebFetchTool::with_limits(Duration::from_millis(400), Duration::from_secs(1), 16);
        let client = public_fixture_client(&limits, addr, addr);
        let url = format!("http://documents.example:{}/start", addr.port());
        let server = async {
            tokio::time::sleep(Duration::from_millis(250)).await;
            fixture_response(&source, REDIRECT).await;
            tokio::time::sleep(Duration::from_millis(250)).await;
            // The second request may already have timed out; don't require a
            // successful write to that closed connection.
            let (mut socket, _) = source.accept().await.unwrap();
            let _ = socket.write_all(OK.as_bytes()).await;
        };
        let (_, result) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                server,
                fetch_with_client(&url, DestinationPolicy::PublicDocument, 16, client)
            )
        })
        .await
        .unwrap();
        assert!(
            result.is_err(),
            "redirect must not reset the fetch deadline"
        );
    }

    #[tokio::test]
    async fn legacy_redirects_to_loopback_and_keeps_ten_hop_limit() {
        for redirects in [MAX_REDIRECTS, MAX_REDIRECTS + 1] {
            let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/start", source.local_addr().unwrap());
            let limits = WebFetchTool::default();
            let server = async {
                for _ in 0..redirects {
                    fixture_response(&source, REDIRECT).await;
                }
                if redirects == MAX_REDIRECTS {
                    fixture_response(&source, OK).await;
                }
            };
            let (_, result) = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::join!(server, limits.execute("t", json!({ "url": url })))
            })
            .await
            .unwrap();
            if redirects == MAX_REDIRECTS {
                let result = result.unwrap();
                assert_eq!(
                    result.content[0].as_text().unwrap(),
                    format!("GET {url} [200 OK]\ndocument")
                );
            } else {
                assert!(result.is_err());
            }
        }
    }

    #[test]
    fn truncate_never_splits_a_utf8_char() {
        // 20 bytes of 'é' (2 bytes each); a byte budget of 5 lands mid-char.
        // Pre-fix this panicked; now it walks back to byte 4.
        let s = "é".repeat(10);
        let out = truncate_to_budget(s.clone(), 5);
        assert!(out.starts_with("éé"), "kept whole chars: {out}");
        assert!(out.contains("truncated"));
        // under budget → returned untouched
        assert_eq!(truncate_to_budget("hi".to_string(), 100), "hi");
        // ASCII at an exact boundary still works
        assert!(truncate_to_budget("abcdef".to_string(), 3).starts_with("abc"));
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
            let body = format!("{prefix}{sentinel}");
            // Leave one advertised byte unsent: even a reader that discards
            // excess bytes cannot finish by reaching EOF/content-length.
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\ncontent-type: text/plain\r\n\r\n{body}",
                body.len() + 1
            );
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
            ready.expect("server must supply the cap-sized prefix and sentinel");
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
        assert_eq!(
            text,
            format!(
                "GET {url} [200 OK]\n{prefix}\n...(body capped at {cap} bytes; page continues)"
            )
        );
    }
}
