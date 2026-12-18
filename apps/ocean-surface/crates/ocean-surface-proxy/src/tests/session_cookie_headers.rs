//! The three request-header helpers behind the session cookie and its
//! `Secure` flag, called directly (no router). `cookie_value` is how the
//! proxy finds `ocean_session` among whatever else the browser sent;
//! `first_forwarded_value` reads the client-most hop of a forwarded header
//! chain; `request_is_https` decides whether `Set-Cookie` may carry
//! `Secure` (`secure_cookie` config, else the forwarded proto).

use super::super::{cookie_value, first_forwarded_value, request_is_https, SESSION_COOKIE};
use axum::http::{header, HeaderMap, HeaderValue};

fn headers_with(pairs: &[(&'static str, &str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        map.insert(*name, value.parse().expect("header value"));
    }
    map
}

fn cookie_headers(value: &str) -> HeaderMap {
    headers_with(&[(header::COOKIE.as_str(), value)])
}

// ── cookie_value ───────────────────────────────────────────────────────────

#[test]
fn cookie_value_finds_the_named_cookie_among_several() {
    let map = cookie_headers("theme=dark; ocean_session=abc; other=x");
    assert_eq!(cookie_value(&map, SESSION_COOKIE), Some("abc"));
    assert_eq!(cookie_value(&map, "theme"), Some("dark"));
    assert_eq!(cookie_value(&map, "other"), Some("x"));
    assert_eq!(cookie_value(&map, "absent"), None);
}

#[test]
fn cookie_value_trims_the_spaces_around_each_part() {
    // Padding before and after a `;`-separated part is trimmed, so the key
    // still matches and the returned value carries no padding of its own.
    let map = cookie_headers("theme=dark ;  ocean_session=abc  ; other=x");
    assert_eq!(cookie_value(&map, SESSION_COOKIE), Some("abc"));
    assert_eq!(cookie_value(&map, "theme"), Some("dark"));
    assert_eq!(cookie_value(&map, "other"), Some("x"));
}

#[test]
fn cookie_value_requires_the_exact_name_not_a_prefix() {
    // A cookie whose name only starts with `ocean_session` is not it.
    let map = cookie_headers("ocean_session_old=xyz");
    assert_eq!(cookie_value(&map, SESSION_COOKIE), None);

    // And both together: each is found under its own exact name.
    let both = cookie_headers("ocean_session_old=xyz; ocean_session=abc");
    assert_eq!(cookie_value(&both, SESSION_COOKIE), Some("abc"));
    assert_eq!(cookie_value(&both, "ocean_session_old"), Some("xyz"));
}

#[test]
fn cookie_value_is_none_without_a_cookie_header_a_pair_or_utf8() {
    // No Cookie header at all.
    assert_eq!(cookie_value(&HeaderMap::new(), SESSION_COOKIE), None);

    // A part with no `=` cannot name a cookie.
    let bare = cookie_headers("ocean_session");
    assert_eq!(cookie_value(&bare, SESSION_COOKIE), None);

    // obs-text is a legal header value that is not UTF-8, so there is no
    // session token there the proxy could compare.
    let mut non_utf8 = HeaderMap::new();
    non_utf8.insert(
        header::COOKIE,
        HeaderValue::from_bytes(b"ocean_session=\xff\xfe").expect("obs-text header value"),
    );
    assert_eq!(cookie_value(&non_utf8, SESSION_COOKIE), None);
}

// ── first_forwarded_value ──────────────────────────────────────────────────

#[test]
fn first_forwarded_value_returns_the_first_hop_trimmed() {
    let chain = headers_with(&[("x-forwarded-proto", "https, http")]);
    assert_eq!(
        first_forwarded_value(&chain, "x-forwarded-proto"),
        Some("https")
    );

    let padded = headers_with(&[("x-forwarded-proto", "  https ,http")]);
    assert_eq!(
        first_forwarded_value(&padded, "x-forwarded-proto"),
        Some("https")
    );

    let single = headers_with(&[("x-forwarded-proto", "https")]);
    assert_eq!(
        first_forwarded_value(&single, "x-forwarded-proto"),
        Some("https")
    );
}

#[test]
fn first_forwarded_value_is_none_for_an_empty_first_hop_or_missing_header() {
    for value in [", https", "  , https", " ", ""] {
        let map = headers_with(&[("x-forwarded-proto", value)]);
        assert_eq!(
            first_forwarded_value(&map, "x-forwarded-proto"),
            None,
            "{value:?}"
        );
    }
    assert_eq!(
        first_forwarded_value(&HeaderMap::new(), "x-forwarded-proto"),
        None
    );
}

// ── request_is_https ───────────────────────────────────────────────────────

#[test]
fn request_is_https_is_true_with_secure_cookie_whatever_the_headers() {
    assert!(request_is_https(&HeaderMap::new(), true));
    let plain_http = headers_with(&[("x-forwarded-proto", "http")]);
    assert!(request_is_https(&plain_http, true));
}

#[test]
fn request_is_https_reads_the_first_forwarded_proto_hop() {
    for value in ["https", "HTTPS", "https, http", " HTTPS , http"] {
        let map = headers_with(&[("x-forwarded-proto", value)]);
        assert!(request_is_https(&map, false), "{value:?}");
    }
    // Only the first hop counts, and the match is exact modulo case.
    for value in ["http", "HTTP", "http, https", "h2"] {
        let map = headers_with(&[("x-forwarded-proto", value)]);
        assert!(!request_is_https(&map, false), "{value:?}");
    }
    // Missing header: not HTTPS.
    assert!(!request_is_https(&HeaderMap::new(), false));
}
