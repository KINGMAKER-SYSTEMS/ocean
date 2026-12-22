//! Browser-origin trust policy for the daemon's global CORS middleware.

use std::sync::{Arc, Once};

use axum::http::{header, HeaderValue, Method};
use tower_http::cors::{AllowOrigin, CorsLayer};

/// The Ocean side-panel extension's Chrome ID, fixed by the public `key` in
/// `apps/ocean-surface/extension/manifest.json` (a test derives one from the
/// other). It is the only extension trusted without operator configuration.
pub(crate) const OCEAN_EXTENSION_ID: &str = "iceinejoihmodmloohgboeheflhcdgmg";

/// The one browser-origin trust set the daemon enforces, shared by the CORS
/// layer and the cross-site write guard (`cross_site_write.rs`) so the two can
/// never disagree about which pages are "local".
///
/// Built once at startup from the normalized `OCEAN_ALLOWED_ORIGINS` extras;
/// cheap to clone (the extras sit behind an `Arc`).
#[derive(Clone, Debug, Default)]
pub(crate) struct BrowserOrigins {
    extra: Arc<[String]>,
}

impl BrowserOrigins {
    /// Wrap an already-normalized operator allowlist (see
    /// [`parse_allowed_origins`]).
    pub(crate) fn new(extra: Vec<String>) -> Self {
        Self {
            extra: extra.into(),
        }
    }

    /// Whether a scheme+authority origin string is trusted. The cross-site
    /// write guard passes the lowercased origin of an `Origin`/`Referer`
    /// header; extras are compared ASCII-case-insensitively for that reason.
    pub(crate) fn trusts(&self, origin: &str) -> bool {
        is_trusted_origin_str(origin, &self.extra)
    }
}

/// Normalize Origin/Referer metadata to a lowercase scheme and authority.
/// Userinfo never supplies the host authority. Shared by both daemon guards.
pub(crate) fn origin_of(raw: &str) -> String {
    let raw = raw.trim();
    let Some((scheme, rest)) = raw.split_once("://") else {
        return raw.to_ascii_lowercase();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // Userinfo is never part of an origin: `http://localhost@evil.example`
    // names the host `evil.example`.
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    format!(
        "{}://{}",
        scheme.to_ascii_lowercase(),
        authority.to_ascii_lowercase()
    )
}

/// HTTP methods advertised in the CORS preflight (`Access-Control-Allow-Methods`).
/// Must cover EVERY method the router actually serves, or the browser's OPTIONS
/// preflight fails and the real request never fires (OCEAN-87). The router serves
/// GET/POST plus `PATCH /v1/projects/{id}`, `DELETE /v1/projects/{id}`,
/// `DELETE /v1/rooms/persistent/{key}/participants/{id}`, `PUT /v1/me`, and
/// `PUT /v1/rooms/persistent/{key}/agents/{agent_id}/settings`; OPTIONS is the
/// preflight method itself. The production-router preflight test derives the
/// served set from `banner_routes()`, so a new method fails it until added here.
/// Methods grant no authority: route guards and handlers still decide.
fn cors_allowed_methods() -> [Method; 6] {
    [
        Method::GET,
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
        Method::OPTIONS,
    ]
}

/// Parse a comma-separated `OCEAN_ALLOWED_ORIGINS` list into normalized origins.
/// Whitespace is trimmed, empty entries dropped, and a trailing slash removed so
/// `https://app.example.com/` and `https://app.example.com` both match the
/// browser-sent `Origin` header (which never has a trailing slash).
pub(super) fn parse_allowed_origins(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().trim_end_matches('/'))
        // `null` is the opaque origin of sandboxed frames, `file:` pages, and
        // redirects: trusting it would trust every such page at once.
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"))
        .map(|s| s.to_string())
        .collect()
}

