//! The web app that the door serves, and its Connect page.
//!
//! All of this is public code. It is the same for everybody, because a device
//! has to open it before it is connected. The files are read and compressed
//! once, when the door opens. A request only names one of them and never becomes
//! a path on the disk.

#[cfg(test)]
pub(super) mod tests;

use std::{
    collections::HashMap,
    fs,
    io::{self, Write as _},
    path::Path,
};

use axum::{
    body::{Body, Bytes},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse as _, Response},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use flate2::{write::GzEncoder, Compression};
use sha2::{Digest as _, Sha256};

use crate::room_agent_authority::ApiError;

const APP_PAGE: &str = "/index.html";
const CONNECT_PAGE: &str = "/connect.html";

pub(super) struct Web {
    files: HashMap<String, File>,
    policy: HeaderValue,
}

struct File {
    kind: &'static str,
    cache: &'static str,
    plain: Form,
    gzip: Option<Form>,
}

/// A file as it is sent. Compressed it has another tag.
struct Form {
    tag: HeaderValue,
    bytes: Bytes,
}

impl Web {
    /// The Connect page for this computer, and the app from a Trunk `dist`
    /// folder. Devices can connect without the app too.
    pub(super) fn load(app: Option<&Path>, computer: &str) -> Self {
        let mut found = HashMap::new();
        if let Some(folder) = app {
            if let Err(error) = read_app(folder, &mut found) {
                tracing::warn!(folder = %folder.display(), %error, "the web app was not read");
                found.clear();
            }
        }
        let policy = policy(found.get(APP_PAGE).map_or(&[], Vec::as_slice));
        let connect = include_str!("connect.html").replace("{computer}", computer);
        found.insert(CONNECT_PAGE.into(), connect.into());
        let script = include_str!("connect.js");
        found.insert("/connect.js".into(), script.into());
        let files = found.into_iter().filter_map(|(path, bytes)| {
            let file = File::new(&path, bytes)?;
            Some((path, file))
        });
        Self {
            files: files.collect(),
            policy,
        }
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
    fn new(path: &str, bytes: Vec<u8>) -> Option<Self> {
        let (kind, is_text) = kind(path)?;
        let is_wasm = path.ends_with(".wasm");
        let gzip = (is_text || is_wasm).then(|| {
            let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
            let packed = gzip.write_all(&bytes).and_then(|()| gzip.finish());
            Form::new(packed.expect("writing to memory works"))
        });
        // A proxy that changes the bytes of a module breaks it.
        let cache = match (is_hashed(path), is_wasm) {
            (true, true) => "public, max-age=31536000, immutable, no-transform",
            (true, false) => "public, max-age=31536000, immutable",
            (false, true) => "no-cache, no-transform",
            (false, false) => "no-cache",
        };
        Some(Self {
            kind,
            cache,
            plain: Form::new(bytes),
            gzip,
        })
    }

    fn answer(&self, headers: &HeaderMap) -> Response {
        let packed = self.gzip.as_ref().filter(|_| takes_gzip(headers));
        let form = packed.unwrap_or(&self.plain);
        let mut response = Response::new(Body::empty());
        let own = response.headers_mut();
        own.insert(header::ETAG, form.tag.clone());
        own.insert(header::CACHE_CONTROL, HeaderValue::from_static(self.cache));
        own.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
        if has_already(headers, &form.tag) {
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            return response;
        }
        own.insert(header::CONTENT_TYPE, HeaderValue::from_static(self.kind));
        if packed.is_some() {
            own.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        }
        *response.body_mut() = Body::from(form.bytes.clone());
        response
    }
}

impl Form {
    fn new(bytes: Vec<u8>) -> Self {
        let tag = format!("\"{:x}\"", Sha256::digest(&bytes));
        Self {
            tag: HeaderValue::try_from(tag).expect("a hash can be a header"),
            bytes: bytes.into(),
        }
    }
}

fn read_app(folder: &Path, found: &mut HashMap<String, Vec<u8>>) -> io::Result<()> {
    // Any other folder is a mistake, and could hold anything.
    if !folder.join("index.html").is_file() {
        return Err(io::Error::other("it has no index.html"));
    }
    read_folder(folder, "", found)
}

/// Everything below `folder` that has a known ending, by the path it is asked
/// for with. Links are not followed.
fn read_folder(folder: &Path, at: &str, found: &mut HashMap<String, Vec<u8>>) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let path = format!("{at}/{}", entry.file_name().to_string_lossy());
        let kind_of_entry = entry.file_type()?;
        if kind_of_entry.is_dir() {
            read_folder(&entry.path(), &path, found)?;
        } else if kind_of_entry.is_file() && kind(&path).is_some() {
            found.insert(path, fs::read(entry.path())?);
        }
    }
    Ok(())
}

/// What a file with this ending is sent as, and whether it is text. Files with
/// any other ending are not served.
fn kind(path: &str) -> Option<(&'static str, bool)> {
    Some(match path.rsplit_once('.')?.1 {
        "html" => ("text/html; charset=utf-8", true),
        "js" | "mjs" => ("text/javascript; charset=utf-8", true),
        "css" => ("text/css; charset=utf-8", true),
        "svg" => ("image/svg+xml", true),
        "txt" => ("text/plain; charset=utf-8", true),
        "webmanifest" => ("application/manifest+json", true),
        "wasm" => ("application/wasm", false),
        "png" => ("image/png", false),
        "woff2" => ("font/woff2", false),
        _ => return None,
    })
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
