//! The web app that the door serves, and its Connect page.
//!
//! All of this is public code. It is the same for everybody, because a device
//! has to open it before it is connected. The files are part of this program and
//! stay compressed. A request only names one of them and never becomes a path on
//! the disk.

mod bundle;
#[cfg(test)]
pub(super) mod tests;

use std::{collections::HashMap, io::Read as _, path::Path};

use axum::{
    body::{Body, Bytes},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse as _, Response},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use flate2::read::GzDecoder;
use sha2::{Digest as _, Sha256};

use self::bundle::{gzip, kind, pack};
use crate::room_agent_authority::ApiError;

const APP_PAGE: &str = "/index.html";
const CONNECT_PAGE: &str = "/connect.html";

/// The app that this Ocean was built with: the path of each file, and the file
/// compressed. `build.rs` makes the list.
static BUILT_IN: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/web_app.rs"));

/// Whether this Ocean has an app for the door to serve. `folder` is the one that
/// takes the place of its own.
pub(super) fn has_app(folder: Option<&Path>) -> bool {
    folder.map_or(!BUILT_IN.is_empty(), |folder| {
        folder.join("index.html").is_file()
    })
}

pub(super) struct Web {
    files: HashMap<String, File>,
    policy: HeaderValue,
}

struct File {
    kind: &'static str,
    cache: &'static str,
    /// Of the compressed bytes, and with them of the file.
    hash: String,
    gzip: Bytes,
}

impl Web {
    /// The Connect page for this computer, and the app: from `folder` if there is
    /// one, otherwise from this program. Devices can connect without the app too.
    pub(super) fn load(folder: Option<&Path>, computer: &str) -> Self {
        let mut files = HashMap::new();
        let mut add = |path: &str, gzip: Bytes| {
            let file = File::new(path, gzip).map(|file| (path.to_string(), file));
            files.extend(file);
        };
        match folder.map(pack) {
            None => {
                for (path, gzip) in BUILT_IN {
                    add(path, Bytes::from_static(gzip));
                }
            }
            Some(Ok(app)) => {
                for (path, gzip) in app {
                    add(&path, gzip.into());
                }
            }
            Some(Err(error)) => tracing::warn!(?folder, %error, "the web app was not read"),
        }
        let connect = include_str!("connect.html").replace("{computer}", computer);
        add(CONNECT_PAGE, gzip(connect.as_bytes()).into());
        add("/connect.js", gzip(include_bytes!("connect.js")).into());
        let policy = policy(&files.get(APP_PAGE).map_or_else(Vec::new, File::unpack));
        Self { files, policy }
    }

    pub(super) fn has_app(&self) -> bool {
        self.files.contains_key(APP_PAGE)
    }

    /// The file that `path` names. A path without the ending of a file is a page
    /// of the app.
    pub(super) fn answer(&self, path: &str, headers: &HeaderMap) -> Response {
        let path = match path {
            "/connect" => CONNECT_PAGE,
            _ if kind(path).is_none() => APP_PAGE,
            _ => path,
        };
        let mut response = match self.files.get(path) {
            Some(file) => file.answer(headers),
            None => ApiError::not_found("page_not_found")
                .saying("There is no such page. This Ocean may have come without the web app.")
                .into_response(),
        };
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_SECURITY_POLICY, self.policy.clone());
        for (name, value) in [
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        response
    }
}

impl File {
    fn new(path: &str, gzip: Bytes) -> Option<Self> {
        // A proxy that changes the bytes of a module breaks it.
        let cache = match (is_hashed(path), path.ends_with(".wasm")) {
            (true, true) => "public, max-age=31536000, immutable, no-transform",
            (true, false) => "public, max-age=31536000, immutable",
            (false, true) => "no-cache, no-transform",
            (false, false) => "no-cache",
        };
        Some(Self {
            kind: kind(path)?,
            cache,
            hash: format!("{:x}", Sha256::digest(&gzip)),
            gzip,
        })
    }

    fn unpack(&self) -> Vec<u8> {
        let mut plain = Vec::new();
        let read = GzDecoder::new(&self.gzip[..]).read_to_end(&mut plain);
        read.expect("Ocean packed this itself");
        plain
    }

    fn answer(&self, headers: &HeaderMap) -> Response {
        let packed = takes_gzip(headers);
        // Compressed it has another tag.
        let form = if packed { "-gzip" } else { "" };
        let tag = HeaderValue::try_from(format!("\"{}{form}\"", self.hash));
        let tag = tag.expect("a hash can be a header");
        let has_already = has_already(headers, &tag);
        let mut response = Response::new(Body::empty());
        let own = response.headers_mut();
        own.insert(header::ETAG, tag);
        own.insert(header::CACHE_CONTROL, HeaderValue::from_static(self.cache));
        own.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
        if has_already {
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            return response;
        }
        own.insert(header::CONTENT_TYPE, HeaderValue::from_static(self.kind));
        *response.body_mut() = if packed {
            own.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
            self.gzip.clone().into()
        } else {
            self.unpack().into()
        };
        response
    }
}

/// Whether Trunk put a hash of the contents into the name, as in
/// `app-1a2b3c4d5e6f_bg.wasm`: then other contents get another name.
fn is_hashed(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or_default();
    let name = name.split('.').next().unwrap_or_default();
    let name = name.strip_suffix("_bg").unwrap_or(name);
    name.rsplit_once('-').is_some_and(|(_, hash)| {
        hash.len() >= 8 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn takes_gzip(headers: &HeaderMap) -> bool {
    listed(headers, header::ACCEPT_ENCODING).any(|offer| {
        let (name, weight) = offer.split_once(';').unwrap_or((offer, ""));
        let weight = weight.trim().strip_prefix("q=").unwrap_or("1");
        name.trim() == "gzip" && weight.parse() != Ok(0.0)
    })
}

fn has_already(headers: &HeaderMap, tag: &HeaderValue) -> bool {
    listed(headers, header::IF_NONE_MATCH)
        .any(|known| known.strip_prefix("W/").unwrap_or(known).as_bytes() == tag.as_bytes())
}

fn listed(headers: &HeaderMap, name: header::HeaderName) -> impl Iterator<Item = &str> {
    let values = headers.get_all(name).into_iter();
    values
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
}

/// Only Ocean's own scripts run, so text that an agent put into a card cannot
/// act for the person who reads it. `index.html` has scripts of its own, and
/// Trunk adds one more: each may run as it is now.
fn policy(app_page: &[u8]) -> HeaderValue {
    // A browser reads every line end as `\n` before it compares.
    let page = String::from_utf8_lossy(app_page).replace("\r\n", "\n");
    let hashes: String = inline_scripts(&page)
        .map(|script| format!(" 'sha256-{}'", STANDARD.encode(Sha256::digest(script))))
        .collect();
    let policy = format!(
        "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'{hashes}; \
         style-src 'self' 'unsafe-inline'; img-src 'self' data: blob: https:; \
         media-src 'self' blob: https:; connect-src 'self'; \
         frame-src https://www.youtube-nocookie.com https://player.vimeo.com; \
         object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
    );
    HeaderValue::try_from(policy).expect("a policy can be a header")
}

/// The text of each script in a page that Trunk wrote.
fn inline_scripts(mut page: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        let (_, tag) = page.split_once("<script")?;
        let (_, script) = tag.split_once('>')?;
        let (script, rest) = script.split_once("</script>")?;
        page = rest;
        Some(script)
    })
    // One that is loaded from a file has no text.
    .filter(|script| !script.is_empty())
}