/// CORS gate (OCEAN-53). Returns true for origins the daemon trusts:
///
/// 1. Loopback web origins on any port: `http://localhost:*`,
///    `http://127.0.0.1:*`, `http://[::1]:*` (and their `https` forms). This
///    covers the browser PWA however it's served (`trunk serve` :8080, vite
///    :5173, the surface proxy :8790) without hardcoding ports.
/// 2. The Ocean side-panel extension, `chrome-extension://` followed by
///    [`OCEAN_EXTENSION_ID`]. Every other extension is an unknown origin.
/// 3. The Tauri desktop shell's webview origin — `tauri://localhost` (macOS /
///    Linux custom protocol) and `https://tauri.localhost` (Windows). The
///    shell hosts the same Leptos bundle as the PWA but serves it from the
///    `tauri:` custom protocol, so unlike the proxy path its daemon calls are
///    cross-origin and WKWebView enforces CORS on them.
/// 4. Exact matches against operator-configured `OCEAN_ALLOWED_ORIGINS` (e.g. a
///    tunnel hostname for phone access).
///
/// Everything else (arbitrary public web pages) is rejected.
fn is_trusted_origin(origin: &HeaderValue, extra: &[String]) -> bool {
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    is_trusted_origin_str(origin, extra)
}

/// String form of [`is_trusted_origin`], shared with [`BrowserOrigins::trusts`].
fn is_trusted_origin_str(origin: &str, extra: &[String]) -> bool {
    let trusted = is_loopback_origin(origin)
        || origin.strip_prefix("chrome-extension://") == Some(OCEAN_EXTENSION_ID)
        || origin == "tauri://localhost"
        || origin == "https://tauri.localhost"
        || extra
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(origin));
    if !trusted && origin.starts_with("chrome-extension://") {
        log_refused_extension(origin);
    }
    trusted
}

/// Say once per process how to get a refused extension in: this runs on every
/// request, and a side panel installed before the ID was fixed keeps asking.
fn log_refused_extension(origin: &str) {
    static LOGGED: Once = Once::new();
    LOGGED.call_once(|| {
        // The header is caller-controlled; a real extension origin is 51 chars.
        let origin: String = origin.chars().take(64).collect();
        tracing::warn!(
            %origin,
            "refused a Chrome extension origin: if this is the Ocean side panel, reload the \
             extension once from the updated folder; to allow another extension, add its \
             full origin to OCEAN_ALLOWED_ORIGINS and restart the daemon"
        );
    });
}

/// True for `http(s)://localhost|127.0.0.1|[::1]` with any (or no) port. Matches
/// only the exact loopback hosts — `localhost.evil.com` and
/// `127.0.0.1.evil.com` do NOT match because the host segment must end right
/// after the loopback name (`:` for a port, or end-of-string).
fn is_loopback_origin(origin: &str) -> bool {
    let host = match origin.strip_prefix("http://") {
        Some(rest) => rest,
        None => match origin.strip_prefix("https://") {
            Some(rest) => rest,
            None => return false,
        },
    };
    // Strip the port (everything after the first ':'), if present. IPv6 `[::1]`
    // is handled explicitly below since it contains its own colons in brackets.
    if let Some(rest) = host.strip_prefix("[::1]") {
        return rest.is_empty() || rest.starts_with(':');
    }
    let host_only = host.split(':').next().unwrap_or(host);
    host_only == "localhost" || host_only == "127.0.0.1"
}

/// Build the daemon's CORS layer from an already-normalized operator allowlist.
///
/// Keeping layer construction outside `main` lets the production router and the
/// route-contract tests exercise the same origin, method, and header policy.
pub(super) fn cors_layer(origins: BrowserOrigins) -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin, _req| {
            is_trusted_origin(origin, &origins.extra)
        }))
        .allow_methods(cors_allowed_methods())
        .allow_headers([header::CONTENT_TYPE, header::AUTHORIZATION])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(s: &str) -> HeaderValue {
        HeaderValue::from_str(s).unwrap()
    }

    #[test]
    fn browser_origins_default_trusts_builtin_origins() {
        let origins = BrowserOrigins::default();
        for origin in [
            "http://localhost:5173",
            "http://127.0.0.1:8790",
            "http://[::1]:8080",
            "chrome-extension://iceinejoihmodmloohgboeheflhcdgmg",
            "tauri://localhost",
            "https://tauri.localhost",
        ] {
            assert!(origins.trusts(origin), "expected to trust {origin}");
        }
        for origin in [
            "https://evil.example",
            "http://localhost.evil.com",
            "https://my.tunnel.dev",
        ] {
            assert!(!origins.trusts(origin), "unexpectedly trusted {origin}");
        }
    }

    #[test]
    fn browser_origins_matches_operator_extras_case_insensitively() {
        let origins = BrowserOrigins::new(vec!["https://my.tunnel.dev".into()]);
        assert!(origins.trusts("https://my.tunnel.dev"));
        assert!(origins.trusts("HTTPS://MY.TUNNEL.DEV"));
        assert!(!origins.trusts("https://other.tunnel.dev"));
    }

    #[test]
    fn cors_allows_localhost_on_any_port() {
        let extra: Vec<String> = vec![];
        for o in [
            "http://localhost:8080",  // trunk serve (PWA)
            "http://localhost:5173",  // vite (canvas-web)
            "http://127.0.0.1:8790",  // surface proxy
            "http://127.0.0.1:4780",  // daemon itself
            "https://localhost:3000", // https loopback
            "http://[::1]:8080",      // ipv6 loopback
            "http://localhost",       // no explicit port
        ] {
            assert!(
                is_trusted_origin(&origin(o), &extra),
                "loopback origin {o} must be allowed"
            );
        }
    }

    /// Chrome's ID for a keyed extension: the first 16 bytes of SHA-256 over
    /// the DER public key, each nibble mapped to `a`-`p`.
    #[test]
    fn extension_id_matches_the_manifest_key() {
        use base64::Engine as _;
        use sha2::{Digest, Sha256};

        let manifest: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../apps/ocean-surface/extension/manifest.json"
        ))
        .unwrap();
        let der = base64::engine::general_purpose::STANDARD
            .decode(manifest["key"].as_str().expect("manifest carries a key"))
            .unwrap();
        let id: String = Sha256::digest(&der)[..16]
            .iter()
            .flat_map(|byte| [byte >> 4, byte & 0x0f])
            .map(|nibble| char::from(b'a' + nibble))
            .collect();
        assert_eq!(id, OCEAN_EXTENSION_ID);
    }

    #[test]
    fn cors_allows_only_the_ocean_extension_unless_configured() {
        let ocean = format!("chrome-extension://{OCEAN_EXTENSION_ID}");
        let other = "chrome-extension://abcdefghijklmnopabcdefghijklmnop";
        assert!(is_trusted_origin(&origin(&ocean), &[]));
        assert!(!is_trusted_origin(&origin(other), &[]));
        let extra = parse_allowed_origins(&format!("{other}/"));
        assert!(is_trusted_origin(&origin(other), &extra));
        assert!(is_trusted_origin(&origin(&ocean), &extra));
    }

    #[test]
    fn cors_allows_tauri_shell_origin() {
        let extra: Vec<String> = vec![];
        for o in ["tauri://localhost", "https://tauri.localhost"] {
            assert!(
                is_trusted_origin(&origin(o), &extra),
                "the Tauri desktop shell origin {o} must be allowed"
            );
        }
    }

    #[test]
    fn cors_allows_configured_extra_origins() {
        let extra = parse_allowed_origins("https://ocean.example.com, https://tunnel.test/");
        assert!(is_trusted_origin(
            &origin("https://ocean.example.com"),
            &extra
        ));
        // trailing slash in config is normalized away to match the Origin header
        assert!(is_trusted_origin(&origin("https://tunnel.test"), &extra));
    }

    #[test]
    fn cors_rejects_untrusted_public_origins() {
        let extra = parse_allowed_origins("https://ocean.example.com");
        for o in [
            "https://evil.com",
            "http://localhost.evil.com", // not a real loopback host
            "http://127.0.0.1.evil.com", // not a real loopback host
            "https://notlocalhost",      // unrelated
            "http://ocean.example.com",  // http when only https was allowed
        ] {
            assert!(
                !is_trusted_origin(&origin(o), &extra),
                "untrusted origin {o} must be rejected"
            );
        }
    }

    #[test]
    fn parse_allowed_origins_trims_and_drops_empties() {
        let parsed = parse_allowed_origins("  https://a.com ,, https://b.com/ ,  ");
        assert_eq!(parsed, vec!["https://a.com", "https://b.com"]);
        assert!(parse_allowed_origins("").is_empty());
        assert!(parse_allowed_origins("   ,  , ").is_empty());
        assert_eq!(
            parse_allowed_origins("null, NULL ,https://a.com"),
            vec!["https://a.com"],
            "the opaque null origin is never an allowed origin"
        );
    }

    #[test]
    fn origin_of_normalizes_scheme_host_and_strips_userinfo() {
        assert_eq!(
            origin_of("  HTTP://LocalHost:8080/path?q#f "),
            "http://localhost:8080"
        );
        assert_eq!(
            origin_of("http://localhost@evil.example/"),
            "http://evil.example"
        );
        assert_eq!(origin_of("http://a:b@Host.test:9"), "http://host.test:9");
        assert_eq!(origin_of("Null"), "null");
    }

    #[test]
    fn is_loopback_origin_matches_exact_loopback_hosts() {
        for o in [
            "http://localhost",
            "http://localhost:5173",
            "https://127.0.0.1:4780",
            "http://[::1]",
            "http://[::1]:8080",
        ] {
            assert!(is_loopback_origin(o), "loopback origin {o} must match");
        }
        for o in [
            "ws://localhost",
            "http://localhost.evil.test",
            "http://127.0.0.2",
            "http://[::1]evil",
            "http://evil.test",
            "",
        ] {
            assert!(!is_loopback_origin(o), "origin {o} must not be loopback");
        }
    }

    /// The router serves PUT (`/v1/me`, room agent settings), PATCH
    /// (`/v1/projects/{id}`) and DELETE (`/v1/projects/{id}`, room participants).
    /// Each MUST be in the preflight allow-list or the browser's OPTIONS check
    /// fails and the call never fires.
    #[test]
    fn cors_allow_methods_include_put_patch_and_delete() {
        let methods = cors_allowed_methods();
        for required in [
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ] {
            assert!(
                methods.contains(&required),
                "CORS allow_methods must advertise {required} (a route serves it)"
            );
        }
    }

    #[test]
    fn is_trusted_origin_str_checks_builtin_extra_and_untrusted_origins() {
        let extra = vec![
            "https://ocean.example.com".to_string(),
            "https://tunnel.test".to_string(),
        ];

        // Built-in trusted origins work even with an empty extra allowlist.
        for trusted in [
            "http://localhost",
            "http://localhost:8080",
            "https://localhost:3000",
            "http://127.0.0.1",
            "http://127.0.0.1:4780",
            "https://127.0.0.1:8790",
            "http://[::1]",
            "https://[::1]:8080",
            "chrome-extension://iceinejoihmodmloohgboeheflhcdgmg",
            "tauri://localhost",
            "https://tauri.localhost",
        ] {
            assert!(
                is_trusted_origin_str(trusted, &[]),
                "built-in origin {trusted:?} must be trusted"
            );
        }

        // Extra allowlisted origins match exact and ASCII case-insensitively.
        for allowed in [
            "https://ocean.example.com",
            "HTTPS://OCEAN.EXAMPLE.COM",
            "https://tunnel.test",
            "https://Tunnel.Test",
        ] {
            assert!(
                is_trusted_origin_str(allowed, &extra),
                "allowlisted origin {allowed:?} must be trusted"
            );
            assert!(
                !is_trusted_origin_str(allowed, &[]),
                "origin {allowed:?} must not be trusted without extra allowlist"
            );
        }

        // Untrusted and malformed origins are rejected.
        for untrusted in [
            "",
            "null",
            "not a url",
            "https://evil.com",
            "http://localhost.evil.com",
            "http://127.0.0.1.evil.com",
            "http://[::1]evil",
            "ws://localhost:8080",
            "chrome-extension:",
            "chrome-extension://",
            "chrome-extension://abcdefghijklmnopabcdefghijklmnop",
            "chrome-extension://iceinejoihmodmloohgboeheflhcdgmga",
            "http://tauri.localhost",
            "tauri://localhost:8080",
            "tauri://evil",
            "http://ocean.example.com",
            "https://ocean.example.com/",
        ] {
            assert!(
                !is_trusted_origin_str(untrusted, &extra),
                "untrusted origin {untrusted:?} must be rejected"
            );
        }
    }
}
